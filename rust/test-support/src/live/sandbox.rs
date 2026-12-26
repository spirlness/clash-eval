//! Keep publication on a private mihomo. Only the journalled TUN sequence can
//! reach the workstation, including when the child aborts partway through.
use super::{
    process::{owns_listener, Running},
    save,
    station::{Controller, Station},
};
use crate::evidence::hex;
use anyhow::{ensure, Context, Result};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use std::{
    fs,
    net::TcpListener,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, MutexGuard,
    },
    thread,
    time::Duration,
};
use tiny_http::{Header, Request, Response, Server};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Disable {
        maintain: bool,
    },
    Restore {
        maintain: bool,
    },
    Publishing,
}

pub struct Sandbox<'a> {
    station: &'a dyn Station,
    child: Mutex<Running>,
    target: Controller,
    phase: Mutex<Phase>,
    journal: PathBuf,
    pub pid: u32,
}

impl Sandbox<'_> {
    fn phase(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn begin(&self, maintain: bool) -> Result<()> {
        ensure!(self.finished()?, "unfinished TUN transition");
        *self.phase() = Phase::Disable { maintain };
        Ok(())
    }

    pub fn finished(&self) -> Result<bool> {
        Ok(matches!(*self.phase(), Phase::Idle | Phase::Publishing)
            && !self.journal.try_exists()?)
    }

    pub fn alive(&self) -> Result<bool> {
        Ok(self
            .child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .try_wait()?
            .is_none())
    }

    fn route(&self, req: &mut Request) -> Result<(u16, Vec<u8>)> {
        let auth = format!("Bearer {}", self.target.token);
        if !req
            .headers()
            .iter()
            .any(|h| h.field.equiv("Authorization") && h.value.as_str() == auth)
        {
            return Ok((401, vec![]));
        }
        if !matches!(req.method().as_str(), "GET" | "PATCH" | "PUT") {
            return Ok((403, vec![]));
        }
        let mut data = Vec::new();
        req.as_reader().read_to_end(&mut data)?;
        let mut phase = self.phase();
        let journal = self.journal.try_exists()?;
        let publishing = matches!(*phase, Phase::Publishing) && !journal;
        match (req.method().as_str(), req.url()) {
            ("GET", "/configs") if !publishing => {
                let reply = json!({"tun":{"enable":self.station.tun()?}});
                Ok((200, serde_json::to_vec(&reply)?))
            }
            ("PATCH", "/configs") if journal => {
                let (on, next) = match *phase {
                    Phase::Disable { maintain } => (false, Phase::Restore { maintain }),
                    Phase::Restore { maintain } => (
                        self.station.original(),
                        if maintain {
                            Phase::Publishing
                        } else {
                            Phase::Idle
                        },
                    ),
                    _ => return Ok((403, vec![])),
                };
                if serde_json::from_slice::<Value>(&data).ok() != Some(json!({"tun":{"enable":on}}))
                {
                    return Ok((403, vec![]));
                }
                self.station.set_tun(on)?;
                *phase = next;
                Ok((204, Vec::new()))
            }
            (method, path) if publishing && self.alive()? => {
                // Do not serialize the parallel PC delay requests behind the TUN lock.
                drop(phase);
                self.target.request(method, path, data)
            }
            _ => Ok((403, vec![])),
        }
    }

    fn serve(&self, server: &Server, stop: &AtomicBool) -> Result<()> {
        while !stop.load(Ordering::Acquire) {
            if let Some(mut req) = server.recv_timeout(Duration::from_millis(100))? {
                let (code, body) = self.route(&mut req).unwrap_or((502, Vec::new()));
                let response = Response::from_data(body)
                    .with_status_code(code)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap());
                let _ = req.respond(response);
            }
        }
        Ok(())
    }
}

