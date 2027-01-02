//! 真实流量验证：只有 gstatic/google/cloudflare 都通过才算可用。
//!
//! 免费节点里大量「延迟正常但一用就断」的假节点，握手测速无法识别，
//! 所以下发前必须过一次真实 HTTPS 请求。
//!
//! 核心流程：
//!
//! - [`select`] 按「地区 → UDP → 最快样本」的顺序抽样，按连接配置去重；
//! - [`run`] 读 `scan.json`，建立直连会话（关闭 TUN 或启用旁路）、起临时内核（优先单核 `IN-USER` 并发路由，不支持时回退多核 `GLOBAL`），
//!   并发请求各节点的检查站点，全部必需站点匹配才写 `_https_ok=true`；
//! - TUN 用 RAII guard + Ctrl-C 兜底恢复，二者共享一次性状态；
//! - `_https` 结构为 `{key: [status, ms]}`，异常为 `[0, "ErrorName"]`。

use std::collections::HashSet;
use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};

use crate::core::TempCore;
use crate::types::{Config, Node, Run, VerifyArgs};
use crate::util;
use crate::workers::{with_direct_session, write_window, ClientRequest, CorePool, DirectRoute};

mod selection;
pub use selection::select;
mod checks;
mod scheduler;
use checks::*;
use scheduler::ProbeScheduler;

type Check = (&'static str, &'static str);

/// 可选的检查站点。是否请求、是否参与判定由验证计划决定。
const CHECKS: [Check; 4] = [
    ("gstatic", "https://www.gstatic.com/generate_204"),
    ("google", "https://www.google.com/generate_204"),
    ("cf", "https://www.cloudflare.com/cdn-cgi/trace"),
    ("github", "https://api.github.com/zen"),
];

struct CheckPlan {
    require: Value,
    sites: Vec<Check>,
}

