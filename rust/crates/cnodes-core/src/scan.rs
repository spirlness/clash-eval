//! 直连扫描：TCP 可达性 → 临时内核握手 → 复测延迟 → 真实出口。
//!
//! 默认关闭 TUN 时生命周期固定为「读原状态 → 关 → 控制探测 → finally 恢复」
//! （启用 `--bypass` 时走物理网卡或进程直连旁路）：RAII guard 覆盖错误/panic，ctrlc 处理器在
//! Ctrl-C 时按原状态恢复一次并关闭临时内核，随后 `exit(130)`；guard 与
//! ctrlc 共享「是否已恢复」标记，避免重复恢复。

mod budget;
mod cache;
mod exit;
mod handshake;
mod history;
mod retention;
#[cfg(test)]
mod retry_bench;
use budget::apply_budget;
use cache::*;
#[cfg(test)]
use exit::exit_burst;
use exit::{probe_exits, unknown_exit};
#[cfg(test)]
use handshake::retry_recent;
use history::{recent_verified, RecentVerified};
use retention::Retention;
use std::collections::{HashMap, HashSet};

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use rayon::prelude::*;
use serde_json::{json, Map, Value};

use crate::core::TempCore;
use crate::net;
use crate::parsing::is_valid;
use crate::sanitize::clean_node;
use crate::types::{Config, Node, Run, ScanArgs};
use crate::util::{
    self, endpoint_key, identity_key, log, nbool, nstr, read_json, value_string, write_json,
};
use crate::workers::{with_direct, write_window, CorePool};

/// 走 UDP 的协议：不做 TCP 握手，直接塞进临时内核。
const UDP_TYPES: [&str; 2] = ["hysteria2", "tuic"];

fn is_udp(node: &Node) -> bool {
    nstr(node, "type").is_some_and(|kind| UDP_TYPES.contains(&kind))
}

// ---------------------------------------------------------------------------
// 候选组装
// ---------------------------------------------------------------------------

/// 只保留 JSON 数组里的对象项；Python 的 `add()` 同样跳过非 dict。
fn node_objects(value: Value) -> Vec<Node> {
    match value {
        Value::Array(items) => items
            .into_iter()
            .filter_map(|item| match item {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn load_pool(run: &Run) -> Result<Vec<Node>> {
    let geo = run.file("pool-geo.json");
    let path = if geo.exists() {
        geo
    } else {
        run.file("pool.json")
    };
    let value = read_json(&path, Value::Array(Vec::new()))?;
    Ok(node_objects(value))
}

/// `None` 表示 new.json 缺失（或内容为 `null`），此时回退到 pool。
fn load_new(run: &Run) -> Result<Option<Vec<Node>>> {
    let value = read_json(&run.file("new.json"), Value::Null)?;
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(node_objects(value)))
}

fn load_subscription(cfg: &Config, skip: bool) -> Result<Vec<Node>> {
    if skip {
        return Ok(Vec::new());
    }
    cfg.require("clash.subscription")?;
    let path = cfg.path("clash.subscription", None)?;
    let value = util::load_yaml(&path)
        .map_err(|err| anyhow!("读取订阅失败（{}）：{err}", path.display()))?;
    let mapping = value
        .as_object()
        .ok_or_else(|| anyhow!("订阅文件不是 YAML 映射：{}", path.display()))?;
    Ok(match mapping.get("proxies") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_object().cloned())
            .collect(),
        // Python 迭代非列表的 truthy 值只会得到字符串/键，全部被 add() 跳过。
        _ => Vec::new(),
    })
}

fn srv_cc(node: &Node) -> String {
    node.get("_srv_cc")
        .map(value_string)
        .unwrap_or_default()
        .to_uppercase()
}

/// 组装候选：当天新增 + 历史池中的 UDP/reality + 当前订阅节点。
pub fn build_candidates(cfg: &Config, run: &Run, args: &ScanArgs) -> Result<Vec<Node>> {
    let sub_nodes = load_subscription(cfg, args.no_sub)?;
    collect_candidates(run, args, &sub_nodes)
}

fn collect_candidates(run: &Run, args: &ScanArgs, sub_nodes: &[Node]) -> Result<Vec<Node>> {
    let pool = load_pool(run)?;
    let new = load_new(run)?;

    let country = args.country.as_deref().unwrap_or("").to_uppercase();
    let mut picked: Vec<Node> = Vec::new();
    let mut seen = HashSet::new();

    let mut add = |p: &Node, why: &str| {
        let key = identity_key(p);
        if !seen.insert(key) {
            return;
        }
        let mut q = p.clone();
        q.insert("_why".to_string(), Value::String(why.to_string()));
        picked.push(q);
    };

    if !country.is_empty() {
        for p in &pool {
            if srv_cc(p) == country {
                add(p, "geo");
            }
        }
        for p in sub_nodes {
            if srv_cc(p) == country {
                add(p, "sub");
            }
        }
    } else {
        match &new {
            Some(new_nodes) => {
                for p in new_nodes {
                    add(p, "new");
                }
            }
            None => {
                for p in &pool {
                    add(p, "pool");
                }
            }
        }
        for p in &pool {
            if is_udp(p) {
                add(p, "udp");
            } else if nbool(p, "reality-opts") {
                add(p, "reality");
            }
        }
        if args.all {
            for p in &pool {
                add(p, "pool");
            }
        }
        for p in sub_nodes {
            add(p, "sub");
        }
    }

    if !country.is_empty() && picked.is_empty() {
        bail!("池中没有 _srv_cc={country} 的节点，请先运行 `cnodes.cmd geo --country {country}`");
    }
    if args.limit > 0 {
        picked.truncate(args.limit);
    }
    Ok(picked)
}

// ---------------------------------------------------------------------------
// tcp-cache.json：兼容新旧两种历史格式
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 出口探测（经临时内核混合端口的代理）
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 日志辅助：尽量贴近 Python 的 str()/repr()
// ---------------------------------------------------------------------------

fn py_int_list(values: &[i64]) -> String {
    let items: Vec<String> = values.iter().map(i64::to_string).collect();
    format!("[{}]", items.join(", "))
}

fn py_repr_value(value: &Value) -> String {
    match value {
        Value::String(text) => format!("'{text}'"),
        other => value_string(other),
    }
}

fn counter_repr<'a>(values: impl Iterator<Item = Option<&'a Value>>) -> String {
    let mut keys: Vec<Value> = Vec::new();
    let mut counts: Vec<usize> = Vec::new();
    for value in values {
        let key = value.cloned().unwrap_or(Value::Null);
        match keys.iter().position(|existing| *existing == key) {
            Some(index) => counts[index] += 1,
            None => {
                keys.push(key);
                counts.push(1);
            }
        }
    }
    let items: Vec<String> = keys
        .iter()
        .zip(counts)
        .map(|(key, count)| format!("{}: {count}", py_repr_value(key)))
        .collect();
    format!("{{{}}}", items.join(", "))
}

