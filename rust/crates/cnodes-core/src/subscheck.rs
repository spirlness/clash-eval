//! 可选的外部宽口径候选发现：运行 subs-check，把其存活节点并入本轮候选池。
//!
//! subs-check 只负责「从同一批源里多找一些候选」；本模块不改变扫描、验证和下
//! 发链路。运行期间按项目约束关闭 TUN，结束后恢复读到的原状态；输出只落在本轮
//! 运行目录，不接触线上订阅。
//!
//! 失败是软失败：由 `maintain` 用 best-effort 方式调用，拿不到候选时继续使用已
//! 下载的原始订阅源。

use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::interrupt;
use crate::net;
use crate::parsing;
use crate::types::{Config, Run};
use crate::util::{human_bytes, log, yaml_text};

/// `subs-check` 阶段的结果；只含聚合计数，不含节点凭据。
#[derive(Debug, Default, Clone)]
pub struct SubsCheckInfo {
    /// 配置是否启用；未启用时为 false。
    pub enabled: bool,
    /// `all.yaml` 中的节点总数（含本项目不支持的协议）。
    pub nodes: usize,
    /// 通过本项目基础校验、会进入候选池的节点数。
    pub supported: usize,
    /// 导入到运行目录的文件大小。
    pub bytes: u64,
    /// 从启动到产出结果文件的耗时。
    pub elapsed_ms: u64,
}

impl SubsCheckInfo {
    fn skipped() -> Self {
        Self::default()
    }
}

