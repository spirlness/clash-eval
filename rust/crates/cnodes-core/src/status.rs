//! 一屏状态：运行目录、订阅、Clash 控制面、手机端服务。
//!
//! 只读汇总，不修改任何状态；常规展示时各段失败只打印，不中断后续输出
//! （`--check` 模式下任一健康检查异常返回非零退出码）。控制器请求必须直连，由 [`crate::net::api`] 保证。

use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};

use crate::build_phone;
use crate::net;
use crate::ops;
use crate::state::list_runs;
use crate::types::{Config, StatusArgs};
use crate::util::{self, log, value_string};

/// 端口探测超时（与 Python `settimeout(1.2)` 一致）。
const PORT_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
/// 控制器请求超时（与 Python `timeout=4` 一致）。
const CONTROLLER_TIMEOUT: Duration = Duration::from_secs(4);
/// 运行目录摘要最多展示的条数。
const RUN_LINES: usize = 5;
/// 手机端默认端口（配置缺省时）。
const DEFAULT_PHONE_PORT: i64 = 59192;

/// 探测本机端口是否在监听（Python `_port_open(port, host="127.0.0.1")`）。
pub fn port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, PORT_PROBE_TIMEOUT).is_ok()
}

/// `status` 子命令：打印运行目录、订阅、控制器与手机端状态。
pub fn run(cfg: &Config, args: &StatusArgs) -> Result<()> {
    report(cfg, args.check, false, false)
}