// ---------------------------------------------------------------------------
// 扫描主流程
// ---------------------------------------------------------------------------

fn server_string(node: &Node) -> String {
    node.get("server").map(value_string).unwrap_or_default()
}

fn node_name(node: &Node) -> String {
    nstr(node, "name").unwrap_or_default().to_string()
}

#[derive(Default)]
struct NodeMeta {
    source: Value,
    reason: Value,
    region: Value,
    ip: Option<String>,
    ms: Option<i64>,
}

fn push_sample(
    nodes: &mut Vec<Node>,
    meta: &mut HashMap<String, NodeMeta>,
    mut node: Node,
    ip: Option<String>,
    ms: Option<i64>,
) {
    let name = format!("m{:04}", nodes.len());
    let mut take = |k: &str| node.remove(k).unwrap_or(Value::Null);
    meta.insert(
        name.clone(),
        NodeMeta {
            source: take("_src"),
            reason: take("_why"),
            region: take("_srv_cc"),
            ip,
            ms,
        },
    );
    node.insert("name".into(), Value::String(name));
    nodes.push(node);
}

/// 一轮或多轮 delay 的结果。
struct DelaySample {
    node: Node,
    rounds: Vec<i64>,
    best: i64,
}

pub(crate) struct PreparedCandidates {
    tcp_c: Vec<Node>,
    udp_c: Vec<Node>,
    recent: RecentVerified,
    retention: Retention,
    raw_candidates: usize,
}

/// 准备扫描候选（读取订阅、清洗、预算分配、拆分 TCP/UDP），不触碰 TUN。
pub(crate) fn prepare_candidates(
    cfg: &Config,
    run_dir: &Run,
    args: &ScanArgs,
) -> Result<PreparedCandidates> {
    let subscription = load_subscription(cfg, args.no_sub)?;
    let cands = collect_candidates(run_dir, args, &subscription)?;
    log(format!("候选 {} 条", cands.len()));

    let mut cleaned: Vec<Node> = Vec::new();
    let mut seen = HashSet::new();
    for p in &cands {
        let Some(mut q) = clean_node(p) else {
            continue;
        };
        if !is_valid(&q, true) || !seen.insert(identity_key(&q)) {
            continue;
        }
        for key in ["_why", "_src", "_srv_cc"] {
            let value = p.get(key).cloned().unwrap_or(Value::Null);
            q.insert(key.to_string(), value);
        }
        cleaned.push(q);
    }
    let raw_candidates = cleaned.len();
    let (mut recent, mut retention) = recent_verified(cfg);
    if !cfg.get_bool("scan.quality_budget", false) {
        recent.productive.clear();
    }
    retention.record_candidates(&seen);
    drop(seen);
    let max_profiles = cfg.get_i64("scan.max_profiles", 6144).max(0) as usize;
    let max_per_endpoint = cfg.get_i64("scan.max_profiles_per_endpoint", 4).max(0) as usize;
    if !args.all && !cleaned.is_empty() && (max_profiles > 0 || max_per_endpoint > 0) {
        let subscribed: HashSet<_> = subscription
            .iter()
            .filter_map(clean_node)
            .map(|node| identity_key(&node))
            .collect();
        let before = cleaned.len();
        let input_endpoints = cleaned
            .iter()
            .map(endpoint_key)
            .collect::<HashSet<_>>()
            .len();
        cleaned = apply_budget(
            cleaned,
            &subscribed,
            &recent.identities,
            max_profiles,
            max_per_endpoint,
            &util::today(),
            &recent.productive,
        );
        let selected_endpoints = cleaned
            .iter()
            .map(endpoint_key)
            .collect::<HashSet<_>>()
            .len();
        log(format!(
            "扫描预算：配置 {}/{}，端点 {selected_endpoints}/{input_endpoints}，延后 {} 份配置",
            cleaned.len(),
            before,
            before - cleaned.len()
        ));
    }
    retention.record_selected(&cleaned);
    let (udp_c, tcp_c): (Vec<_>, Vec<_>) = cleaned.into_iter().partition(is_udp);
    log(format!("清洗后 TCP {} + UDP {}", tcp_c.len(), udp_c.len()));
    Ok(PreparedCandidates {
        tcp_c,
        udp_c,
        recent,
        retention,
        raw_candidates,
    })
}

/// 在已打开的共享 TUN 会话内执行扫描并保留临时内核池供后续阶段复用。
pub(crate) fn run_in_window(
    cfg: &Config,
    run_dir: &Run,
    prepared: PreparedCandidates,
    cores: &CorePool,
    tun: &crate::tun::TunGuard,
) -> Result<Vec<Node>> {
    let started = Instant::now();
    let result = scan_with_tun(cfg, run_dir, &prepared, cores, tun);
    write_window(run_dir, "scan", "扫描", started);
    result
}

