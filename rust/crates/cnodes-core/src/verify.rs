//! 真实流量验证：只有 gstatic/google/cloudflare 都通过才算可用。
//!
//! 免费节点里大量「延迟正常但一用就断」的假节点，握手测速无法识别，
//! 所以下发前必须过一次真实 HTTPS 请求。
//!
//! 与 `cnodes/verify.py` 对等：
//!
//! - [`select`] 按「地区 → UDP → 最快样本」的顺序抽样，按端点去重；
//! - [`run`] 读 `scan.json`，关 TUN、起临时内核、逐节点切换 GLOBAL，
//!   并发请求该节点的检查站点，全部必需站点匹配才写 `_https_ok=true`；
//! - TUN 用 RAII guard + Ctrl-C 兜底恢复，二者共享一次性状态；
//! - `_https` 结构为 `{key: [status, ms]}`，异常为 `[0, "ErrorName"]`。

use std::collections::HashSet;
use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use serde_json::{json, Map, Value};

use crate::core::TempCore;
use crate::types::{Config, Node, Run, VerifyArgs};
use crate::util;
use crate::workers::{with_direct, CoreGuard};

mod selection;
pub use selection::select;
mod checks;
use checks::*;

type Check = (&'static str, &'static str);

/// 可选的检查站点。是否请求、是否参与判定由验证计划决定。
const CHECKS: [Check; 4] = [
    ("gstatic", "https://www.gstatic.com/generate_204"),
    ("google", "https://www.google.com/generate_204"),
    ("cf", "https://www.cloudflare.com/cdn-cgi/trace"),
    ("github", "https://api.github.com/zen"),
];

struct CheckPlan<'a> {
    require: &'a Value,
    sites: Vec<Check>,
}

pub(crate) fn validate_rules(cfg: &Config) -> Result<()> {
    check_plan(cfg, false).map(drop)
}
fn check_plan(cfg: &Config, diagnostics: bool) -> Result<CheckPlan<'_>> {
    let require = cfg.get("verify.require").context("缺少 verify.require")?;
    let rules = require
        .as_object()
        .filter(|rules| !rules.is_empty())
        .context("verify.require 必须列出至少一个站点，例如 {gstatic: 204}")?;
    for (name, status) in rules {
        if !CHECKS.iter().any(|(key, _)| key == name) {
            bail!("verify.require 含未知站点 {name}");
        }
        if !status
            .as_f64()
            .is_some_and(|code| (200.0..300.0).contains(&code) && code.fract() == 0.0)
        {
            bail!("verify.require.{name} 必须是 200–299 的整数状态码");
        }
    }
    let sites = CHECKS
        .into_iter()
        .filter(|(key, _)| diagnostics || rules.contains_key(*key))
        .collect();
    Ok(CheckPlan { require, sites })
}

// ---------------------------------------------------------------------------
// `_https_ok` 判定
// ---------------------------------------------------------------------------

/// `verify.require` 全部匹配才为真。
///
/// `results` 是 `_https` 结构 `{key: [status, ms]}`。缺失的检查项按状态 0
/// 处理（与 Python `res.get(k, [0])[0]` 一致）。
///
/// `require` 必须是对象；非对象（如 `null`）按「不通过」处理。Python 在
/// `require.items()` 处会抛 `AttributeError` 中止验证，这里选择 fail-closed，
/// 避免把配置错误当成「全部通过」而放行节点。
pub fn https_ok(results: &Map<String, Value>, require: &Value) -> bool {
    let Value::Object(require) = require else {
        return false;
    };
    require.iter().all(|(key, want)| {
        let got = results
            .get(key)
            .and_then(|entry| entry.get(0))
            .cloned()
            .unwrap_or_else(|| Value::from(0));
        same_status(&got, want)
    })
}

/// 状态码比较：数值按值比较（Python `204 == 204.0` 为真）。
fn same_status(got: &Value, want: &Value) -> bool {
    match (got, want) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        _ => got == want,
    }
}

// ---------------------------------------------------------------------------
// 执行验证
// ---------------------------------------------------------------------------