fn print_status(
    cfg: &Config,
    health: &ops::HealthReport,
    listening: bool,
    http: bool,
    subscription: Result<(PathBuf, usize, String)>,
    controller: Result<(String, String, Option<String>)>,
    daemon: Option<&Value>,
) -> Result<()> {
    log("== 运行目录 ==");
    let runs = list_runs(cfg);
    if runs.is_empty() {
        log("  （空）");
    }
    for run in runs.iter().take(RUN_LINES) {
        let stats = lenient_object(&run.file("pool-stats.json"));
        let mut parts: Vec<String> = Vec::new();
        if let Some(union) = stats.get("union").filter(|value| util::truthy(value)) {
            parts.push(format!("池{}", value_string(union)));
        }
        for (file, label) in [("scan.json", "扫描"), ("verified.json", "验证")] {
            match util::read_json(&run.file(file), Value::Null) {
                Ok(Value::Array(items)) => parts.push(format!("{label}{}", items.len())),
                Ok(_) => {}
                Err(err) => {
                    parts.push(format!("{label}读取失败"));
                    log(format!("  !! {} 的 {file} 损坏：{err:#}", run.name()));
                }
            }
        }
        let detail = if parts.is_empty() {
            "（仅源）".to_string()
        } else {
            parts.join(" ")
        };
        log(format!("  {:<18} {}", run.name(), detail));
    }
    if let Some(latest) = runs.first() {
        let stats = lenient_object(&latest.file("pool-stats.json"));
        if !stats.is_empty() {
            log(format!(
                "  最近新增 {}，合并池 {}",
                stats
                    .get("new")
                    .map_or_else(|| "None".to_string(), value_string),
                stats
                    .get("union")
                    .map_or_else(|| "None".to_string(), value_string),
            ));
        }
    }

    log("== 电脑订阅 ==");
    match subscription {
        Ok((path, proxies, groups)) => {
            log(format!("  {}", path.display()));
            log(format!("  节点 {proxies}，分组 {groups}"));
        }
        Err(err) => log(format!("  读取失败：{err:#}")),
    }

    log("== Clash 控制面 ==");
    match controller {
        Ok((mode, tun, global)) => {
            log(format!("  mode={mode}  tun={tun}"));
            if let Some(now) = global {
                log(format!("  GLOBAL={now}"));
            }
        }
        Err(err) => log(format!("  不可达：{err:#}")),
    }

    log("== 手机端 ==");
    let out = cfg.path("paths.output", Some("output/shadowrocket"))?;
    let active = crate::phone_output::active_dir(&out)?;
    log(format!(
        "  {}（{} 张二维码）",
        active.display(),
        count_pngs(&active)?
    ));
    log(format!(
        "  订阅 {}",
        crate::phone_output::display_url(&build_phone::sub_url(cfg))
    ));
    log(format!(
        "  Clash 订阅 {}",
        crate::phone_output::display_url(&build_phone::clash_sub_url(cfg))
    ));
    log(format!("  局域网 IP {}", build_phone::lan_ip(cfg)));
    let port = cfg
        .get_i64("phone.port", DEFAULT_PHONE_PORT)
        .clamp(0, i64::from(u16::MAX)) as u16;

    log(format!(
        "  端口 {port}：{}",
        if listening { "监听中" } else { "未监听" }
    ));

    log("== 无人值守 ==");
    log(format!("  HTTP 内容与活动版本一致 {http}"));
    if let Some(d) = daemon.and_then(Value::as_object) {
        let state = d.get("state").and_then(Value::as_str).unwrap_or("-");
        let mut line = format!(
            "  守护进程：state={state} pid={} 计划={} 成功={} 失败={}",
            d.get("pid").map_or_else(|| "-".to_string(), value_string),
            d.get("schedule").map_or("-", |v| v.as_str().unwrap_or("-")),
            d.get("runs_completed")
                .map_or_else(|| "0".to_string(), value_string),
            d.get("runs_failed")
                .map_or_else(|| "0".to_string(), value_string),
        );
        if let Some(last_status) = d
            .get("last_status")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            line.push_str(&format!(" 最近={last_status}"));
        }
        if let Some(last_run) = d
            .get("last_run_at")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            line.push_str(&format!(" 上次={last_run}"));
        }
        if let Some(next) = d
            .get("next_run_at")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            line.push_str(&format!(" 下次={next}"));
        }
        if state != "stopped" && d.get("alive").and_then(Value::as_bool) == Some(false) {
            line.push_str(" [进程已退出，快照陈旧]");
        }
        log(line);
    }
    if let Some((name, summary)) = health.latest.as_ref() {
        log(format!(
            "  最近维护 {}：{}，{}",
            name,
            summary.status,
            summary.finished_at.as_deref().unwrap_or("未完成")
        ));
        if let Some(stage) = summary.failed_stage.as_ref() {
            log(format!("  失败阶段：{stage}"));
        }
        log(format!(
            "  电脑下发：{}",
            if summary.pc_applied {
                "已下发"
            } else {
                "未下发"
            }
        ));
    } else {
        log("  无维护摘要（旧版本运行或尚未执行 maintain）");
    }
    if let Some((name, summary)) = health.last_success.as_ref() {
        let age = summary
            .age()
            .map(|age| format!("{} 小时前", age.as_secs() / 3600))
            .unwrap_or_else(|| "时间未知".to_string());
        log(format!("  最近成功 {name}（{age}）"));
    }
    if health.healthy() {
        log("  健康检查：正常");
    } else {
        for alert in &health.alerts {
            log(format!("  !! {alert}"));
        }
    }
    Ok(())
}

fn lenient_object(path: &Path) -> Map<String, Value> {
    match read_object(path) {
        Ok(map) => map,
        Err(err) => {
            log(format!("  !! {} 读取失败：{err:#}", path.display()));
            Map::new()
        }
    }
}

/// 读取订阅文件，返回（路径、节点数、分组摘要）。
fn subscription_summary(cfg: &Config) -> Result<(PathBuf, usize, String)> {
    cfg.require("clash.subscription")?;
    let path = cfg.path("clash.subscription", None)?;
    let data = util::load_yaml(&path).with_context(|| path.display().to_string())?;
    let Value::Object(sub) = data else {
        bail!("订阅文件不是 YAML 映射：{}", path.display());
    };
    let proxies = sub
        .get("proxies")
        .and_then(Value::as_array)
        .map_or(0, |items| items.len());
    let mut groups: Vec<String> = Vec::new();
    if let Some(items) = sub.get("proxy-groups").and_then(Value::as_array) {
        for item in items {
            let Value::Object(group) = item else {
                bail!("proxy-groups 项不是映射");
            };
            let name = group
                .get("name")
                .ok_or_else(|| anyhow::anyhow!("proxy-groups 项缺少 name"))?;
            let count = group
                .get("proxies")
                .and_then(Value::as_array)
                .map_or(0, |proxies| proxies.len());
            groups.push(format!("{}({count})", value_string(name)));
        }
    }
    Ok((path, proxies, groups.join(", ")))
}

