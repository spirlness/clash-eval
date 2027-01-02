//! TUN state recovery shared by scan and verify, including after process termination.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{net, types::Config, util};

#[derive(Serialize, Deserialize)]
struct Recovery {
    controller: String,
    enabled: bool,
}

fn journal(cfg: &Config) -> Result<PathBuf> {
    Ok(cfg
        .path("paths.data", Some("data"))?
        .join("tun-recovery.json"))
}

fn enabled(cfg: &Config) -> Result<bool> {
    let reply = net::api(cfg, "/configs", "GET", None, Some(Duration::from_secs(5)))?;
    let config: Value = serde_json::from_str(&reply)?;
    config["tun"]["enable"]
        .as_bool()
        .context("Clash 控制器响应缺少布尔值 tun.enable")
}

fn set_and_check(cfg: &Config, expected: bool) -> Result<()> {
    net::set_tun(cfg, expected)?;
    if enabled(cfg)? != expected {
        bail!("Clash 控制器没有生效预期的 TUN 状态 {expected}");
    }
    Ok(())
}

fn restore(cfg: &Config, path: &Path, original: bool) -> Result<()> {
    set_and_check(cfg, original)?;
    std::fs::remove_file(path).with_context(|| format!("清除 TUN 恢复记录 {}", path.display()))?;
    util::log(format!(
        "TUN 已恢复为 {}",
        if original { "开" } else { "关" }
    ));
    Ok(())
}

pub fn recover_pending(cfg: &Config) -> Result<()> {
    recover_inner(cfg).context(cnodes_domain::result::Failure::Recovery)
}
fn recover_inner(cfg: &Config) -> Result<()> {
    let path = journal(cfg)?;
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err).with_context(|| format!("读取 TUN 恢复记录 {}", path.display()))
        }
    };
    let recovery: Recovery = serde_json::from_slice(&bytes).with_context(|| {
        format!(
            "解析 TUN 恢复记录 {} 失败（文件可能损坏；请先在 Clash 客户端确认当前 TUN 状态，再按 docs/RUNBOOK.md 处理）",
            path.display()
        )
    })?;
    if recovery.controller != net::controller_endpoint(cfg) {
        bail!(
            "TUN 恢复记录属于其他 Clash 控制器（记录为 {}，当前配置为 {}），请用原配置执行 `cnodes --config <原配置> recover`：{}",
            recovery.controller,
            net::controller_endpoint(cfg),
            path.display()
        );
    }
    restore(cfg, &path, recovery.enabled).with_context(|| {
        format!(
            "恢复上次 TUN 状态失败，保留记录 {}（请确认 Clash 客户端已启动且 clash.controller/secret 正确后重试 `cnodes recover`）",
            path.display()
        )
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DirectPath {
    #[default]
    Unconfirmed,
    AlreadyOff,
    DisableTun,
    Interface,
    Process,
}

impl DirectPath {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unconfirmed => "unconfirmed",
            Self::AlreadyOff => "already_off",
            Self::DisableTun => "disable_tun",
            Self::Interface => "interface",
            Self::Process => "process",
        }
    }
}

#[derive(Default)]
struct DirectTiming {
    path: DirectPath,
    disabled: Option<std::time::Instant>,
    restored: Option<std::time::Instant>,
    originally_on: Option<bool>,
}
enum State {
    Ready,
    Pending(bool),
    BypassActive,
    Restoring(bool),
    Finished,
}

pub struct TunGuard {
    cfg: Config,
    path: PathBuf,
    state: Mutex<State>,
    timing: Mutex<DirectTiming>,
    cancelled: std::sync::atomic::AtomicBool,
}

impl TunGuard {
    pub fn new(cfg: &Config) -> Result<Self> {
        Ok(Self {
            cfg: cfg.clone(),
            path: journal(cfg)?,
            cancelled: Default::default(),
            timing: Default::default(),
            state: Mutex::new(State::Ready),
        })
    }

    /// 旁路模式（不触碰线上 Clash TUN）：不写 `tun-recovery.json`，退出时不发 PATCH。
    pub fn new_bypass(cfg: &Config, path: DirectPath) -> Result<Self> {
        Ok(Self {
            cfg: cfg.clone(),
            path: journal(cfg)?,
            cancelled: Default::default(),
            timing: Mutex::new(DirectTiming {
                path,
                ..DirectTiming::default()
            }),
            state: Mutex::new(State::BypassActive),
        })
    }