/// 执行验证，返回带 `_https_ok` 的样本并写 `verified.json`。
pub fn run(cfg: &Config, run: &Run, args: &VerifyArgs) -> Result<Vec<Node>> {
    let plan = check_plan(cfg, args.diagnostics)?;
    let scan_raw = util::read_json(&run.file("scan.json"), Value::Null)?;
    if scan_raw.is_null() {
        bail!("{} 缺少 scan.json，请先运行 `cnodes.cmd scan`", run.name());
    }
    let scan = scan_nodes(scan_raw)?;
    let mut sel = select(cfg, &scan, args.limit);
    if sel.is_empty() {
        bail!("没有进入 HTTPS 验证的扫描样本");
    }
    let sites: Vec<_> = plan.sites.iter().map(|(key, _)| *key).collect();
    util::log(format!(
        "验证样本 {}，检查站点 {}",
        sel.len(),
        sites.join(", ")
    ));

    with_direct(cfg, run, "verify", "验证", |cores, tun| {
        verify_selected(cfg, run, &mut sel, cores, tun, &plan)
    })?;
    Ok(sel)
}

/// 解析 `scan.json`：必须是节点对象数组。
fn scan_nodes(value: Value) -> Result<Vec<Node>> {
    let Value::Array(items) = value else {
        bail!("scan.json 格式错误：应为节点数组");
    };
    let mut nodes = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Value::Object(map) => nodes.push(map),
            _ => bail!("scan.json 含非对象条目"),
        }
    }
    Ok(nodes)
}