pub(crate) fn validate_rules(cfg: &Config) -> Result<()> {
    check_plan(cfg, false).map(drop)
}
fn check_plan(cfg: &Config, diagnostics: bool) -> Result<CheckPlan> {
    let require = cfg
        .get_value("verify.require")
        .context("缺少 verify.require")?;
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
pub use cnodes_domain::quality::https_ok;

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

fn prepare_selection(cfg: &Config, run: &Run, args: &VerifyArgs) -> Result<(CheckPlan, Vec<Node>)> {
    let plan = check_plan(cfg, args.diagnostics)?;
    let scan_raw = util::read_json(&run.file("scan.json"), Value::Null)?;
    if scan_raw.is_null() {
        bail!("{} 缺少 scan.json，请先运行 `cnodes.cmd scan`", run.name());
    }
    let scan = scan_nodes(scan_raw)?;
    let sel = select(cfg, &scan, args.limit);
    if sel.is_empty() {
        bail!("没有进入 HTTPS 验证的扫描样本");
    }
    let sites: Vec<_> = plan.sites.iter().map(|(key, _)| *key).collect();
    util::log(format!(
        "验证样本 {}，检查站点 {}",
        sel.len(),
        sites.join(", ")
    ));
    Ok((plan, sel))
}

/// 在已打开的共享 TUN 会话内执行验证，优先复用扫描阶段已启动的健康临时内核池。
pub(crate) fn run_in_window(
    cfg: &Config,
    run: &Run,
    args: &VerifyArgs,
    cores: &CorePool,
    tun: &crate::tun::TunGuard,
) -> Result<Vec<Node>> {
    let started = Instant::now();
    let (plan, mut sel) = prepare_selection(cfg, run, args)?;
    verify_selected(cfg, run, &mut sel, cores, tun, &plan)?;
    write_window(run, "verify", "验证", started);
    Ok(sel)
}

/// 执行验证，返回带 `_https_ok` 的样本并写 `verified.json`。
pub fn run(cfg: &Config, run: &Run, args: &VerifyArgs) -> Result<Vec<Node>> {
    let mut cfg_owned;
    let cfg = if let Some(ref bypass) = args.bypass {
        crate::config::validate_bypass_mode(bypass)?;
        cfg_owned = cfg.clone();
        cfg_owned.data["network"]["bypass_mode"] = serde_json::json!(bypass);
        &cfg_owned
    } else {
        cfg
    };
    let (plan, mut sel) = prepare_selection(cfg, run, args)?;

    run_observed(cfg, run, &plan, &mut sel, &|| Ok(()), &mut |_| {})
}

pub(crate) enum MaintainStep {
    Prepared,
    Verified,
}

pub(crate) fn run_for_maintain(
    cfg: &Config,
    run: &Run,
    check: &dyn Fn() -> Result<()>,
    observe: impl FnMut(MaintainStep),
) -> Result<Vec<Node>> {
    let args = VerifyArgs::default();
    let (plan, mut sel) = prepare_selection(cfg, run, &args)?;
    run_observed(cfg, run, &plan, &mut sel, check, &mut { observe })
}

fn run_observed(
    cfg: &Config,
    run: &Run,
    plan: &CheckPlan,
    sel: &mut [Node],
    check: &dyn Fn() -> Result<()>,
    observe: &mut dyn FnMut(MaintainStep),
) -> Result<Vec<Node>> {
    let tun_started = Instant::now();
    let result = with_direct_session(cfg, run, check, |cores, tun| {
        crate::workers::check_interface_dns(cfg, tun, sel.iter(), &cores.dns)?;
        observe(MaintainStep::Prepared);
        verify_selected(cfg, run, sel, cores, tun, plan)?;
        observe(MaintainStep::Verified);
        Ok(())
    });
    write_window(run, "verify", "验证", tun_started);
    result?;
    Ok(sel.to_vec())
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

enum ActiveBackend {
    Direct {
        direct: DirectRoute,
        clients: Vec<crate::workers::DirectWorkerClient>,
        workers: usize,
    },
    Global {
        clients: Vec<crate::workers::Lane<reqwest::blocking::Client>>,
    },
}

impl ActiveBackend {
    fn lanes(&self) -> usize {
        match self {
            Self::Direct { workers, .. } => *workers,
            Self::Global { clients } => clients.len(),
        }
    }

    fn defer_min_fresh(&self) -> usize {
        match self {
            // 单核 IN-USER 切换零开销，只要队列还有未测节点就立即异步延后重试。
            Self::Direct { .. } => 1,
            Self::Global { clients } => clients.len(),
        }
    }

    fn acquire_client(
        &self,
        index: usize,
        name: &str,
        cores: &CorePool,
    ) -> Result<Option<&reqwest::blocking::Client>> {
        match self {
            Self::Direct {
                direct, clients, ..
            } => {
                cores.ensure_primary_running(&direct.control)?;
                clients[index].select(direct.username(name)?)?;
                Ok(Some(clients[index].client()))
            }
            Self::Global { clients } => {
                if !cores.switch(clients[index].slot, name)? {
                    return Ok(None);
                }
                Ok(Some(&clients[index].client))
            }
        }
    }

    fn after_first_attempt(
        &self,
        index: usize,
        cores: &CorePool,
        direct_active: &mut bool,
    ) -> Result<bool> {
        match self {
            Self::Direct { direct, .. } => {
                cores.ensure_primary_running(&direct.control)?;
                if !*direct_active {
                    cores.stats.mark_direct_worker(index);
                    *direct_active = true;
                }
                Ok(true)
            }
            Self::Global { clients } => cores.completed(clients[index].slot),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_retry(
        &self,
        index: usize,
        cores: &CorePool,
        tun: &crate::tun::TunGuard,
        retry: bool,
        plan: &CheckPlan,
        res: &mut Map<String, Value>,
        check: impl Fn() -> Map<String, Value>,
        retry_backoff_us: &std::sync::atomic::AtomicUsize,
        final_checks: &std::sync::atomic::AtomicUsize,
        final_recovered: &std::sync::atomic::AtomicUsize,
    ) -> Result<bool> {
        match self {
            Self::Direct { direct, .. } => {
                cores.ensure_primary_running(&direct.control)?;
                if retry && isolated_transport(res, &plan.require) {
                    tun.ensure_active()?;
                    let at = Instant::now();
                    cores.stats.wait(RETRY_BACKOFF);
                    retry_backoff_us.fetch_add(
                        at.elapsed().as_micros() as usize,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    tun.ensure_active()?;
                    cores.ensure_primary_running(&direct.control)?;
                    // Keep this worker's credentials fixed. Never merge successes
                    // from different attempts into a synthetic passing result.
                    *res = cores.stats.request(check);
                    cores.ensure_primary_running(&direct.control)?;
                    final_checks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    final_recovered.fetch_add(
                        usize::from(https_ok(res, &plan.require)),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                }
                Ok(true)
            }
            Self::Global { clients } => cores.completed(clients[index].slot),
        }
    }

    fn return_clients(self, cores: &CorePool) {
        if let Self::Direct {
            direct, clients, ..
        } = self
        {
            cores.put_direct_clients(&direct, clients);
        }
    }
}

/// 关闭 TUN 之后的实际验证流程；任何错误都由 [`run`] 统一清理。
fn verify_selected(
    cfg: &Config,
    run: &Run,
    sel: &mut [Node],
    cores: &CorePool,
    tun: &crate::tun::TunGuard,
    plan: &CheckPlan,
) -> Result<()> {
    let launch_started = Instant::now();
    let concurrency = cfg.concurrency()?;
    let verify_limit = i64::from(concurrency.verify.workers);
    let direct_limit = concurrency.verify.concurrency.min(sel.len()).max(1);
    let (names, alive, backend) = if let Some(reused_names) = cores.reusable_primary_names(sel) {
        let alive: HashSet<String> = reused_names.iter().cloned().collect();
        if let Some(direct) = cores
            .primary_direct_route()?
            .filter(|d| reused_names.iter().all(|n| d.users.contains_key(n)))
        {
            cores.begin_direct(direct_limit);
            util::log(format!(
                "复用扫描临时内核（直连路由，并发 {direct_limit}，用时 {:.2}s）",
                launch_started.elapsed().as_secs_f64()
            ));
            let built = cores.take_direct_clients(&direct, direct_limit)?;
            (
                reused_names,
                alive,
                ActiveBackend::Direct {
                    direct,
                    clients: built,
                    workers: direct_limit,
                },
            )
        } else {
            let profiles: Vec<Node> = sel.iter().map(util::strip_meta).collect();
            let clients = cores.reuse_or_start_clients(&ClientRequest {
                cfg,
                run,
                tun,
                profiles: &profiles,
                limit: verify_limit,
                make: build_proxy_client,
            })?;
            util::log(format!(
                "复用扫描临时内核池（{} 个，用时 {:.2}s）",
                clients.len(),
                launch_started.elapsed().as_secs_f64()
            ));
            (reused_names, alive, ActiveBackend::Global { clients })
        }
    } else {
        if cores.started() > 0 {
            cores.close_all();
        }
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

        cores.start(0, tun, || {
            TempCore::for_probe(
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
            .map(|node| util::nstr_or(node, "name", "").to_string())
            .collect();
        if let Some(direct) = cores.primary_direct_route()? {
            cores.begin_direct(direct_limit);
            util::log(format!(
                "临时内核校验及启动用时 {:.2}s（直连路由，并发 {direct_limit}）",
                launch_started.elapsed().as_secs_f64()
            ));
            let built = cores.take_direct_clients(&direct, direct_limit)?;
            (
                names,
                alive,
                ActiveBackend::Direct {
                    direct,
                    clients: built,
                    workers: direct_limit,
                },
            )
        } else {
            let clients = cores.clients(&ClientRequest {
                cfg,
                run,
                tun,
                profiles: &profiles,
                limit: verify_limit,
                make: build_proxy_client,
            })?;
            util::log(format!(
                "临时内核校验及启动用时 {:.2}s",
                launch_started.elapsed().as_secs_f64()
            ));
            (names, alive, ActiveBackend::Global { clients })
        }
    };

    let lanes = backend.lanes();
    match &backend {
        ActiveBackend::Direct { workers, .. } => {
            util::log(format!("验证并发 {workers}（单核直连路由）"));
        }
        ActiveBackend::Global { clients } => {
            util::log(format!("验证内核数 {}", clients.len()));
        }
    }
    let checks_started = Instant::now();
    let durations = Mutex::new(Vec::new());
    let recovered = std::sync::atomic::AtomicUsize::new(0);
    let retry = cfg.get_bool("verify.retry_transport", true);
    let retries = std::sync::atomic::AtomicUsize::new(0);
    let final_checks = std::sync::atomic::AtomicUsize::new(0);
    let final_recovered = std::sync::atomic::AtomicUsize::new(0);
    // LPT（最长延迟优先）排程：把高延迟或未测速节点放在栈顶优先派出，同时用 idx 倒序保持同速节点的原始次序。
    let pending = ProbeScheduler::new(lpt_queue(sel));
    let first_failed = std::sync::atomic::AtomicUsize::new(0);
    let deferred = std::sync::atomic::AtomicUsize::new(0);
    let first_transport = std::sync::atomic::AtomicUsize::new(0);
    let retry_backoff_us = std::sync::atomic::AtomicUsize::new(0);
    let progress = crate::progress::Progress::new("HTTPS", names.len());
    let work = |index: usize| -> Result<()> {
        let mut direct_active = false;
        loop {
            tun.ensure_active()?;
            let Some(job) = pending.next() else {
                return Ok(());
            };
            if let Some(wait) = job.remaining() {
                let at = Instant::now();
                cores.stats.wait(wait);
                retry_backoff_us.fetch_add(
                    at.elapsed().as_micros() as usize,
                    std::sync::atomic::Ordering::Relaxed,
                );
                tun.ensure_active()?;
            }
            let retried = job.retry_at.is_some();
            let (idx, node) = job.item;
            let name = &names[idx];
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

            let Some(client) = backend.acquire_client(index, name, cores)? else {
                pending.requeue((idx, node), job.retry_at);
                return Ok(());
            };
            tun.ensure_active()?;
            // 等本节点的所有请求返回后才允许下一次路由切换或 GLOBAL 切换。
            let check = || {
                run_checks(&plan.sites, |url| {
                    let t = Instant::now();
                    let response = check_once(client, url);
                    durations
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(t.elapsed().as_millis() as u64);
                    response
                })
            };
            let first = cores.stats.request(check);
            if !backend.after_first_attempt(index, cores, &mut direct_active)? {
                pending.requeue((idx, node), job.retry_at);
                return Ok(());
            }
            if !retried {
                first_failed.fetch_add(
                    usize::from(!https_ok(&first, &plan.require)),
                    std::sync::atomic::Ordering::Relaxed,
                );
                first_transport.fetch_add(
                    first.values().filter(|v| is_transport(v)).count(),
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
            let mut node = node;
            let (mut res, retried) = if !retried && retry && retryable(&first, &plan.require) {
                tun.ensure_active()?;
                match pending.defer_with_min_fresh(
                    (idx, node),
                    RETRY_BACKOFF,
                    lanes,
                    backend.defer_min_fresh(),
                ) {
                    Ok(()) => {
                        deferred.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        continue;
                    }
                    Err((_, returned)) => node = returned,
                }
                // At the tail, avoid another switch and keep ownership until all checks finish.
                let mut initial = Some(first);
                attempt_group_with_wait(
                    &plan.require,
                    true,
                    RETRY_BACKOFF,
                    || initial.take().unwrap_or_else(|| cores.stats.request(check)),
                    || tun.ensure_active(),
                    |d| {
                        let at = Instant::now();
                        cores.stats.wait(d);
                        retry_backoff_us.fetch_add(
                            at.elapsed().as_micros() as usize,
                            std::sync::atomic::Ordering::Relaxed,
                        );
                    },
                )?
            } else {
                (first, retried)
            };
            if retried {
                if !backend.finalize_retry(
                    index,
                    cores,
                    tun,
                    retry,
                    plan,
                    &mut res,
                    check,
                    &retry_backoff_us,
                    &final_checks,
                    &final_recovered,
                )? {
                    pending.requeue((idx, node), Some(Instant::now()));
                    return Ok(());
                }
                retries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if https_ok(&res, &plan.require) {
                    recovered.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }

            util::log(format!(
                "  {} {:>5}ms {:<9} {}:{} exit={} g={} go={} cf={} gh={}",
                if https_ok(&res, &plan.require) {
                    "OK "
                } else {
                    "BAD"
                },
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

            *node = cnodes_domain::node::Candidate::from_raw(std::mem::take(node))
                .verify(res, &plan.require)
                .map(|n| n.into_node())
                .unwrap_or_else(|n| n);
            progress.tick();
        }
    };
    let drain_result = crate::workers::drain(lanes, work);
    backend.return_clients(cores);
    drain_result?;
    tun.ensure_active()?;
    drop(pending);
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
    let mut metrics = json!({"latency_ms":crate::metrics::distribution(durations.into_inner().unwrap_or_default()),"switch_failures":cores.failures(),"init_failures":cores.init_failures(),
        "first_failed_nodes":first_failed.into_inner(),"first_transport_failures":first_transport.into_inner(),
        "final_failed_nodes":sel.len()-ok-rejected,"deferred_retries":deferred.into_inner(),
        "retry_backoff_ms":retry_backoff_us.into_inner()/1000,
        "isolated_rechecks":final_checks.into_inner(),"isolated_recovered":final_recovered.into_inner(),
        "core_rejected":rejected,"http_failures":http,"transport_failures":failures.values().sum::<usize>(),"recovered":recovered.into_inner(),"retries":retries.into_inner(),"lanes":lanes,"cores":cores.started(),"https_ms":checks_started.elapsed().as_millis(),
        "selected":sel.len(),"passed":ok,"transport_errors":failures});
    cores.stats.record(&mut metrics);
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

fn lpt_queue(sel: &mut [Node]) -> Vec<(usize, &mut Node)> {
    let mut queue: Vec<(usize, &mut Node)> = sel.iter_mut().enumerate().collect();
    // 先按 LPT 弹出优先级（高延迟/未测速在前，同延迟按原始下标升序）排序，
    // 再按小写 server 计数分配波次，避免同一上游地址在首批并发撞车。
    queue.sort_by(|(ia, a), (ib, b)| {
        let key = |node: &Node| {
            let best = util::ni64_or(node, "_best", 0);
            if best > 0 {
                best
            } else {
                i64::MAX
            }
        };
        key(b).cmp(&key(a)).then_with(|| ia.cmp(ib))
    });
    let mut seen_servers = std::collections::HashMap::<String, usize>::new();
    let mut ranked: Vec<(usize, usize, usize, &mut Node)> = queue
        .into_iter()
        .enumerate()
        .map(|(lpt_rank, (idx, node))| {
            let server = util::nstr_or(node, "server", "")
                .trim()
                .to_ascii_lowercase();
            let wave = if server.is_empty() {
                0
            } else {
                let count = seen_servers.entry(server).or_insert(0);
                let wave = *count;
                *count += 1;
                wave
            };
            (wave, lpt_rank, idx, node)
        })
        .collect();
    ranked.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
    ranked
        .into_iter()
        .map(|(_, _, idx, node)| (idx, node))
        .collect()
}

/// 指向临时内核混合端口的 HTTP 客户端。
///
/// 禁止连接复用：mihomo 的 GLOBAL 只在建立代理连接时生效，复用旧连接会让
/// 后续节点沿用上一个节点的出口（Python 的 urllib 每次新建连接）。
fn build_proxy_client(mixed_port: i64) -> Result<reqwest::blocking::Client> {
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{mixed_port}"))?;
    Ok(reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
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
        assert!(https_ok(&regular_results, &regular.require));
        let diagnostic_results = run_checks(&diagnostic.sites, check);
        assert!(https_ok(&diagnostic_results, &diagnostic.require));
        assert_eq!(
            diagnostic_results.keys().collect::<Vec<_>>(),
            ["gstatic", "google", "cf", "github"]
        );

        cfg.data["verify"]["require"]["github"] = Value::from(200);
        let required = check_plan(&cfg, false).unwrap();
        assert_eq!(required.sites, CHECKS);
        assert!(!https_ok(&diagnostic_results, &required.require));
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

    #[test]
    fn lpt_queue_pops_slow_and_unmeasured_nodes_first_preserving_ties() {
        let mut nodes: Vec<Node> = [
            json!({"name": "fast", "_best": 100}),
            json!({"name": "slow", "_best": 900}),
            json!({"name": "unmeasured"}),
            json!({"name": "fast2", "_best": 100}),
            json!({"name": "zero", "_best": 0}),
        ]
        .into_iter()
        .map(|v| v.as_object().unwrap().clone())
        .collect();

        let mut queue = lpt_queue(&mut nodes);
        let mut pop_order = Vec::new();
        while let Some((idx, node)) = queue.pop() {
            pop_order.push((idx, node["name"].as_str().unwrap().to_string()));
        }
        assert_eq!(
            pop_order,
            vec![
                (2, "unmeasured".to_string()),
                (4, "zero".to_string()),
                (1, "slow".to_string()),
                (0, "fast".to_string()),
                (3, "fast2".to_string()),
            ]
        );
    }

    #[test]
    fn lpt_queue_spreads_same_server_nodes_across_waves() {
        let mut nodes: Vec<Node> = [
            json!({"name": "s1-slow-a", "server": "Edge.Example.com", "_best": 3400}),
            json!({"name": "s1-slow-b", "server": "edge.example.com", "_best": 3200}),
            json!({"name": "s2-mid", "server": "other.example.com", "_best": 2100}),
            json!({"name": "s1-fast", "server": "edge.example.com", "_best": 900}),
            json!({"name": "s3-fast", "server": "third.example.com", "_best": 800}),
        ]
        .into_iter()
        .map(|v| v.as_object().unwrap().clone())
        .collect();

        let mut queue = lpt_queue(&mut nodes);
        let mut pop_order = Vec::new();
        while let Some((idx, node)) = queue.pop() {
            pop_order.push((idx, node["name"].as_str().unwrap().to_string()));
        }
        assert_eq!(
            pop_order,
            vec![
                (0, "s1-slow-a".to_string()),
                (2, "s2-mid".to_string()),
                (4, "s3-fast".to_string()),
                (1, "s1-slow-b".to_string()),
                (3, "s1-fast".to_string()),
            ]
        );
    }
}