// Drop guards also run during unwinding. Stop and join the HTTP workers before
// restoring TUN, even if the child's journal has already disappeared.
struct Stop<'a>(&'a AtomicBool);
impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct Restore<'a>(Option<&'a dyn Station>);
impl Restore<'_> {
    fn finish(&mut self) -> Result<()> {
        if let Some(station) = self.0 {
            if station.tun().ok() != Some(station.original()) {
                station.set_tun(station.original())?;
            }
            self.0 = None;
        }
        Ok(())
    }
}
impl Drop for Restore<'_> {
    fn drop(&mut self) {
        if self.finish().is_err() {
            eprintln!("TUN recovery failed. Check workstation TUN immediately.");
        }
    }
}

pub fn with_sandbox(
    trial: &Path,
    cfg: &mut Value,
    station: &dyn Station,
    exe: &Path,
    db: &Path,
    run: impl FnOnce(&Sandbox<'_>, &Value) -> Result<()>,
) -> Result<()> {
    let home = trial.join("target");
    fs::create_dir(&home)?;
    fs::copy(db, home.join("Country.mmdb"))?;
    let socket = TcpListener::bind(("127.0.0.1", 0))?;
    let port = socket.local_addr()?.port();
    ensure!(port != station.port(), "controller collision");
    let mut random = [0; 32];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| anyhow::anyhow!("cannot initialize sandbox key"))?;
    let target = Controller::new(port, hex(&random))?;
    let runtime = json!({
        "external-controller": format!("127.0.0.1:{port}"),
        "secret": target.token, "allow-lan": false, "tun": {"enable": false},
        "mode": "global", "log-level": "warning", "rules": ["MATCH,DIRECT"],
    });
    let config = home.join("config.yaml");
    save(&config, &runtime)?;
    save(&trial.join("runtime.yaml"), &runtime)?;
    drop(socket);
    let child = Running::start(
        Command::new(exe)
            .arg("-d")
            .arg(&home)
            .arg("-f")
            .arg(&config)
            .creation_flags(CREATE_NO_WINDOW),
        &trial.join("target.log"),
    )?;
    let pid = child.0.id();
    let sandbox = Sandbox {
        station,
        child: Mutex::new(child),
        target,
        pid,
        phase: Mutex::default(),
        journal: trial.join("tun-recovery.json"),
    };
    for _ in 0..60 {
        ensure!(sandbox.alive()?, "sandbox exited");
        if owns_listener(pid, port)? {
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    ensure!(
        owns_listener(pid, port)? && sandbox.alive()?,
        "sandbox not ready"
    );
    ensure!(!sandbox.target.tun()?, "sandbox TUN must be off");
    let server = Server::http(("127.0.0.1", 0))
        .map_err(|_| anyhow::anyhow!("cannot bind sandbox router"))?;
    let router = server
        .server_addr()
        .to_ip()
        .context("missing router address")?;
    let clash = cfg["clash"]
        .as_object_mut()
        .context("invalid clash config")?;
    clash.insert("controller".into(), json!(format!("http://{router}")));
    clash.insert("secret".into(), json!(sandbox.target.token));
    clash.insert("tun".into(), json!(false));
    clash.insert("exe".into(), json!(exe));
    if let Some(obj) = cfg.as_object_mut() {
        obj.insert("schema_version".into(), json!(2));
    }
    save(&trial.join("settings.json"), cfg)?;

    let mut restore = Restore(Some(station));
    let stop = AtomicBool::new(false);
    let result = thread::scope(|scope| -> Result<()> {
        let guard = Stop(&stop);
        let workers: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| sandbox.serve(&server, &stop)))
            .collect();
        let result = run(&sandbox, cfg);
        drop(guard);
        for worker in workers {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("sandbox router stopped"))??;
        }
        result
    });
    restore
        .finish()
        .context("workstation TUN restoration failed")?;
    result?;
    ensure!(
        sandbox.alive()? && !sandbox.target.tun()?,
        "sandbox exited or changed TUN"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