/// 关闭 TUN 之后的实际验证流程；任何错误都由 [`run`] 统一清理。
fn verify_selected(
    cfg: &Config,
    run: &Run,
    sel: &mut [Node],
    cores: &CoreGuard,
    tun: &crate::tun::TunGuard,
    plan: &CheckPlan<'_>,
) -> Result<()> {
    // 每个样本赋予唯一的临时名称，避免上游同名节点共用验证结果。
    let mut work: Vec<Node> = Vec::with_capacity(sel.len());
    let mut names = Vec::with_capacity(sel.len());
    for (idx, node) in sel.iter().enumerate() {
        let mut clean = util::strip_meta(node);
        let name = format!("v{idx:04}");
        clean.insert("name".to_string(), Value::String(name.clone()));
        names.push(name);
        work.push(clean);
    }

    let launch_started = Instant::now();
    cores.start(0, tun, || {
        TempCore::new(
            cfg,
            work,
            "verify",
            &run.path,
            &run.log_path("temp-core"),
            false,
        )
    })?;
    let profiles = cores.get(0)?.as_ref().unwrap().nodes().to_vec();
    let alive: HashSet<_> = profiles
        .iter()
        .map(|node| util::nstr_or(node, "name", ""))
        .collect();
    let clients = cores.clients(
        cfg,
        run,
        tun,
        &profiles,
        i64::from(cfg.concurrency()?.verify.workers),
        build_proxy_client,
    )?;
    util::log(format!(
        "临时内核校验及启动用时 {:.2}s",
        launch_started.elapsed().as_secs_f64()
    ));

    let lanes = clients.len();
    util::log(format!("验证内核数 {lanes}"));
    let check_workers = rayon::ThreadPoolBuilder::new()
        .num_threads(plan.sites.len() * lanes)
        .build()
        .context("无法创建 HTTPS 检查线程池")?;
    let checks_started = Instant::now();
    let durations = Mutex::new(Vec::new());
    let recovered = std::sync::atomic::AtomicUsize::new(0);
    let retry = cfg.get_bool("verify.retry_transport", true);
    let retries = std::sync::atomic::AtomicUsize::new(0);
    let pending = Mutex::new(sel.iter_mut().enumerate().rev().collect::<Vec<_>>());
    let progress = crate::progress::Progress::new("HTTPS", names.len());
    let work = |lane: usize| -> Result<()> {
        loop {
            tun.ensure_active()?;
            let Some((idx, node)) = pending.lock().unwrap_or_else(|e| e.into_inner()).pop() else {
                return Ok(());
            };
            let name = &names[idx];
            let client = &clients[lane];
            if !alive.contains(name) {
                node.insert("_https_ok".to_string(), Value::Bool(false));
                let mut rejected = Map::new();
                rejected.insert(
                    "error".to_string(),
                    Value::String("core-rejected".to_string()),
                );
                node.insert("_https".to_string(), Value::Object(rejected));
                progress.tick();
                continue;
            }

            if let Err(err) = cores.get(lane)?.as_ref().unwrap().api(
                "/proxies/GLOBAL",
                "PUT",
                Some(&json!({"name":name})),
                None,
            ) {
                if lane == 0 {
                    return Err(err);
                }
                cores.disable(lane);
                pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((idx, node));
                util::log("辅助内核切换失败，交由主内核重试");
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(300));

            // 等本节点的所有请求返回后才允许下一次 GLOBAL 切换。
            let check = || {
                check_workers.install(|| {
                    run_checks(&plan.sites, |url| {
                        let t = Instant::now();
                        let response = check_once(client, url);
                        durations
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(t.elapsed().as_millis() as u64);
                        response
                    })
                })
            };
            let mut res = check();
            if retry && retryable(&res, plan.require) {
                tun.ensure_active()?;
                retries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // Repeat the whole check on the same GLOBAL. Never mix successful sites across attempts.
                res = check();
                if https_ok(&res, plan.require) {
                    recovered.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            let good = https_ok(&res, plan.require);

            util::log(format!(
                "  {} {:>5}ms {:<9} {}:{} exit={} g={} go={} cf={} gh={}",
                if good { "OK " } else { "BAD" },
                util::ni64_or(node, "_best", 0),
                util::nstr_or(node, "type", "?"),
                util::nstr_or(node, "server", "?"),
                util::ni64_or(node, "port", 0),
                node.get("_exit")
                    .map(util::value_string)
                    .unwrap_or_else(|| "None".to_string()),
                status_of(&res, "gstatic"),
                status_of(&res, "google"),
                status_of(&res, "cf"),
                status_of(&res, "github"),
            ));

            node.insert("_https_ok".to_string(), Value::Bool(good));
            node.insert("_https".to_string(), Value::Object(res));
            progress.tick();
        }
    };
    crate::workers::drain(lanes, work)?;
    tun.ensure_active()?;
    let ok = sel.iter().filter(|node| util::https_verified(node)).count();
    let mut http = 0;
    let mut rejected = 0;
    let mut failures = std::collections::BTreeMap::<String, usize>::new();
    for node in sel.iter() {
        if let Some(results) = node.get("_https").and_then(Value::as_object) {
            for (site, entry) in results {
                if site == "error" {
                    rejected += 1;
                } else if entry[0].as_u64().is_some_and(|code| code > 0)
                    && plan
                        .require
                        .get(site)
                        .is_some_and(|wanted| !same_status(&entry[0], wanted))
                {
                    http += 1;
                }
                if is_transport(entry) {
                    *failures
                        .entry(format!("{site}/{}", entry[1].as_str().unwrap_or("unknown")))
                        .or_default() += 1;
                }
            }
        }
    }
    let metrics = json!({"latency_ms":crate::metrics::distribution(durations.into_inner().unwrap_or_default()),"switch_failures":cores.failures(),
        "core_rejected":rejected,"http_failures":http,"transport_failures":failures.values().sum::<usize>(),"recovered":recovered.into_inner(),"retries":retries.into_inner(),"lanes":lanes,"https_ms":checks_started.elapsed().as_millis(),
        "selected":sel.len(),"passed":ok,"transport_errors":failures});
    util::write_json(&run.file("verify-metrics.json"), &metrics)?;
    util::write_json(&run.file("verified.json"), &sel)?;
    util::log(format!("真实流量通过 {ok}/{}", sel.len()));
    util::log(format!(
        "HTTPS 检查用时 {:.1}s（每节点最多 {} 个并行请求）",
        checks_started.elapsed().as_secs_f64(),
        plan.sites.len(),
    ));
    Ok(())
}

/// `res[key][0]` 的展示形式，缺失时按 Python `None` 输出。
fn status_of(res: &Map<String, Value>, key: &str) -> String {
    res.get(key)
        .and_then(|entry| entry.get(0))
        .map(util::value_string)
        .unwrap_or_else(|| "None".to_string())
}

/// 指向临时内核混合端口的 HTTP 客户端。
///
/// 禁止连接复用：mihomo 的 GLOBAL 只在建立代理连接时生效，复用旧连接会让
/// 后续节点沿用上一个节点的出口（Python 的 urllib 每次新建连接）。
fn build_proxy_client(mixed_port: i64) -> Result<reqwest::blocking::Client> {
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{mixed_port}"))?;
    Ok(reqwest::blocking::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(12))
        .pool_max_idle_per_host(0)
        .user_agent("cnodes-rust/1.0")
        .build()?)
}

// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_retry_transport_failures() {
        let required = json!({"a":200,"b":204});
        let check = |a, b| {
            retryable(
                json!({"a":[a,"TimeoutError"],"b":[b,"URLError"]})
                    .as_object()
                    .unwrap(),
                &required,
            )
        };
        assert!(check(0, 204));
        assert!(check(0, 0));
        assert!(!check(403, 0));
        assert!(!check(200, 204));
    }

    #[test]
    fn http_failure_is_not_a_transport_retry() {
        let checks = run_checks(&[("site", "unused")], |_| Err("HTTPError".into()));
        assert!(!retryable(&checks, &json!({"site":204})));
    }

    #[test]
    fn real_status_on_loopback() {
        for code in [200u16, 204, 403, 429, 500] {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let url = format!("http://{}", server.server_addr());
            let t = std::thread::spawn(move || {
                server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap()
                    .respond(tiny_http::Response::empty(code))
                    .unwrap()
            });
            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap();
            assert_eq!(check_once(&client, &url), Ok(code));
            t.join().unwrap();
        }
    }
    fn config() -> Config {
        Config {
            data: crate::config::defaults(),
            source: None,
            root: ".".into(),
        }
    }

    #[test]
    fn regular_checks_only_request_required_sites_and_keep_the_same_gate() {
        let mut cfg = config();
        let regular = check_plan(&cfg, false).unwrap();
        let diagnostic = check_plan(&cfg, true).unwrap();
        assert_eq!(regular.sites, CHECKS[..3]);
        assert_eq!(diagnostic.sites, CHECKS);

        let check = |url: &str| {
            let (key, _) = CHECKS
                .iter()
                .find(|(_, candidate)| *candidate == url)
                .unwrap();
            match *key {
                "cf" => Ok(200),
                "github" => Err("unavailable".into()),
                _ => Ok(204),
            }
        };
        let regular_results = run_checks(&regular.sites, check);
        assert_eq!(
            regular_results.keys().collect::<Vec<_>>(),
            ["gstatic", "google", "cf"]
        );
        assert!(https_ok(&regular_results, regular.require));
        let diagnostic_results = run_checks(&diagnostic.sites, check);
        assert!(https_ok(&diagnostic_results, diagnostic.require));
        assert_eq!(
            diagnostic_results.keys().collect::<Vec<_>>(),
            ["gstatic", "google", "cf", "github"]
        );

        cfg.data["verify"]["require"]["github"] = Value::from(200);
        let required = check_plan(&cfg, false).unwrap();
        assert_eq!(required.sites, CHECKS);
        assert!(!https_ok(&diagnostic_results, required.require));
    }

    #[test]
    fn invalid_site_or_status_is_rejected_before_verification() {
        let mut cfg = config();
        cfg.data["verify"]["require"]["unknown"] = Value::from(200);
        assert!(check_plan(&cfg, false)
            .err()
            .unwrap()
            .to_string()
            .contains("unknown"));
        cfg.data["verify"]["require"] = serde_json::json!({"github": 0});
        assert!(check_plan(&cfg, true)
            .err()
            .unwrap()
            .to_string()
            .contains("github"));
    }
}