/// 运行 subs-check 并把 `all.yaml` 导入 `run/sources/subs-check.yaml`。
///
/// `sources` 是 `config/sources.txt` 解析出的 `(名称, URL)`；只会把 HTTP(S) 源
/// 交给 subs-check。调用方负责把本函数当作可选阶段：返回错误时原始源仍然可用。
pub fn run(cfg: &Config, run: &Run, sources: &[(String, String)]) -> Result<SubsCheckInfo> {
    if !cfg.get_bool("subs_check.enabled", false) {
        log("subs-check 未启用，跳过宽口径候选");
        return Ok(SubsCheckInfo::skipped());
    }

    let urls = http_urls(sources);
    if urls.is_empty() {
        bail!("subs-check 没有可用的 HTTP 源");
    }

    let exe = resolve_exe(cfg)?;
    if !exe.is_file() {
        bail!("subs-check 可执行文件不存在：{}", exe.display());
    }
    let workdir = resolve_workdir(cfg, &exe);
    let stage_dir = absolute(cfg, &run.file("subs-check"));
    let output_dir = stage_dir.join("output");
    std::fs::create_dir_all(&output_dir)
        .with_context(|| format!("创建 subs-check 输出目录失败：{}", output_dir.display()))?;
    std::fs::create_dir_all(absolute(cfg, &run.file("logs")))
        .with_context(|| format!("创建日志目录失败：{}", run.logs().display()))?;
    let config_path = stage_dir.join("config.yaml");
    let output = output_dir.join("all.yaml");
    // 每轮都从空输出开始，避免把上一轮结果误当成本轮结果。
    if output.exists() {
        std::fs::remove_file(&output)
            .with_context(|| format!("清理旧 subs-check 输出失败：{}", output.display()))?;
    }
    let config = build_config(cfg, &urls, &output_dir);
    std::fs::write(&config_path, yaml_text(&config)?)
        .with_context(|| format!("写入 subs-check 配置失败：{}", config_path.display()))?;

    // --- TUN：读取原状态 → 关闭 → 控制探测 → RAII/Ctrl-C 恢复 -----------------
    let prev = net::tun_state(cfg)
        .context("读取 TUN 状态失败（Clash 控制器不可达），已跳过 subs-check")?;
    let shared = Arc::new(Mutex::new(CleanupState {
        cfg: cfg.clone(),
        prev: Some(prev),
        restored: false,
        child: None,
    }));
    let installed = interrupt::set_handler({
        let shared = Arc::clone(&shared);
        move || cleanup_once(&shared)
    });
    if !installed {
        log("!! 未能注册 Ctrl-C 兜底处理器，仅依赖 RAII 恢复 TUN");
    }
    let _interrupt_clear = interrupt::ClearGuard;
    let _guard = StageGuard {
        shared: Arc::clone(&shared),
    };

    if prev {
        net::set_tun(cfg, false)?;
    }
    std::thread::sleep(Duration::from_millis(1500));
    let target = cfg.get_str("network.control_target", "1.2.3.4:443");
    let control_ms = net::control_probe(&target, Duration::from_millis(2500));
    log(format!("subs-check 控制探测 {control_ms:.0}ms"));
    if control_ms < cfg.get_f64("network.control_min_ms", 1500.0) {
        bail!("TUN 仍在拦截流量（控制探测过快），已中止 subs-check");
    }

    let started = Instant::now();
    log(format!(
        "subs-check：{} 个源，工作目录 {}",
        urls.len(),
        workdir.display()
    ));
    let child = spawn(run, &exe, &workdir, &config_path)?;
    {
        let mut state = shared.lock().unwrap_or_else(|err| err.into_inner());
        state.child = Some(child);
    }

    let timeout = Duration::from_secs(
        cfg.get_i64("subs_check.timeout_seconds", 900)
            .clamp(30, 7200) as u64,
    );
    let mut last_len = 0u64;
    let mut stable = 0u8;
    let exit = loop {
        if started.elapsed() > timeout {
            bail!(
                "subs-check 超时（{} 秒），详见 {}",
                timeout.as_secs(),
                run.log_path("subs-check").display()
            );
        }
        if output_ready(&output, &mut last_len, &mut stable) {
            break None;
        }
        match poll_child(&shared)? {
            Some(status) => break Some(status),
            None => std::thread::sleep(Duration::from_millis(1000)),
        }
    };

    // 先停子进程、恢复 TUN，再做解析和拷贝；出错也不会把 TUN 留在关闭状态。
    cleanup_once(&shared);

    if let Some(status) = exit {
        if !status.success() {
            bail!(
                "subs-check 退出异常（{status}），详见 {}",
                run.log_path("subs-check").display()
            );
        }
    }
    if !output.exists() {
        bail!(
            "subs-check 未产出 all.yaml，详见 {}",
            run.log_path("subs-check").display()
        );
    }

    let nodes = parsing::parse_file(&output, Some("subs-check"));
    if nodes.is_empty() {
        bail!("subs-check 输出为空或无法解析：{}", output.display());
    }
    let supported = nodes
        .iter()
        .filter(|node| parsing::is_valid(node, false))
        .count();
    let dest = absolute(cfg, &run.file("sources").join("subs-check.yaml"));
    std::fs::create_dir_all(dest.parent().unwrap_or(&run.path))
        .with_context(|| format!("创建候选目录失败：{}", dest.display()))?;
    std::fs::copy(&output, &dest)
        .with_context(|| format!("导入 subs-check 输出失败：{}", dest.display()))?;
    let bytes = std::fs::metadata(&dest).map(|meta| meta.len()).unwrap_or(0);

    let elapsed_ms = started.elapsed().as_millis() as u64;
    log(format!(
        "subs-check 完成：输出 {} 条，基础校验通过 {} 条，导入 {}，耗时 {:.1}s",
        nodes.len(),
        supported,
        human_bytes(bytes),
        elapsed_ms as f64 / 1000.0
    ));
    Ok(SubsCheckInfo {
        enabled: true,
        nodes: nodes.len(),
        supported,
        bytes,
        elapsed_ms,
    })
}

// ---------------------------------------------------------------------------
// 子进程与 TUN 清理
// ---------------------------------------------------------------------------

struct CleanupState {
    cfg: Config,
    prev: Option<bool>,
    restored: bool,
    child: Option<Child>,
}

type Shared = Arc<Mutex<CleanupState>>;

struct StageGuard {
    shared: Shared,
}

impl Drop for StageGuard {
    fn drop(&mut self) {
        cleanup_once(&self.shared);
    }
}