/// 读取控制器 `/configs` 与 `/proxies/GLOBAL`。
///
/// 返回（mode、tun.enable、GLOBAL）。`/proxies/GLOBAL` 失败时按 Python 行为静默忽略。
fn clash_summary(cfg: &Config) -> Result<(String, String, Option<String>)> {
    let text = net::api(cfg, "/configs", "GET", None, Some(CONTROLLER_TIMEOUT))?;
    let conf: Value = serde_json::from_str(&text).context("控制器响应不是合法 JSON")?;
    if !conf.is_object() {
        bail!("控制器响应不是 JSON 对象");
    }
    let mode = conf
        .get("mode")
        .map_or_else(|| "None".to_string(), value_string);
    let tun = conf
        .get("tun")
        .and_then(Value::as_object)
        .and_then(|tun| tun.get("enable"))
        .map_or_else(|| "None".to_string(), value_string);
    let global = net::api(
        cfg,
        "/proxies/GLOBAL",
        "GET",
        None,
        Some(CONTROLLER_TIMEOUT),
    )
    .ok()
    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    // Python 在响应不是对象时会在 `.get` 处抛异常并被内层 `except` 吞掉，
    // 因此这里同样静默跳过；对象里缺少 `now` 时仍打印 `None`。
    .filter(Value::is_object)
    .map(|value| {
        value
            .get("now")
            .map_or_else(|| "None".to_string(), value_string)
    });
    Ok((mode, tun, global))
}

/// 读取 JSON 对象；缺失、`null` 或其他类型都当作空对象（Python 的 `... or {}`）。
fn read_object(path: &Path) -> Result<Map<String, Value>> {
    Ok(match util::read_json(path, Value::Object(Map::new()))? {
        Value::Object(map) => map,
        _ => Map::new(),
    })
}

/// 统计输出目录顶层的 `*.png` 数量（对应 Python 的 `out.glob("*.png")`）。
fn count_pngs(dir: &Path) -> Result<usize> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut count = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .to_lowercase()
            .ends_with(".png")
        {
            count += 1;
        }
    }
    Ok(count)
}

fn http_matches_file(
    client: &reqwest::blocking::Client,
    url: &str,
    expected: &[u8],
) -> Result<bool> {
    use std::io::Read;
    let response = client.get(url).send()?;
    if response.status() != 200 {
        return Ok(false);
    }
    let mut body = Vec::new();
    response
        .take(expected.len().saturating_add(1) as u64)
        .read_to_end(&mut body)?;
    Ok(body == expected)
}

fn phone_http_client() -> Result<&'static reqwest::blocking::Client> {
    static PHONE_HTTP_CLIENT: std::sync::OnceLock<reqwest::blocking::Client> =
        std::sync::OnceLock::new();
    if let Some(client) = PHONE_HTTP_CLIENT.get() {
        return Ok(client);
    }
    let built = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(3))
        .build()?;
    let _ = PHONE_HTTP_CLIENT.set(built);
    Ok(PHONE_HTTP_CLIENT.get().expect("PHONE_HTTP_CLIENT 已初始化"))
}