/// 执行扫描，返回可用节点并写 `scan.json`。
pub fn run(cfg: &Config, run_dir: &Run, args: &ScanArgs) -> Result<Vec<Node>> {
    let mut cfg_owned;
    let cfg = if let Some(ref bypass) = args.bypass {
        crate::config::validate_bypass_mode(bypass)?;
        cfg_owned = cfg.clone();
        cfg_owned.data["network"]["bypass_mode"] = serde_json::json!(bypass);
        &cfg_owned
    } else {
        cfg
    };
    let prepared = prepare_candidates(cfg, run_dir, args)?;

    with_direct(cfg, run_dir, "scan", "扫描", |cores, tun| {
        scan_with_tun(cfg, run_dir, &prepared, cores, tun)
    })
}

// Retry only a failed, uncached endpoint with a previously verified identity.
// Several credentials may share that endpoint; schedule at most one new probe.
fn recent_failures<'a>(
    tcp: &[Node],
    todo: &'a [(String, &Node)],
    recent: &RecentVerified,
    fresh: &HashMap<String, (String, i64)>,
) -> Vec<(&'a str, &'a Node)> {
    if recent.identities.is_empty() || todo.is_empty() {
        return Vec::new();
    }
    let eligible: HashSet<_> = tcp
        .iter()
        .filter_map(|node| {
            let key = cache_key(node);
            (!fresh.contains_key(&key) && recent.matches(&key, node)).then_some(key)
        })
        .collect();
    todo.iter()
        .filter(|(key, _)| eligible.contains(key))
        .take(64)
        .map(|(key, node)| (key.as_str(), *node))
        .collect()
}