/// 幂等清理：先杀子进程，再恢复 TUN。Ctrl-C 与正常退出共用。
fn cleanup_once(shared: &Shared) {
    let (cfg, prev, child): (Config, Option<bool>, Option<Child>) = {
        let mut state = shared.lock().unwrap_or_else(|err| err.into_inner());
        let child = state.child.take();
        if state.restored && child.is_none() {
            return;
        }
        state.restored = true;
        (state.cfg.clone(), state.prev, child)
    };
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
    net::restore_tun(&cfg, prev);
}

fn poll_child(shared: &Shared) -> Result<Option<ExitStatus>> {
    let mut state = shared.lock().unwrap_or_else(|err| err.into_inner());
    let Some(child) = state.child.as_mut() else {
        return Ok(None);
    };
    match child.try_wait() {
        Ok(Some(status)) => {
            state.child.take();
            Ok(Some(status))
        }
        Ok(None) => Ok(None),
        Err(err) => Err(err).context("等待 subs-check 退出失败"),
    }
}

fn spawn(run: &Run, exe: &Path, workdir: &Path, config_path: &Path) -> Result<Child> {
    let log_path = run.log_path("subs-check");
    let err_path = run.file("logs").join("subs-check.err.log");
    let stdout = File::create(&log_path)
        .with_context(|| format!("创建 subs-check 日志失败：{}", log_path.display()))?;
    let stderr = File::create(&err_path)
        .with_context(|| format!("创建 subs-check 错误日志失败：{}", err_path.display()))?;
    let mut command = Command::new(exe);
    command
        .arg("-f")
        .arg(config_path)
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    // 不在子进程里清除 HTTP(S)_PROXY：subs-check 的节点客户端自建 DialContext，
    // 测活本身已是直连；环境代理只用于拉取订阅，保留它可减少 GitHub 源超时。
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .spawn()
        .with_context(|| format!("启动 subs-check 失败：{}", exe.display()))
}

// ---------------------------------------------------------------------------
// 输入/配置
// ---------------------------------------------------------------------------

fn http_urls(sources: &[(String, String)]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, url) in sources {
        let url = url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            continue;
        }
        if seen.insert(url.to_string()) {
            out.push(url.to_string());
        }
    }
    out
}

fn resolve_exe(cfg: &Config) -> Result<PathBuf> {
    let raw = cfg.require("subs_check.exe")?;
    let path = PathBuf::from(raw);
    Ok(absolute(cfg, &path))
}

/// 绝对路径：相对路径按仓库根解析。subs-check 的 `-f` 和 `output-dir` 会相对
/// 其工作目录解析，必须传绝对路径，否则输出会落到错误位置。
fn absolute(cfg: &Config, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cfg.root.join(path)
    }
}

fn resolve_workdir(cfg: &Config, exe: &Path) -> PathBuf {
    let raw = cfg.get_str("subs_check.workdir", "");
    let path = if raw.trim().is_empty() {
        exe.parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| cfg.root.clone())
    } else {
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            path
        } else {
            cfg.root.join(path)
        }
    };
    path
}

/// 生成最小化、安全的 subs-check 配置：只测活，不测速/流媒体，不启用 Sub-Store
/// 或外部订阅更新，输出只写本轮运行目录。
fn build_config(cfg: &Config, urls: &[String], output_dir: &Path) -> Value {
    let mut node_types = cfg.get_string_list("subs_check.node_types");
    if node_types.is_empty() {
        node_types = vec![
            "ss".to_string(),
            "vmess".to_string(),
            "vless".to_string(),
            "trojan".to_string(),
            "hysteria2".to_string(),
            "tuic".to_string(),
        ];
    }
    json!({
        "print-progress": false,
        "concurrent": cfg.get_i64("subs_check.concurrent", 50).clamp(1, 512),
        "shuffle-test-order": true,
        "check-interval": 1440,
        "success-limit": cfg.get_i64("subs_check.success_limit", 300).max(0),
        "timeout": cfg.get_i64("subs_check.check_timeout_ms", 5000).clamp(100, 60_000),
        "alive-test-url": cfg.get_str(
            "subs_check.alive_test_url",
            "https://www.gstatic.com/generate_204",
        ),
        "speed-test-url": "",
        "media-check": false,
        "keep-days": 0,
        "enable-web-ui": false,
        "rename-node": false,
        "save-method": "local",
        "listen-port": format!(
            "127.0.0.1:{}",
            cfg.get_i64("subs_check.listen_port", 18199).clamp(1, 65535)
        ),
        "sub-store-port": "",
        "mihomo-api-url": "",
        "mihomo-api-secret": "",
        // 订阅下载复用本项目配置的代理；节点测活仍由 subs-check 自建直连客户端。
        "proxy": cfg.get_str("network.proxy", ""),
        "sub-urls": urls,
        "node-type": node_types,
        "sub-urls-concurrent": cfg.get_i64("subs_check.sub_urls_concurrent", 20).clamp(1, 128),
        "sub-urls-retry": cfg.get_i64("subs_check.sub_urls_retry", 1).clamp(0, 10),
        "output-dir": output_dir.to_string_lossy(),
        "dns": { "enable": false }
    })
}