pub fn phone_http(cfg: &Config) -> Result<bool> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let active = crate::phone_output::active_dir(&cfg.path("paths.output", None)?)?;
    let expected = std::fs::read(active.join("shadowrocket-sub.txt"))?;
    let decoded = STANDARD.decode(std::str::from_utf8(&expected)?.trim())?;
    if decoded.is_empty()
        || !std::str::from_utf8(&decoded)?
            .lines()
            .all(|l| l.contains("://"))
    {
        return Ok(false);
    }
    let port = cfg.get_i64("phone.port", 59192);
    let prefix = match crate::phone_output::resolve_phone_token(cfg, false)
        .ok()
        .flatten()
    {
        Some(tok) => format!("/{tok}"),
        None => String::new(),
    };
    let client = phone_http_client()?;
    if !http_matches_file(
        client,
        &format!("http://127.0.0.1:{port}{prefix}/shadowrocket-sub.txt"),
        &expected,
    )? {
        return Ok(false);
    }
    let clash_path = active.join("clash.yaml");
    if clash_path.is_file() {
        let clash_expected = std::fs::read(&clash_path)?;
        if clash_expected.is_empty()
            || !http_matches_file(
                client,
                &format!("http://127.0.0.1:{port}{prefix}/clash.yaml"),
                &clash_expected,
            )?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn process_alive(pid: u32) -> Option<bool> {
    if pid == 0 {
        return Some(false);
    }
    #[cfg(target_os = "linux")]
    {
        let stat_path = format!("/proc/{pid}/stat");
        match std::fs::read_to_string(&stat_path) {
            Ok(stat) => {
                // `/proc/<pid>/stat` 格式为 `<pid> (<comm>) <state> ...`，跳过可能含空格的 comm。
                let state = stat
                    .rsplit_once(')')
                    .and_then(|(_, rest)| rest.trim_start().chars().next());
                Some(state != Some('Z'))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(false),
            Err(_) => None,
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        const STILL_ACTIVE: u32 = 259;
        const ERROR_ACCESS_DENIED: i32 = 5;
        // SAFETY: 仅申请查询权限打开指定 PID 句柄并交由 OwnedHandle 自动释放。
        unsafe {
            let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if raw.is_null() {
                return Some(
                    std::io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED),
                );
            }
            let handle = OwnedHandle::from_raw_handle(raw);
            let mut code = 0u32;
            (GetExitCodeProcess(handle.as_raw_handle(), &mut code) != 0)
                .then_some(code == STILL_ACTIVE)
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .ok()
            .map(|st| st.success())
    }
}

fn read_daemon_status(cfg: &Config) -> Option<Value> {
    let path = cfg
        .path("paths.data", Some("data"))
        .ok()?
        .join("ops")
        .join("daemon-status.json");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    let Value::Object(raw) = util::read_json(&path, Value::Null).ok()? else {
        return None;
    };
    let state = raw
        .get("state")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let mut safe = Map::new();
    for key in [
        "state",
        "pid",
        "schedule",
        "runs_completed",
        "runs_failed",
        "last_status",
        "last_run_at",
        "next_run_at",
    ] {
        if let Some(val) = raw.get(key) {
            safe.insert(key.to_string(), val.clone());
        }
    }
    let alive = if state == "stopped" {
        Some(false)
    } else {
        raw.get("pid")
            .and_then(Value::as_u64)
            .and_then(|p| u32::try_from(p).ok())
            .and_then(process_alive)
    };
    if let Some(is_alive) = alive {
        safe.insert("alive".to_string(), Value::Bool(is_alive));
    }
    Some(Value::Object(safe))
}

pub fn snapshot(cfg: &Config) -> Result<Value> {
    collect(cfg, true, false)
}
pub fn report(cfg: &Config, check: bool, json_mode: bool, verbose: bool) -> Result<()> {
    let value = collect(cfg, json_mode, verbose)?;
    if json_mode {
        println!("{value}");
    }
    if check && value["healthy"] != true {
        bail!("详细健康检查失败")
    }
    Ok(())
}
fn collect(cfg: &Config, json_mode: bool, verbose: bool) -> Result<Value> {
    let listening = port_open(cfg.get_i64("phone.port", 59192) as u16);
    let mut report = ops::health(cfg, listening)?;
    let http = listening && phone_http(cfg).unwrap_or(false);
    let controller = clash_summary(cfg);
    let subscription = subscription_summary(cfg);
    let daemon = read_daemon_status(cfg);
    let mut reasons = Vec::new();
    if !report.healthy() {
        reasons.push("maintenance_or_port");
    }
    for (failed, code, message) in [
        (!http, "phone_http", "手机订阅缺失或 HTTP 内容异常"),
        (controller.is_err(), "controller", "控制器不可达或响应异常"),
        (subscription.is_err(), "subscription", "电脑订阅读取失败"),
    ] {
        if failed {
            report.alerts.push(message.to_owned());
            reasons.push(code);
        }
    }
    let ok = report.healthy();
    if json_mode {
        let latest = report.latest.map(|(name, s)| {
            let stages = s
                .stages
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "name":r.name,"duration_ms":r.duration_ms,"status":r.status
                    })
                })
                .collect::<Vec<_>>();
            serde_json::json!({
                "run":name,"status":s.status,"stage":s.current_stage,"duration_ms":s.duration_ms,
                "counts":s.counts,"pc_applied":s.pc_applied,"phone_published":s.phone_published,
                "failed_stage":s.failed_stage,"stages":stages
            })
        });
        let snapshot = serde_json::json!({
            "healthy":ok,"phone_http":http,"controller":controller.is_ok(),"reasons":reasons,
            "latest":latest,"alerts":report.alerts.len(),"daemon":daemon
        });
        return Ok(snapshot);
    } else {
        print_status(
            cfg,
            &report,
            listening,
            http,
            subscription,
            controller,
            daemon.as_ref(),
        )?;
        if verbose {
            history(cfg, 5)?;
        }
    }
    Ok(serde_json::json!({"healthy":ok}))
}
fn yes_no(value: bool) -> &'static str {
    if value {
        "是"
    } else {
        "否"
    }
}