    pub fn disable(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if self.cancelled() || !matches!(*state, State::Ready | State::BypassActive) {
            bail!("TUN 操作已取消");
        }
        if self.path.try_exists()? {
            bail!("已有未完成的 TUN 恢复记录：{}", self.path.display());
        }
        // auto 回退调用 disable() 时先清除旧旁路路径，避免读取原状态失败时误报旧路径。
        {
            let mut timing = self.timing.lock().unwrap_or_else(|err| err.into_inner());
            timing.path = DirectPath::Unconfirmed;
            timing.originally_on = None;
        }
        // auto 可能在 DNS 预检后才回退，此时才读取并保存原始状态。
        let original = enabled(&self.cfg).context("无法确认 Clash 控制器的原始 TUN 状态")?;
        let bytes = serde_json::to_vec(&Recovery {
            controller: net::controller_endpoint(&self.cfg),
            enabled: original,
        })?;
        util::write_synced(&self.path, bytes.as_slice())?;
        // A failed PATCH may still have changed the controller.
        *state = State::Pending(original);
        {
            let mut timing = self.timing.lock().unwrap_or_else(|err| err.into_inner());
            timing.originally_on = Some(original);
            timing.path = if original {
                DirectPath::DisableTun
            } else {
                DirectPath::AlreadyOff
            };
        }
        set_and_check(&self.cfg, false).context("关闭 TUN 失败")?;
        self.timing
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .disabled = Some(std::time::Instant::now());
        Ok(())
    }

    pub fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
    }
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn ensure_active(&self) -> Result<()> {
        if self.cancelled() {
            bail!("直连操作已取消");
        }
        let state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if !matches!(*state, State::Pending(_) | State::BypassActive) {
            bail!("TUN 操作已取消");
        }
        Ok(())
    }

    pub fn restore(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if let State::Pending(original) | State::Restoring(original) = *state {
            *state = State::Restoring(original);
            restore(&self.cfg, &self.path, original)
                .with_context(|| format!("TUN 恢复失败，保留记录 {}", self.path.display()))
                .context(cnodes_domain::result::Failure::Recovery)?;
            self.timing
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .restored = Some(std::time::Instant::now());
        }
        *state = State::Finished;
        Ok(())
    }

    pub fn timing(&self) -> Value {
        let timing = self.timing.lock().unwrap_or_else(|err| err.into_inner());
        let off_ms = match timing.path {
            DirectPath::DisableTun => timing
                .disabled
                .zip(timing.restored)
                .map(|(a, b)| b.duration_since(a).as_millis()),
            DirectPath::Unconfirmed => None,
            DirectPath::AlreadyOff | DirectPath::Interface | DirectPath::Process => Some(0),
        };
        serde_json::json!({
            "path": timing.path.as_str(),
            "disabled_confirmed": timing.disabled.is_some(),
            "restore_confirmed": timing.restored.is_some(),
            "off_ms": off_ms,
        })
    }
    pub fn finish<T>(&self, result: Result<T>) -> Result<T> {
        match (result, self.restore()) {
            (result, Ok(())) => result,
            (Ok(_), Err(restore)) => Err(restore),
            (Err(operation), Err(restore)) => Err(restore.context(format!("{operation:#}"))),
        }
    }

    pub fn restore_or_log(&self) {
        if let Err(err) = self.restore() {
            util::log(format!("!! {err:#}"));
        }
    }
}

impl Drop for TunGuard {
    fn drop(&mut self) {
        self.restore_or_log();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_cfg as config;
    use serde_json::json;

    #[test]
    fn recover_pending_rejects_mismatched_controller() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let journal_path = data_dir.join("tun-recovery.json");
        std::fs::write(
            &journal_path,
            serde_json::to_vec(&json!({
                "controller": "http://127.0.0.1:9999",
                "enabled": true
            }))
            .unwrap(),
        )
        .unwrap();

        let mut data = config::defaults();
        data["clash"]["controller"] = json!("http://127.0.0.1:19999");
        let cfg = Config {
            data,
            source: None,
            root: tmp.path().to_path_buf(),
        };

        let err = recover_pending(&cfg).expect_err("跨控制器恢复记录必须被拒绝");
        assert!(
            format!("{err:#}").contains("其他 Clash 控制器")
                && matches!(
                    err.downcast_ref::<cnodes_domain::result::Failure>(),
                    Some(cnodes_domain::result::Failure::Recovery)
                ),
            "错误消息应指出控制器不匹配：{err}"
        );
        assert!(journal_path.exists(), "拒绝后必须保留原恢复记录");
    }

    #[test]
    fn auto_fallback_failure_before_reading_tun_reports_unconfirmed() {
        let tmp = tempfile::tempdir().unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let req = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                req.respond(tiny_http::Response::from_string("").with_status_code(503))
                    .unwrap();
            }
        });
        let mut data = config::defaults();
        data["clash"]["controller"] = json!(format!("http://{addr}"));
        data["network"]["bypass_mode"] = json!("auto");
        let cfg = Config {
            data,
            source: None,
            root: tmp.path().to_path_buf(),
        };
        let direct = TunGuard::new(&cfg).unwrap();
        assert!(direct.disable().is_err());
        let timing = direct.timing();
        assert_eq!(timing["path"], "unconfirmed");
        assert!(timing["off_ms"].is_null());

        let fallback = TunGuard::new_bypass(&cfg, DirectPath::Interface).unwrap();
        assert!(fallback.disable().is_err());
        let timing = fallback.timing();
        assert_eq!(timing["path"], "unconfirmed");
        assert!(timing["off_ms"].is_null());
        handle.join().unwrap();
    }
}