fn scan_with_tun(
    cfg: &Config,
    run_dir: &Run,
    prepared: &PreparedCandidates,
    core_guard: &CorePool,
    tun: &crate::tun::TunGuard,
) -> Result<Vec<Node>> {
    let tcp_c = prepared.tcp_c.as_slice();
    let udp_c = prepared.udp_c.as_slice();
    let recent = &prepared.recent;
    let retention = &prepared.retention;
    let raw_candidates = prepared.raw_candidates;
    // --- TCP 探测（带缓存） -------------------------------------------------
    let cache_path = run_dir.file("tcp-cache.json");
    let cache = load_tcp_cache(&cache_path)?;
    let mut seen = HashSet::new();
    let todo: Vec<(String, &Node)> = tcp_c
        .iter()
        .filter_map(|node| {
            let key = cache_key(node);
            (!cache.contains_key(&key) && seen.insert(key.clone())).then_some((key, node))
        })
        .collect();
    log(format!(
        "TCP 探测：{} 份连接配置，待测 {} 个端点",
        tcp_c.len(),
        todo.len()
    ));

    let started = Instant::now();
    let tcp_workers = cfg.concurrency()?.scan.tcp_workers.max(1);
    let tcp_timeout = Duration::from_secs_f64(cfg.get_f64("scan.tcp_timeout", 2.2).max(0.001));
    let dns = &core_guard.dns;
    crate::workers::check_interface_dns(cfg, tun, tcp_c.iter().chain(udp_c), dns)?;
    let progress = crate::progress::Progress::new("TCP", todo.len());
    let probes: Vec<(&str, net::TcpProbe)> = if todo.is_empty() {
        Vec::new()
    } else {
        let mut todo_refs: Vec<(&str, &Node)> =
            todo.iter().map(|(k, n)| (k.as_str(), *n)).collect();
        // Change dispatch order only. Keep original retry, output and tie-break order.
        if !recent.slow.is_empty() {
            todo_refs.sort_by_key(|(k, _)| !recent.slow.contains(*k));
        }
        let check_fake_ip = crate::bypass::active_outbound().is_some();
        let (first_probes, fake_ip_detected) = net::tcp_probe_batch_with_fake_dns(
            &todo_refs,
            tcp_timeout,
            dns,
            tcp_workers,
            check_fake_ip,
            &|| progress.tick(),
            &|| tun.cancelled(),
        );
        if fake_ip_detected && crate::bypass::active_outbound().is_some() {
            let mut sample: Vec<&Node> = {
                let cache_guard = dns.lock().unwrap_or_else(|e| e.into_inner());
                let mut seen_hosts = HashSet::new();
                tcp_c
                    .iter()
                    .chain(udp_c)
                    .filter(|node| {
                        let Some(host) = nstr(node, "server") else {
                            return false;
                        };
                        cache_guard
                            .get(host)
                            .and_then(|v| *v)
                            .is_some_and(net::is_fake_ip)
                            && seen_hosts.insert(host.to_ascii_lowercase())
                    })
                    .take(16)
                    .collect()
            };
            if sample.is_empty() {
                let mut seen_hosts = HashSet::new();
                sample = tcp_c
                    .iter()
                    .chain(udp_c)
                    .filter(|node| {
                        let Some(host) = nstr(node, "server")
                            .map(str::trim)
                            .filter(|h| !h.is_empty())
                        else {
                            return false;
                        };
                        host.parse::<std::net::IpAddr>().is_err()
                            && seen_hosts.insert(host.to_ascii_lowercase())
                    })
                    .take(16)
                    .collect();
            }
            crate::workers::handle_interface_fake_dns(cfg, tun, &sample, dns)?;
            let retry_progress = crate::progress::Progress::new("TCP", todo_refs.len());
            net::tcp_probe_batch_with_fake_dns(
                &todo_refs,
                tcp_timeout,
                dns,
                tcp_workers,
                false,
                &|| retry_progress.tick(),
                &|| tun.cancelled(),
            )
            .0
        } else {
            first_probes
        }
    };
    tun.ensure_active()?;
    let latency = crate::metrics::distribution(
        probes
            .iter()
            .map(|(_, p)| (p.resolve_time + p.connect_time).as_millis() as u64)
            .collect(),
    );
    let resolve_time: Duration = probes.iter().map(|(_, probe)| probe.resolve_time).sum();
    let connect_time: Duration = probes.iter().map(|(_, probe)| probe.connect_time).sum();
    let mut fresh: HashMap<_, _> = probes
        .into_iter()
        .filter_map(|(key, probe)| probe.connected.map(|result| (key.to_owned(), result)))
        .collect();
    let retry = recent_failures(tcp_c, &todo, recent, &fresh);
    let tcp_retries = retry.len();
    let initial_open = fresh.len();
    if !retry.is_empty() {
        tun.ensure_active()?;
        for (key, probe) in net::tcp_probe_batch(
            &retry,
            tcp_timeout,
            dns,
            tcp_workers.min(32),
            &|| {},
            &|| tun.cancelled(),
        ) {
            if let Some(result) = probe.connected {
                fresh.insert(key.to_owned(), result);
            }
        }
        tun.ensure_active()?;
    }
    let tcp_recovered = fresh.len() - initial_open;
    let tcp_ms = started.elapsed().as_millis();
    log(format!(
        "TCP 开放 {}/{}，用时 {:.0}s",
        fresh.len(),
        todo.len(),
        started.elapsed().as_secs_f64()
    ));
    log(format!(
        "TCP 工作线程累计：解析 {:.1}s，建连 {:.1}s，缓存端点 {}",
        resolve_time.as_secs_f64(),
        connect_time.as_secs_f64(),
        cache.len(),
    ));

    let mut rows = build_rows(tcp_c, &fresh, &cache);
    save_tcp_cache(&cache_path, &rows)?;
    rows.sort_by_key(|row| row.ms);

    log(format!("TCP 开放端点对应 {} 份连接配置", rows.len()));

    // --- 命名并组装握手样本（TCP 先行，UDP 直接加入） -----------------------
    let mut nodes: Vec<Node> = Vec::new();
    let mut meta: HashMap<String, NodeMeta> = HashMap::new();
    for row in rows {
        push_sample(&mut nodes, &mut meta, row.node, row.ip, Some(row.ms));
    }
    for node in udp_c {
        push_sample(&mut nodes, &mut meta, node.clone(), None, None);
    }
    let submitted = nodes.len();
    let prior_submitted = retention.count(&nodes);
    log(format!("握手样本 {}", nodes.len()));
    if nodes.is_empty() {
        log("没有可达候选，本次扫描为空");
        let empty = json!({"candidates":tcp_c.len()+udp_c.len(),"raw_candidates":raw_candidates,
            "tcp_retries":tcp_retries,"tcp_recovered":tcp_recovered,"tcp_ms":tcp_ms,"tcp_attempts":todo.len(),"tcp_passed":fresh.len(),"passed":0,
            "tcp_workers_configured":tcp_workers,"tcp_workers":net::effective_tcp_workers(tcp_workers,todo.len()),"latency_ms":latency,"unknown_exits":0,
            "retention":retention.record(0,0,0),"init_failures":0});
        write_json(&run_dir.file("scan-metrics.json"), &empty)?;
        write_json(&run_dir.file("scan.json"), &Value::Array(Vec::new()))?;
        return Ok(Vec::new());
    }

    // --- 临时内核握手 -------------------------------------------------------
    let launch_started = Instant::now();
    core_guard.start(0, tun, || {
        TempCore::for_probe(
            cfg,
            nodes,
            "scan",
            &run_dir.path,
            &run_dir.log_path("temp-core"),
            false,
        )
    })?;
    let (core_nodes, is_direct_routing) = {
        let slot = core_guard.get(0)?;
        let core = slot.as_ref().expect("已检查内核");
        if !core.dropped().is_empty() {
            let shown: Vec<&str> = core.dropped().iter().take(12).map(String::as_str).collect();
            log(format!(
                "内核剔除 {} 条：{}",
                core.dropped().len(),
                shown.join(", ")
            ));
        }
        let route_label = if core.direct_routing() {
            "（直连路由）"
        } else {
            ""
        };
        if let Some(pid) = core.pid() {
            log(format!(
                "临时内核 PID {pid}{route_label}，校验及启动用时 {:.2}s",
                launch_started.elapsed().as_secs_f64()
            ));
        }
        (core.nodes().to_vec(), core.direct_routing())
    };

    let launch_ms = launch_started.elapsed().as_millis();
    let attempts = core_nodes.len();
    let prior_accepted = retention.count(&core_nodes);
    let (report, early) = exit::overlap(cfg, core_guard, tun, attempts, |tx| {
        handshake::measure(cfg, run_dir, core_nodes, core_guard, tun, recent, tx)
    })?;
    let handshake::Report {
        res,
        handshake_ms,
        effective_workers,
        peak_workers,
        refine_ms,
        retried,
        rescued,
        refine_peak,
        overlap,
        fallback,
    } = report;
    let handshake_passed = res.len();
    let handshake_latency = crate::metrics::distribution(
        res.iter()
            .map(|sample| sample.best)
            .filter(|ms| *ms > 0)
            .map(|ms| ms as u64)
            .collect(),
    );
    let mut ok: Vec<Node> = Vec::new();
    for sample in res {
        if sample.best <= 0 {
            continue;
        }
        let DelaySample {
            node,
            rounds: all_rounds,
            best,
        } = sample;
        let origin = meta.remove(&node_name(&node)).unwrap_or_default();
        let mut q = node;
        q.insert(
            "_rounds".to_string(),
            Value::Array(all_rounds.iter().map(|ms| Value::from(*ms)).collect()),
        );
        q.insert("_best".to_string(), Value::from(best));
        q.insert(
            "_tcp_ms".to_string(),
            origin.ms.map(Value::from).unwrap_or(Value::Null),
        );
        q.insert(
            "_ip".to_string(),
            origin.ip.map(Value::String).unwrap_or(Value::Null),
        );
        q.insert("_src".to_string(), origin.source);
        q.insert("_why".to_string(), origin.reason);
        q.insert("_srv_cc".to_string(), origin.region);
        log(format!(
            "  D {best:>5}ms {:<16} {:<9} {}:{} [{}]",
            py_int_list(&all_rounds),
            nstr(&q, "type").unwrap_or_default(),
            nstr(&q, "server").unwrap_or_default(),
            util::ni64_or(&q, "port", 0),
            q.get("_why").map(value_string).unwrap_or_default(),
        ));
        ok.push(q);
    }
    log(format!("直连可用 {}", ok.len()));

    // --- 逐节点切 GLOBAL 并探测真实出口 -------------------------------------
    let exit_started = Instant::now();
    // handshake::measure already restores (best, original index) order.
    let overlapped_exits = early.completed;
    let exit_drain_ms = early.drain_ms;
    let exit_retries = probe_exits(cfg, run_dir, core_guard, tun, &mut ok, early)?;
    let exit_concurrency = if is_direct_routing {
        cfg.concurrency()?
            .scan
            .exit_concurrency
            .min(ok.len())
            .max(1)
    } else {
        core_guard.started()
    };
    tun.ensure_active()?;
    for node in &mut ok {
        if unknown_exit(node) {
            node.insert("_exit".into(), Value::Null);
        }
    }
    let mut metrics = json!({
        "retention":retention.record(prior_submitted,prior_accepted,retention.count(&ok)),
        "handshake_fallbacks":usize::from(fallback),"refine_peak":refine_peak,"overlapped_refinements":overlap,"retried_handshakes":retried,"recovered_handshakes":rescued,
        "exit_retries":exit_retries,"unknown_exits":ok.iter().filter(|n|unknown_exit(n)).count(),
        "handshake_latency_ms":handshake_latency,"handshake_attempts":attempts,
        "handshake_passed":handshake_passed,"rejected_by_core":submitted.saturating_sub(attempts),
        "raw_candidates":raw_candidates,"tcp_workers_configured":tcp_workers,"tcp_workers":net::effective_tcp_workers(tcp_workers,todo.len()),"latency_ms":latency,
        "cache_hits":tcp_c.iter().map(cache_key).filter(|k|cache.contains_key(k)).collect::<HashSet<_>>().len(),
        "handshake_workers_configured":cfg.concurrency()?.scan.handshake_workers,"handshake_workers":effective_workers,"handshake_peak":peak_workers,"refine_workers":cfg.concurrency()?.scan.refine_workers.min(handshake_passed).min(effective_workers),
        "exit_workers":core_guard.started(),"exit_concurrency":exit_concurrency,"switch_failures":core_guard.failures(),"init_failures":core_guard.init_failures(),
        "tcp_retries":tcp_retries,"tcp_recovered":tcp_recovered,"tcp_ms":tcp_ms,"tcp_attempts":todo.len(),"tcp_passed":fresh.len(),
        "resolve_thread_ms":resolve_time.as_millis(),"connect_thread_ms":connect_time.as_millis(),
        "core_ms":launch_ms,"handshake_ms":handshake_ms,"refine_ms":refine_ms,
        "overlapped_exits":overlapped_exits,"exit_drain_ms":exit_drain_ms,"exit_ms":exit_started.elapsed().as_millis()+exit_drain_ms,"candidates":tcp_c.len()+udp_c.len(),"passed":ok.len()
    });
    core_guard.stats.record(&mut metrics);
    write_json(&run_dir.file("scan-metrics.json"), &metrics)?;
    write_json(&run_dir.file("scan.json"), &ok)?;
    log(format!(
        "出口探测完成：{} 条，用时 {:.1}s",
        ok.len(),
        exit_started.elapsed().as_secs_f64()
    ));
    log(format!(
        "出口分布：{}",
        counter_repr(ok.iter().map(|node| node.get("_exit")))
    ));
    log(format!(
        "按来源：{}",
        counter_repr(ok.iter().map(|node| node.get("_why")))
    ));
    Ok(ok)
}