pub fn history(cfg: &Config, last: usize) -> Result<()> {
    for run in list_runs(cfg).into_iter().take(last) {
        match ops::read_summary(&run) {
            Ok(Some(s)) => {
                use crate::pipeline::Mode;
                let mode = match s.mode {
                    Some(Mode::Daily) => "日常",
                    Some(Mode::Quick) => "快速",
                    Some(Mode::Full) => "全量",
                    Some(Mode::Custom) => "自定义",
                    None => "旧版",
                };
                let status = match s.status.as_str() {
                    "success" => "成功",
                    "failed" => "失败",
                    "running" => "进行中或中断",
                    other => other,
                };
                log(format!(
                    "{} {} {mode}{} {:.1}s HTTPS {}/{} 手机发布 {} 电脑下发 {}",
                    run.name(),
                    status,
                    if s.preview { "预览" } else { "" },
                    s.duration_ms as f64 / 1000.,
                    s.counts.https_ok,
                    s.counts.verified,
                    s.phone_published.map(yes_no).unwrap_or("未记录"),
                    yes_no(s.pc_applied)
                ));
                for stage in s.stages {
                    log(format!(
                        "  {} {} {:.1}s",
                        stage.name,
                        stage.status,
                        stage.duration_ms as f64 / 1000.
                    ))
                }
            }
            Ok(None) => log(format!(
                "{} 分步运行或旧版，扫描 {} 验证 {}",
                run.name(),
                yes_no(run.file("scan.json").exists()),
                yes_no(run.file("verified.json").exists())
            )),
            Err(_) => log(format!("{} 摘要损坏", run.name())),
        }
        for record in ops::manual_records(&run) {
            log(format!(
                "  手动 {} {} {:.1}s",
                record.name,
                record.status,
                record.duration_ms as f64 / 1000.
            ));
        }
    }
    Ok(())
}
fn probe_controller_hint(cfg: &Config) -> Option<String> {
    match net::controller_request(cfg, "/configs", "GET", None, Some(CONTROLLER_TIMEOUT)) {
        Ok(resp) => {
            let status = resp.status();
            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                return Some(format!(
                    "控制器返回 HTTP {}，请核对 config/settings.yaml 中的 clash.secret 是否与客户端一致",
                    status.as_u16()
                ));
            }
            if !status.is_success() {
                return Some(format!(
                    "控制器返回 HTTP {}，请确认 clash.controller 指向外部控制端口（而非代理端口）",
                    status.as_u16()
                ));
            }
            match resp.text().and_then(|t| {
                serde_json::from_str::<Value>(&t)
                    .map(|v| v.is_object())
                    .map_err(|_| unreachable!())
            }) {
                Ok(true) => None,
                _ => Some(
                    "控制器响应不是合法 JSON 对象，请确认 clash.controller 指向外部控制端口"
                        .to_string(),
                ),
            }
        }
        Err(err)
            if err
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout) =>
        {
            Some("连接控制器超时，请检查 Clash 客户端是否卡顿及本机回环网络".to_string())
        }
        Err(err)
            if err
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_connect) =>
        {
            Some(format!(
                "无法连接控制器 {}，请确认 Clash 客户端已启动且地址/端口正确",
                net::controller_endpoint(cfg)
            ))
        }
        Err(_) => Some("访问控制器失败，请核对 clash.controller 与 clash.secret 配置".to_string()),
    }
}

