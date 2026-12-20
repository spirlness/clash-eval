use crate::sample::file_sha;
use anyhow::{ensure, Context, Result};
use cnodes_core::config::expand_vars;
use reqwest::{blocking::Client, redirect::Policy, Method};
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};

pub struct Controller {
    pub port: u16,
    pub token: String,
    client: Client,
}

impl Controller {
    pub fn new(port: u16, token: String) -> Result<Self> {
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(45))
            .build()?;
        Ok(Self {
            port,
            token,
            client,
        })
    }

    pub fn request(&self, method: &str, path: &str, body: Vec<u8>) -> Result<(u16, Vec<u8>)> {
        ensure!(path.starts_with('/'), "invalid controller path");
        let response = self
            .client
            .request(
                Method::from_bytes(method.as_bytes())?,
                format!("http://127.0.0.1:{}{path}", self.port),
            )
            .bearer_auth(&self.token)
            .header("Content-Type", "application/json")
            .body(body)
            .send()?;
        Ok((response.status().as_u16(), response.bytes()?.to_vec()))
    }

    fn get(&self, path: &str) -> Result<Value> {
        let (code, bytes) = self.request("GET", path, Vec::new())?;
        ensure!(code == 200, "controller unavailable");
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn tun(&self) -> Result<bool> {
        self.get("/configs")?["tun"]["enable"]
            .as_bool()
            .context("invalid TUN state")
    }
}

// The router has no generic request API to the workstation. It can only read
// TUN and carry out the exact disable/restore pair approved by the trial.
pub trait Station: Sync {
    fn port(&self) -> u16;
    fn original(&self) -> bool;
    fn tun(&self) -> Result<bool>;
    fn set_tun(&self, on: bool) -> Result<()>;
}

#[derive(PartialEq)]
struct State {
    tun: bool,
    mode: String,
    global: String,
    files: Vec<String>,
}

pub struct Workstation {
    controller: Controller,
    pub files: Vec<PathBuf>,
    pub data: PathBuf,
    before: State,
}

fn state(controller: &Controller, data: &std::path::Path, files: &[PathBuf]) -> Result<State> {
    ensure!(
        !data.join("tun-recovery.json").try_exists()?,
        "workstation recovery pending"
    );
    let config = controller.get("/configs")?;
    Ok(State {
        tun: config["tun"]["enable"]
            .as_bool()
            .context("invalid TUN state")?,
        mode: config["mode"].as_str().context("invalid mode")?.to_owned(),
        global: controller.get("/proxies/GLOBAL")?["now"]
            .as_str()
            .context("invalid GLOBAL")?
            .to_owned(),
        files: files.iter().map(|p| file_sha(p)).collect::<Result<_>>()?,
    })
}

impl Workstation {
    pub fn new(cfg: &Value) -> Result<Self> {
        let clash = &cfg["clash"];
        let endpoint = clash["controller"].as_str().context("missing controller")?;
        let port = endpoint
            .trim_end_matches('/')
            .strip_prefix("http://127.0.0.1:")
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|p| *p != 0)
            .context("expected loopback controller")?;
        let controller = Controller::new(
            port,
            clash["secret"]
                .as_str()
                .context("missing controller key")?
                .to_owned(),
        )?;
        let path = |v: &Value| -> Result<PathBuf> {
            Ok(PathBuf::from(expand_vars(
                v.as_str().context("missing config path")?,
            )))
        };
        let files = vec![
            path(&clash["subscription"])?,
            path(&clash["profile"])?,
            path(&clash["runtime"])?,
            path(&cfg["paths"]["output"])?.join(".cnodes-current"),
        ];
        let data = path(&cfg["paths"]["data"])?;
        let before = state(&controller, &data, &files)?;
        Ok(Self {
            controller,
            files,
            data,
            before,
        })
    }

    pub fn unchanged(&self) -> Result<bool> {
        Ok(state(&self.controller, &self.data, &self.files)? == self.before)
    }
}

impl Station for Workstation {
    fn port(&self) -> u16 {
        self.controller.port
    }
    fn original(&self) -> bool {
        self.before.tun
    }
    fn tun(&self) -> Result<bool> {
        self.controller.tun()
    }
    fn set_tun(&self, on: bool) -> Result<()> {
        let data = serde_json::to_vec(&json!({"tun":{"enable":on}}))?;
        let (code, _) = self.controller.request("PATCH", "/configs", data)?;
        ensure!(
            (200..300).contains(&code) && self.tun()? == on,
            "TUN readback failed"
        );
        Ok(())
    }
}