// ---------------------------------------------------------------------------
// 私有 helper 的单元测试（集成测试见 tests/scan.rs，只测 build_candidates）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn burst_recovery_is_bounded_to_correlated_failures() {
        assert!(!exit_burst(2, 2));
        assert!(!exit_burst(7, 62));
        assert!(!exit_burst(3, 10));
        assert!(exit_burst(3, 9));
        assert!(exit_burst(10, 13));
    }
    #[test]
    fn only_missing_exits_are_retried() {
        let mut n = Node::new();
        assert!(unknown_exit(&n));
        for value in [
            Value::Null,
            json!(""),
            json!("??"),
            json!("error"),
            json!("uk"),
        ] {
            n.insert("_exit".into(), value);
            assert!(unknown_exit(&n));
        }
        n.insert("_exit".into(), json!("FI"));
        assert!(!unknown_exit(&n));
    }

    #[test]
    fn prior_success_only_allows_one_new_attempt() {
        let n=serde_json::json!({"type":"trojan","name":"temporary","server":"fixture.example","port":443,"password":"a"}).as_object().unwrap().clone();
        let mut changed = n.clone();
        changed.insert("password".into(), "b".into());
        let recent = RecentVerified::from_nodes([&n]);
        for (node, answers, want) in [
            (&n, vec![30], 30),
            (&n, vec![-1, 50], 50),
            (&n, vec![-1, -1], -1),
            (&changed, vec![-1], -1),
        ] {
            let mut iter = answers.into_iter();
            let actual = retry_recent(
                node,
                &recent,
                || {
                    let ms = iter.next().unwrap();
                    Ok((vec![ms], ms))
                },
                &Default::default(),
                &Default::default(),
            );
            assert_eq!(actual.unwrap().1, want);
            assert_eq!(iter.next(), None);
        }
    }
    use std::fs;
    use tempfile::tempdir;

    fn write(path: &Path, text: &str) {
        fs::write(path, text).expect("写入测试文件");
    }

    fn row(server: &str, port: i64, ip: Option<&str>, ms: i64) -> TcpRow {
        TcpRow {
            server: server.to_string(),
            port,
            ip: ip.map(str::to_string),
            ms,
            node: Node::new(),
        }
    }

    #[test]
    fn tcp_cache_reads_legacy_dict_format() {
        let dir = tempdir().expect("临时目录");
        let path = dir.path().join("tcp-cache.json");
        write(
            &path,
            r#"{
                "Example.COM:443": {"ip": "1.2.3.4", "ms": 120},
                "b.com:8443": {"ms": "77"},
                "no-ms.com:1": {"ip": "5.6.7.8"},
                "array.com:2": [0, 1, 2, 55],
                "short.com:3": "abcde",
                "digits.com:4": "1234",
                "broken.com:5": {"ms": null},
                "bool.com:6": {"ms": true}
            }"#,
        );
        let cache = load_tcp_cache(&path).expect("解析旧 dict 格式");
        assert_eq!(cache.get("Example.COM:443"), Some(&120));
        assert_eq!(cache.get("b.com:8443"), Some(&77));
        assert!(!cache.contains_key("no-ms.com:1"));
        assert_eq!(cache.get("array.com:2"), Some(&55));
        assert!(!cache.contains_key("short.com:3"));
        assert_eq!(cache.get("digits.com:4"), Some(&4));
        assert!(!cache.contains_key("broken.com:5"));
        assert_eq!(cache.get("bool.com:6"), Some(&1));
    }

    #[test]
    fn tcp_cache_reads_legacy_list_format() {
        let dir = tempdir().expect("临时目录");
        let path = dir.path().join("tcp-cache.json");
        write(
            &path,
            r#"[
                [{"server": "A.com", "port": 443}, "1.2.3.4", 88],
                [{"server": "b.com", "port": "8443"}, null, 99],
                [{"server": "c.com", "port": 1}, "x", null],
                [{"port": 5}, "x", 10],
                ["bad", "x", 10],
                [{"server": "d.com"}, "x", 10],
                [{"server": "e.com", "port": 2}, "x", "7"],
                [{"server": "f.com", "port": 3}, "x", "nope"],
                [{"server": "g.com", "port": 9}, "x", 1, 2]
            ]"#,
        );
        let cache = load_tcp_cache(&path).expect("解析旧 list 格式");
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get("a.com:443"), Some(&88));
        assert_eq!(cache.get("b.com:8443"), Some(&99));
        assert_eq!(cache.get("e.com:2"), Some(&7));
    }

    #[test]
    fn tcp_cache_missing_file_is_empty() {
        let dir = tempdir().expect("临时目录");
        let cache = load_tcp_cache(&dir.path().join("absent.json")).expect("缺文件不报错");
        assert!(cache.is_empty());
    }

    #[test]
    fn tcp_cache_malformed_json_is_error() {
        let dir = tempdir().expect("临时目录");
        let path = dir.path().join("tcp-cache.json");
        write(&path, "{oops");
        assert!(load_tcp_cache(&path).is_err());
    }

    #[test]
    fn tcp_cache_writes_new_format_and_round_trips() {
        let dir = tempdir().expect("临时目录");
        let path = dir.path().join("tcp-cache.json");
        let rows = vec![
            row("Example.COM", 443, Some("1.2.3.4"), 120),
            row("b.com", 8443, None, 77),
        ];
        save_tcp_cache(&path, &rows).expect("写缓存");

        let written: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("读回缓存")).expect("合法 JSON");
        assert_eq!(
            written["example.com:443"],
            json!({"ip": "1.2.3.4", "ms": 120})
        );
        assert_eq!(written["b.com:8443"], json!({"ip": null, "ms": 77}));

        let cache = load_tcp_cache(&path).expect("读回新格式");
        assert_eq!(cache.get("example.com:443"), Some(&120));
        assert_eq!(cache.get("b.com:8443"), Some(&77));
    }

    #[test]
    fn cache_key_lowercases_server_and_parses_string_port() {
        let node: Node = serde_json::from_value(json!({"server": "ExAmPle.COM", "port": "443"}))
            .expect("节点是对象");
        assert_eq!(cache_key(&node), "example.com:443");
    }

    #[test]
    fn retry_history_filters_endpoints_but_requires_the_same_profile() {
        let root = tempdir().unwrap();
        let cfg = Config::new(crate::config::defaults(), None, root.path().into());
        let run = crate::state::new_run(&cfg, Some("history")).unwrap();
        let mut profile = json!({"type":"trojan", "server":"Node.example", "port":"443",
            "password":"same", "network":"tcp", "_https_ok":true});
        write_json(&run.file("verified.json"), &json!([profile])).unwrap();
        let (recent, _) = recent_verified(&cfg);
        profile["server"] = json!("node.example");
        profile["port"] = json!(443);
        let mut node = profile.as_object().unwrap().clone();
        node.remove("network");
        node.insert("name".into(), json!("m0007"));
        assert!(recent.matches(&cache_key(&node), &node));
        node.insert("password".into(), json!("rotated"));
        assert!(!recent.matches(&cache_key(&node), &node));
        node.insert("password".into(), json!("same"));
        node.insert("port".into(), json!(8443));
        assert!(!recent.matches(&cache_key(&node), &node));
    }

    #[test]
    fn recent_tcp_retry_respects_endpoint_history_and_budget() {
        let mut nodes: Vec<Node> = (1..=70)
            .map(|port| {
                serde_json::from_value(
                    json!({"type":"trojan","server":"a.example","port":port,"password":"old"}),
                )
                .unwrap()
            })
            .collect();
        let mut rotated = nodes[0].clone();
        rotated.insert("password".into(), json!("new"));
        nodes.push(rotated);
        let todo: Vec<_> = nodes[..70].iter().map(|n| (cache_key(n), n)).collect();
        let fresh = HashMap::from([(cache_key(&nodes[1]), ("192.0.2.1".into(), 20))]);
        let recent = RecentVerified::from_nodes([&nodes[70], &nodes[1]]);
        let jobs = recent_failures(&nodes, &todo, &recent, &fresh);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].0, "a.example:1");
        assert!(recent_failures(&nodes, &todo[1..], &recent, &fresh).is_empty());
        let all = RecentVerified::from_nodes(&nodes);
        assert_eq!(recent_failures(&nodes, &todo, &all, &fresh).len(), 64);
    }

    #[test]
    fn one_tcp_probe_keeps_both_credentials_for_handshake() {
        let nodes: Vec<Node> = serde_json::from_value(json!([
            {"server": "example.com", "port": 443, "password": "old"},
            {"server": "EXAMPLE.COM", "port": "443", "password": "new"},
            {"server": "example.com", "port": 8443, "password": "other"}
        ]))
        .unwrap();
        let fresh = HashMap::from([("example.com:443".into(), ("192.0.2.1".into(), 100))]);
        let rows = build_rows(&nodes, &fresh, &HashMap::new());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].node["password"], "old");
        assert_eq!(rows[1].node["password"], "new");
        assert!(rows.iter().all(|row| row.ms == 100));
    }

    #[test]
    fn budget_preserves_subscribed_profiles_and_samples_distinct_endpoints_first() {
        let candidate = |server: &str, password: &str, origin: &str| -> Node {
            serde_json::from_value(json!({
                "type": "trojan", "server": server, "port": 443, "password": password,
                "_why": origin
            }))
            .unwrap()
        };
        let subscribed = candidate("a.example", "current", "new");
        let recent = candidate("a.example", "recent", "pool");
        let fresh = candidate("a.example", "rotated", "new");
        let old = candidate("a.example", "older", "pool");
        let other = candidate("b.example", "other-endpoint", "new");
        let subscribed_keys = HashSet::from([identity_key(&subscribed)]);
        let recent_keys = HashSet::from([identity_key(&recent)]);
        let candidates = vec![old, other, fresh, recent, subscribed];
        let passwords = |nodes: Vec<Node>| -> Vec<String> {
            nodes
                .iter()
                .map(|node| value_string(&node["password"]))
                .collect()
        };
        assert_eq!(
            passwords(apply_budget(
                candidates.clone(),
                &subscribed_keys,
                &recent_keys,
                3,
                2,
                "20261210",
                &HashMap::new()
            )),
            ["current", "recent", "other-endpoint"],
        );
        assert_eq!(
            passwords(apply_budget(
                candidates.clone(),
                &subscribed_keys,
                &recent_keys,
                0,
                2,
                "20261210",
                &HashMap::new()
            )),
            ["current", "recent", "other-endpoint", "rotated"],
        );
        assert_eq!(
            passwords(apply_budget(
                candidates,
                &subscribed_keys,
                &recent_keys,
                1,
                1,
                "20261211",
                &HashMap::new()
            )),
            ["current"],
        );
    }

    #[test]
    fn contribution_budget_is_bounded_and_keeps_priorities() {
        let mut nodes: Vec<Node> = (0..80)
            .map(|i| {
                serde_json::from_value(json!({
                    "server":format!("n{i}.example"),"port":443,"_src":"neutral","_why":"new"
                }))
                .unwrap()
            })
            .collect();
        let subscribed = HashSet::from([identity_key(&nodes[0])]);
        let recent = HashSet::from([identity_key(&nodes[1])]);
        let select = |items, sources: &HashMap<String, u64>| {
            apply_budget(items, &subscribed, &recent, 21, 1, "20261225", sources)
        };
        let base = select(nodes.clone(), &HashMap::new());
        let keys: HashSet<_> = base.iter().map(identity_key).collect();
        for n in &mut nodes {
            if !keys.contains(&identity_key(n)) {
                n.insert("_src".into(), json!("productive"));
            }
        }
        let result = select(
            nodes.clone(),
            &HashMap::from([("productive".to_string(), 4000)]),
        );
        assert_eq!(result.len(), 21);
        assert_eq!(result[..2], nodes[..2]);
        assert_eq!(
            result
                .iter()
                .filter(|n| !keys.contains(&identity_key(n)))
                .count(),
            4
        );
        assert_eq!(select(nodes, &HashMap::new()), base);
    }

    #[test]
    fn source_contribution_filters_weak_sources_and_weights_by_rate_and_output() {
        let make = |passed: usize, tested: usize| history::SourceContribution { passed, tested };
        // 偶发 1 次成功、0 次成功或通过率低于 50% 的弱源均被排除。
        assert_eq!(make(0, 2).weight(), 0);
        assert_eq!(make(1, 1).weight(), 0);
        assert_eq!(make(1, 2).weight(), 0);
        assert_eq!(make(2, 5).weight(), 0);
        // 合格源按 passed * (passed / tested) * 1000 赋权，严格单调递增。
        let w_2_4 = make(2, 4).weight();
        let w_2_2 = make(2, 2).weight();
        let w_6_7 = make(6, 7).weight();
        let w_21_21 = make(21, 21).weight();
        assert_eq!(w_2_4, 1000);
        assert_eq!(w_2_2, 2000);
        assert_eq!(w_6_7, 5142);
        assert_eq!(w_21_21, 21000);
        assert!(w_2_4 < w_2_2 && w_2_2 < w_6_7 && w_6_7 < w_21_21);

        let rows: Vec<Node> = vec![
            serde_json::from_value(json!({"_src": "weak", "_https_ok": true})).unwrap(),
            serde_json::from_value(json!({"_src": "strong", "_https_ok": true})).unwrap(),
            serde_json::from_value(json!({"_src": "strong", "_https_ok": true})).unwrap(),
            serde_json::from_value(json!({"_src": "lowrate", "_https_ok": true})).unwrap(),
            serde_json::from_value(json!({"_src": "lowrate", "_https_ok": true})).unwrap(),
            serde_json::from_value(json!({"_src": "lowrate", "_https_ok": false})).unwrap(),
            serde_json::from_value(json!({"_src": "lowrate", "_https_ok": false})).unwrap(),
            serde_json::from_value(json!({"_src": "lowrate", "_https_ok": false})).unwrap(),
        ];
        let weights = history::source_weights(&rows);
        assert_eq!(weights, HashMap::from([("strong".to_string(), 2000)]));
    }

    #[test]
    fn weighted_quality_budget_allocates_proportionally_and_fills_small_high_yield_sources() {
        let mut nodes: Vec<Node> = Vec::new();
        for i in 0..2 {
            nodes.push(
                serde_json::from_value(json!({
                    "server": format!("small{i}.example"), "port": 443, "_src": "small_star", "_why": "new"
                }))
                .unwrap(),
            );
        }
        for i in 0..10 {
            nodes.push(
                serde_json::from_value(json!({
                    "server": format!("mid{i}.example"), "port": 443, "_src": "mid_src", "_why": "new"
                }))
                .unwrap(),
            );
        }
        for i in 0..10 {
            nodes.push(
                serde_json::from_value(json!({
                    "server": format!("low{i}.example"), "port": 443, "_src": "low_src", "_why": "new"
                }))
                .unwrap(),
            );
        }
        for i in 0..60 {
            nodes.push(
                serde_json::from_value(json!({
                    "server": format!("other{i}.example"), "port": 443, "_src": "neutral", "_why": "new"
                }))
                .unwrap(),
            );
        }
        let subscribed = HashSet::from([identity_key(&nodes[70])]);
        let recent = HashSet::from([identity_key(&nodes[71])]);
        // max_profiles = 32 -> remaining = 31 -> slots = 6；
        // small_star(w=20000) 只有 2 个端点应全部吃满，其余 4 个名额按权重向 mid_src(w=6000) 倾斜，优于 low_src(w=2000)。
        let weights = HashMap::from([
            ("small_star".to_string(), 20_000),
            ("mid_src".to_string(), 6_000),
            ("low_src".to_string(), 2_000),
        ]);
        let first = apply_budget(
            nodes.clone(),
            &subscribed,
            &recent,
            32,
            1,
            "20261225",
            &weights,
        );
        let second = apply_budget(nodes, &subscribed, &recent, 32, 1, "20261225", &weights);
        assert_eq!(first, second);
        assert_eq!(first.len(), 32);
        // 前 8 项 = subscribed(1) + recent(1) + 加权优先槽位(6)。
        let priority_slice = &first[..8];
        let count_in = |items: &[Node], src: &str| {
            items
                .iter()
                .filter(|n| nstr(n, "_src") == Some(src))
                .count()
        };
        assert_eq!(count_in(priority_slice, "small_star"), 2);
        assert_eq!(count_in(priority_slice, "mid_src"), 3);
        assert_eq!(count_in(priority_slice, "low_src"), 1);
        assert!(first.iter().any(|n| subscribed.contains(&identity_key(n))));
        assert!(first.iter().any(|n| recent.contains(&identity_key(n))));
    }

    #[test]
    fn retention_is_a_partition_and_contains_no_credentials() {
        let prior = retention::Retention::for_test(
            Some("r1".into()),
            (0..15).map(|i| format!("SENSITIVE{i}")).collect(),
            13,
            10,
        );
        let trace = prior.record(9, 8, 4);
        assert_eq!(trace["previous_verified"], 15);
        assert_eq!(trace["missing_from_candidates"], 2);
        assert_eq!(trace["excluded_by_budget"], 3);
        assert_eq!(trace["tcp_failed"], 1);
        assert_eq!(trace["core_rejected"], 1);
        assert_eq!(trace["handshake_failed"], 4);
        assert_eq!(trace["scan_passed"], 4);
        assert!(!trace.to_string().contains("SENSITIVE"));
    }
    #[test]
    fn oversubscribed_budget_reserves_slots_for_alternative_credentials() {
        let candidates = (0..10)
            .flat_map(|host| {
                ["first", "rotated"].map(|password| {
                    serde_json::from_value::<Node>(json!({
                        "type": "trojan", "server": format!("node{host}.example"), "port": 443,
                        "password": password, "_why": "new"
                    }))
                    .unwrap()
                })
            })
            .collect();
        let nodes = apply_budget(
            candidates,
            &HashSet::new(),
            &HashSet::new(),
            5,
            4,
            "20261210",
            &HashMap::new(),
        );
        assert_eq!(nodes.len(), 5);
        assert_eq!(
            nodes.iter().map(endpoint_key).collect::<HashSet<_>>().len(),
            4
        );
        assert_eq!(
            nodes.iter().map(identity_key).collect::<HashSet<_>>().len(),
            5
        );
    }
}