fn phone_http_hint(cfg: &Config) -> String {
    let Ok(out) = cfg.path("paths.output", Some("output/shadowrocket")) else {
        return "paths.output 配置无效，请检查 config/settings.yaml".to_string();
    };
    let active = crate::phone_output::active_dir(&out).unwrap_or(out);
    if !active.join("shadowrocket-sub.txt").is_file() {
        return "尚未生成手机订阅文件，请先运行 `cnodes maintain` 或 `cnodes build-phone` 后再检查"
            .to_string();
    }
    let port = cfg
        .get_i64("phone.port", DEFAULT_PHONE_PORT)
        .clamp(0, i64::from(u16::MAX)) as u16;
    if !port_open(port) {
        return format!(
            "端口 {port} 未监听，请启动 `cnodes serve` / `cnodes daemon`（Windows 计划任务可用 `cnodes ops restart-serve`）"
        );
    }
    "端口已监听但内容或令牌不匹配，请重启订阅服务或检查是否有旧进程占用该端口".to_string()
}

pub fn doctor(cfg: &Config) -> Result<()> {
    let mut failures = 0;
    let mut check = |label: &str, ok: bool, hint: Option<String>| {
        log(format!("[{}] {label}", if ok { "OK" } else { "FAIL" }));
        if !ok {
            if let Some(text) = hint {
                log(format!("  -> 提示：{text}"));
            }
            failures += 1;
        }
    };
    check(
        "配置文件",
        cfg.source.is_some(),
        Some("未加载到配置文件，请先运行 `cnodes init` 或通过 `--config <路径>` 指定".to_string()),
    );
    let exe_status = crate::core::inspect_exe(cfg);
    let (exe_ok, exe_hint) = match exe_status {
        crate::core::ExeStatus::Found(_) => (true, None),
        crate::core::ExeStatus::MissingConfig => (
            false,
            Some(
                "clash.exe 为空，请在 settings.yaml 中配置或重跑 `cnodes init --mihomo <路径>`"
                    .to_string(),
            ),
        ),
        crate::core::ExeStatus::IsDirectory(p) => (
            false,
            Some(format!(
                "clash.exe 指向目录而非可执行文件（{}），请改为 mihomo / verge-mihomo 文件路径",
                p.display()
            )),
        ),
        crate::core::ExeStatus::NotExecutable(p) => (
            false,
            Some(format!(
                "内核文件缺少可执行权限，请执行：chmod +x \"{}\"",
                p.display()
            )),
        ),
        crate::core::ExeStatus::NotFound(p) => (
            false,
            Some(format!(
                "未找到内核文件（{}），请检查 clash.exe 路径或加入 PATH",
                p.display()
            )),
        ),
    };
    check("clash.exe", exe_ok, exe_hint);

    for key in ["clash.subscription", "clash.profile", "clash.runtime"] {
        let raw = cfg.get_str(key, "");
        if raw.trim().is_empty() {
            let extra = if key == "clash.profile" {
                "（仅影响电脑端 --apply 下发；若使用远程订阅，请在 Clash Verge 新建 Local Profile 后填入）"
            } else {
                "（请运行 `cnodes init` 或在 config/settings.yaml 中手动填写）"
            };
            check(key, false, Some(format!("{key} 未配置{extra}")));
            continue;
        }
        let path = cfg.path(key, None)?;
        check(
            key,
            path.is_file(),
            Some(format!(
                "文件不存在：{}，请核对路径或客户端配置",
                path.display()
            )),
        );
    }

    let mmdb_path = cfg.path("paths.coretest", None)?.join("Country.mmdb");
    let (mmdb_ok, mmdb_hint) = if !mmdb_path.exists() {
        (
            false,
            Some(format!(
                "未找到 {}，请放置合法 MaxMind Country.mmdb 或运行 `cnodes init --mmdb <路径>`",
                mmdb_path.display()
            )),
        )
    } else if !mmdb_path.is_file() {
        (
            false,
            Some(format!(
                "{} 不是普通文件，请替换为 Country.mmdb 文件",
                mmdb_path.display()
            )),
        )
    } else if crate::mmdb::CountryDb::open(&mmdb_path).is_err() {
        (
            false,
            Some(format!(
                "{} 格式无效或已损坏（可能为空文件或下载失败的网页），请替换后重试",
                mmdb_path.display()
            )),
        )
    } else {
        (true, None)
    };
    check("Country.mmdb", mmdb_ok, mmdb_hint);

    let ctrl_hint = probe_controller_hint(cfg);
    check("控制器", ctrl_hint.is_none(), ctrl_hint);

    for key in ["temp_core.port", "temp_core.mixed_port"] {
        let port = cfg.get_i64(key, 0) as u16;
        check(
            key,
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            Some(format!(
                "本机端口 {port} 已被占用或无权限绑定，请关闭占用进程或修改 {key}"
            )),
        );
    }

    let phone_ok = phone_http(cfg).unwrap_or(false);
    check(
        "手机订阅 HTTP 内容",
        phone_ok,
        (!phone_ok).then(|| phone_http_hint(cfg)),
    );

    let tun_pending = cfg
        .path("paths.data", None)?
        .join("tun-recovery.json")
        .exists();
    check(
        "无待恢复 TUN",
        !tun_pending,
        Some("存在 tun-recovery.json，请先停止调度/守护并确认 Clash 客户端运行后执行 `cnodes recover`".to_string()),
    );

    let sources_path = cfg.root.join("config/sources.txt");
    check(
        "订阅源清单",
        !crate::sources::load_sources(&sources_path).is_empty(),
        Some(format!(
            "{} 不存在或无有效订阅源行，请检查源清单格式",
            sources_path.display()
        )),
    );

    let (tx_ok, tx_hint) = match crate::build_pc::pending_state(cfg)? {
        crate::build_pc::PendingApplyState::Clean => (true, None),
        crate::build_pc::PendingApplyState::Pending(n) => (
            false,
            Some(format!(
                "存在 {n} 笔待恢复电脑下发事务（apply-journal.json），请先停止调度/守护并执行 `cnodes recover`（勿手动删除备份）"
            )),
        ),
        crate::build_pc::PendingApplyState::Corrupted(detail) => (
            false,
            Some(format!(
                "发现损坏的 apply-journal.json：{detail}（请勿删除备份目录，停止调度并按 docs/RUNBOOK.md#下发与回滚 手工核对）"
            )),
        ),
    };
    check("无待恢复电脑事务", tx_ok, tx_hint);

    if failures > 0 {
        bail!("有 {failures} 项未通过，请按上方提示修复后重跑 cnodes doctor（脱敏排查可运行 cnodes diagnose）")
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;

    fn temp_config() -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let cfg = Config::new(config::defaults(), None, dir.path().to_path_buf());
        (dir, cfg)
    }

    #[test]
    fn subscription_summary_reads_proxies_and_groups() {
        let (dir, mut cfg) = temp_config();
        let sub = dir.path().join("sub.yaml");
        std::fs::write(
            &sub,
            "proxies:\n  - name: a\n  - name: b\nproxy-groups:\n  - name: G1\n    proxies: [a]\n  - name: G2\n",
        )
        .expect("写订阅文件");
        cfg.data["clash"]["subscription"] = Value::String(sub.to_string_lossy().to_string());

        let (path, proxies, groups) = subscription_summary(&cfg).expect("解析订阅");
        assert_eq!(path, sub);
        assert_eq!(proxies, 2);
        assert_eq!(groups, "G1(1), G2(0)");
    }

    #[test]
    fn subscription_summary_requires_config() {
        let (_dir, cfg) = temp_config();
        let err = subscription_summary(&cfg).expect_err("缺少 clash.subscription 应报错");
        assert!(
            err.to_string().contains("配置缺少 clash.subscription"),
            "错误文案不一致：{err}"
        );
    }

    #[test]
    fn phone_http_checks_shadowrocket_and_clash_yaml() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let (dir, mut cfg) = temp_config();
        let out = dir.path().join("output/shadowrocket");
        std::fs::create_dir_all(&out).unwrap();
        let sr = STANDARD.encode("ss://demo@example.invalid:8388#n1\n");
        let clash = "mixed-port: 7890\nproxies: []\n";
        std::fs::write(out.join("shadowrocket-sub.txt"), &sr).unwrap();
        std::fs::write(out.join("clash.yaml"), clash).unwrap();

        let mismatch = Arc::new(AtomicBool::new(false));
        let mismatch_bg = Arc::clone(&mismatch);
        let sr_bg = sr.clone();
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let port = server.server_addr().to_ip().unwrap().port();
        cfg.data["phone"]["port"] = serde_json::json!(port);
        let server_bg = Arc::clone(&server);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                let Ok(Some(req)) = server_bg.recv_timeout(Duration::from_millis(20)) else {
                    continue;
                };
                let body = if req.url() == "/shadowrocket-sub.txt" {
                    sr_bg.as_str()
                } else if req.url() == "/clash.yaml" {
                    if mismatch_bg.load(Ordering::SeqCst) {
                        "mixed-port: 9999\n"
                    } else {
                        clash
                    }
                } else {
                    "missing"
                };
                let _ = req.respond(tiny_http::Response::from_string(body));
            }
        });

        assert!(phone_http(&cfg).unwrap());
        mismatch.store(true, Ordering::SeqCst);
        assert!(!phone_http(&cfg).unwrap());
        // 空 clash.yaml 文件即便 HTTP 也返回空串也必须判定为异常。
        std::fs::write(out.join("clash.yaml"), "").unwrap();
        assert!(!phone_http(&cfg).unwrap());
        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap();
    }

    #[test]
    fn read_daemon_status_returns_safe_fields_only() {
        let (dir, cfg) = temp_config();
        assert!(read_daemon_status(&cfg).is_none());
        let path = dir.path().join("data/ops/daemon-status.json");

        // 空对象缺少有效 state 时应返回 None。
        util::write_json(&path, &serde_json::json!({})).unwrap();
        assert!(read_daemon_status(&cfg).is_none());

        let current_pid = std::process::id();
        util::write_json(
            &path,
            &serde_json::json!({
                "state": "sleeping",
                "pid": current_pid,
                "schedule": "every 6h",
                "runs_completed": 3,
                "runs_failed": 1,
                "last_status": "ok",
                "last_run_at": "2026-12-24T00:00:00Z",
                "next_run_at": "2026-12-24T06:00:00Z",
                "sub_url": "http://127.0.0.1:59192/SECRET/shadowrocket-sub.txt",
                "clash_url": "http://127.0.0.1:59192/SECRET/clash.yaml",
                "last_error": "internal detail"
            }),
        )
        .unwrap();
        let safe = read_daemon_status(&cfg).expect("应读取守护状态");
        let text = safe.to_string();
        assert!(!text.contains("SECRET"));
        assert!(!text.contains("sub_url"));
        assert!(!text.contains("clash_url"));
        assert!(!text.contains("last_error"));
        assert_eq!(safe["state"], "sleeping");
        assert_eq!(safe["pid"], current_pid);
        assert_eq!(safe["alive"], true);
        assert_eq!(safe["runs_completed"], 3);
        assert_eq!(safe["runs_failed"], 1);

        // 进程已退出但快照未写 stopped 时，alive 必须为 false。
        util::write_json(
            &path,
            &serde_json::json!({"state": "sleeping", "pid": 999_999_999u32}),
        )
        .unwrap();
        let stale = read_daemon_status(&cfg).unwrap();
        assert_eq!(stale["alive"], false);

        // stopped 状态始终标记 alive=false。
        util::write_json(
            &path,
            &serde_json::json!({"state": "stopped", "pid": current_pid}),
        )
        .unwrap();
        let stopped = read_daemon_status(&cfg).unwrap();
        assert_eq!(stopped["alive"], false);
    }
}
