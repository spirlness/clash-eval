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

pub fn phone_http(cfg: &Config) -> Result<bool> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::io::Read;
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
    let path = match crate::phone_output::resolve_phone_token(cfg, false)
        .ok()
        .flatten()
    {
        Some(tok) => format!("/{tok}/shadowrocket-sub.txt"),
        None => "/shadowrocket-sub.txt".to_string(),
    };
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()?
        .get(format!("http://127.0.0.1:{port}{path}"))
        .send()?;
    if response.status() != 200 {
        return Ok(false);
    }
    let mut body = Vec::new();
    response
        .take(expected.len() as u64 + 1)
        .read_to_end(&mut body)?;
    Ok(body == expected)
}
pub fn report(cfg: &Config, check: bool, json_mode: bool, verbose: bool) -> Result<()> {
    let listening = port_open(cfg.get_i64("phone.port", 59192) as u16);
    let mut report = ops::health(cfg, listening)?;
    let http = listening && phone_http(cfg).unwrap_or(false);
    let controller = clash_summary(cfg);
    let subscription = subscription_summary(cfg);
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
            "latest":latest,"alerts":report.alerts.len()
        });
        println!("{snapshot}");
    } else {
        print_status(cfg, &report, listening, http, subscription, controller)?;
        if verbose {
            history(cfg, 5)?;
        }
    }
    if check && !ok {
        bail!("详细健康检查失败")
    }
    Ok(())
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
pub fn doctor(cfg: &Config) -> Result<()> {
    let mut failures = 0;
    let mut check = |label: &str, ok: bool| {
        log(format!("[{}] {label}", if ok { "OK" } else { "FAIL" }));
        if !ok {
            failures += 1
        }
    };
    check("配置文件", cfg.source.is_some());
    check("clash.exe", crate::core::resolve_exe_file(cfg).is_some());
    for key in ["clash.subscription", "clash.profile", "clash.runtime"] {
        check(key, cfg.path(key, None)?.is_file());
    }
    check(
        "Country.mmdb",
        cfg.path("paths.coretest", None)?
            .join("Country.mmdb")
            .is_file(),
    );
    check("控制器", clash_summary(cfg).is_ok());
    for key in ["temp_core.port", "temp_core.mixed_port"] {
        check(
            key,
            std::net::TcpListener::bind(("127.0.0.1", cfg.get_i64(key, 0) as u16)).is_ok(),
        )
    }
    check("手机订阅 HTTP 内容", phone_http(cfg).unwrap_or(false));
    check(
        "无待恢复 TUN",
        !cfg.path("paths.data", None)?
            .join("tun-recovery.json")
            .exists(),
    );
    check(
        "订阅源清单",
        !crate::sources::load_sources(&cfg.root.join("config/sources.txt")).is_empty(),
    );
    check("无待恢复电脑事务", !crate::build_pc::pending(cfg)?);
    if failures > 0 {
        bail!("有 {failures} 项未通过，请核对配置、服务和恢复记录")
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;

    fn temp_config() -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().expect("创建临时目录");
        let cfg = Config {
            data: config::defaults(),
            source: None,
            root: dir.path().to_path_buf(),
        };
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
}