/// 结果文件写完的标志：连续两次轮询大小一致且非空。旧文件已在启动前删除。
fn output_ready(path: &Path, last_len: &mut u64, stable: &mut u8) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() < 20 {
        return false;
    }
    if meta.len() == *last_len {
        *stable = stable.saturating_add(1);
    } else {
        *last_len = meta.len();
        *stable = 0;
    }
    *stable >= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_with_root(root: &Path) -> Config {
        Config {
            data: crate::config::defaults(),
            source: None,
            root: root.to_path_buf(),
        }
    }

    #[test]
    fn http_urls_keeps_order_and_drops_non_http() {
        let sources = vec![
            ("a".to_string(), "https://example.com/a".to_string()),
            ("b".to_string(), "file:///tmp/b".to_string()),
            ("c".to_string(), "http://example.com/c".to_string()),
            ("d".to_string(), "https://example.com/a".to_string()),
        ];
        assert_eq!(
            http_urls(&sources),
            vec![
                "https://example.com/a".to_string(),
                "http://example.com/c".to_string()
            ]
        );
    }

    #[test]
    fn build_config_disables_unsafe_features() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg_with_root(dir.path());
        let value = build_config(
            &cfg,
            &["https://example.com/sub".to_string()],
            &dir.path().join("out"),
        );
        assert_eq!(value["media-check"], json!(false));
        assert_eq!(value["enable-web-ui"], json!(false));
        assert_eq!(value["sub-store-port"], json!(""));
        assert_eq!(value["mihomo-api-url"], json!(""));
        assert_eq!(value["save-method"], json!("local"));
        assert_eq!(value["proxy"], json!("http://127.0.0.1:7897"));
        assert_eq!(value["success-limit"], json!(300));
        assert_eq!(value["sub-urls-retry"], json!(1));
        assert_eq!(value["sub-urls-concurrent"], json!(20));
        assert_eq!(
            value["node-type"],
            json!(["ss", "vmess", "vless", "trojan", "hysteria2", "tuic"])
        );
        assert_eq!(value["sub-urls"], json!(["https://example.com/sub"]));
        assert_eq!(value["listen-port"], json!("127.0.0.1:18199"));
        assert_eq!(value["dns"]["enable"], json!(false));
    }

    #[test]
    fn resolve_exe_uses_repo_root_for_relative_path() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg_with_root(dir.path());
        let mut cfg = cfg;
        cfg.data["subs_check"] = json!({"exe": "data/external/subs-check/subs-check.exe"});
        let exe = resolve_exe(&cfg).unwrap();
        assert_eq!(
            exe,
            dir.path().join("data/external/subs-check/subs-check.exe")
        );
    }

    #[test]
    fn output_ready_requires_stable_nonempty_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("all.yaml");
        let mut last_len = 0;
        let mut stable = 0;
        assert!(!output_ready(&path, &mut last_len, &mut stable));

        std::fs::write(&path, b"proxies: []\n").unwrap();
        assert!(!output_ready(&path, &mut last_len, &mut stable));
        assert!(!output_ready(&path, &mut last_len, &mut stable));

        std::fs::write(&path, b"proxies:\n  - type: vless\n    server: a.example\n").unwrap();
        assert!(!output_ready(&path, &mut last_len, &mut stable));
        assert!(output_ready(&path, &mut last_len, &mut stable));
    }
}
