//! 直连扫描：TCP 可达性 → 临时内核握手 → 复测延迟 → 真实出口。
//!
//! 与 Python `cnodes/scan.py` 对等。TUN 生命周期固定为「读原状态 → 关 →
//! 控制探测 → finally 恢复」：RAII guard 覆盖错误/panic，ctrlc 处理器在
//! Ctrl-C 时按原状态恢复一次并关闭临时内核，随后 `exit(130)`；guard 与
//! ctrlc 共享「是否已恢复」标记，避免重复恢复。

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use rayon::prelude::*;
use serde_json::{json, Map, Value};

use crate::core::TempCore;
use crate::interrupt;
use crate::net;
use crate::parsing::is_valid;
use crate::sanitize::clean_node;
use crate::types::{Config, Node, Run, ScanArgs};
use crate::util::{
    self, endpoint_key, identity_key, log, nbool, nstr, read_json, value_string, write_json,
};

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
    let path = cfg.require("clash.subscription")?;
    let path = Path::new(&path);
    let value = util::load_yaml(path)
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

fn daily_rank(day: &str, value: impl Hash) -> u64 {
    let mut hash = DefaultHasher::new();
    day.hash(&mut hash);
    value.hash(&mut hash);
    hash.finish()
}

/// Recent results only influence scheduling. A selected profile is still tested again.
fn recent_verified(cfg: &Config) -> HashSet<String> {
    let Ok(path) = crate::state::latest_file(cfg, "verified.json", None) else {
        return HashSet::new();
    };
    let age = std::fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok());
    if age.is_none_or(|age| age > Duration::from_secs(48 * 3600)) {
        return HashSet::new();
    }
    match read_json(&path, Value::Null) {
        Ok(nodes) => node_objects(nodes)
            .iter()
            .filter(|node| util::https_verified(node))
            .map(identity_key)
            .collect(),
        Err(_) => HashSet::new(),
    }
}

fn apply_budget(
    candidates: Vec<Node>,
    subscribed: &HashSet<String>,
    recent: &HashSet<String>,
    max_profiles: usize,
    max_per_endpoint: usize,
    day: &str,
) -> Vec<Node> {
    let mut selected = Vec::new();
    let mut groups = HashMap::<_, Vec<_>>::new();
    for node in candidates {
        let identity = identity_key(&node);
        if subscribed.contains(&identity) {
            selected.push(node);
            continue;
        }
        let priority = if recent.contains(&identity) {
            0
        } else if nstr(&node, "_why") == Some("new") {
            1
        } else {
            2
        };
        let rank = daily_rank(day, &identity);
        groups
            .entry(endpoint_key(&node))
            .or_default()
            .push((priority, rank, node));
    }
    let mut groups: Vec<_> = groups
        .into_iter()
        .map(|(endpoint, mut profiles)| {
            profiles.sort_by_key(|(priority, rank, _)| (*priority, *rank));
            let has_recent = profiles[0].0 == 0;
            if max_per_endpoint > 0 {
                profiles.truncate(max_per_endpoint);
            }
            (
                (!has_recent, daily_rank(day, &endpoint), endpoint),
                profiles.into_iter(),
            )
        })
        .collect();
    groups.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));

    // Give distinct endpoints a slot before adding another configuration at any one endpoint.
    let mut queue: VecDeque<_> = groups.into_iter().map(|(_, profiles)| profiles).collect();
    let mut remaining = if max_profiles == 0 {
        usize::MAX
    } else {
        max_profiles.saturating_sub(selected.len())
    };
    if remaining < queue.len() && max_per_endpoint != 1 {
        // When there is no room for every endpoint, reserve up to a fifth of the
        // available slots for alternatives at endpoints already selected.
        let first_pass = remaining - remaining / 5;
        let mut alternatives = VecDeque::new();
        for _ in 0..first_pass {
            let mut profiles = queue.pop_front().expect("first pass fits in queue");
            let (_, _, node) = profiles.next().expect("endpoint group is nonempty");
            selected.push(node);
            if profiles.len() != 0 {
                alternatives.push_back(profiles);
            }
        }
        remaining -= first_pass;
        alternatives.append(&mut queue);
        queue = alternatives;
    }
    for _ in 0..remaining {
        let Some(mut profiles) = queue.pop_front() else {
            break;
        };
        if let Some((_, _, node)) = profiles.next() {
            selected.push(node);
        }
        if profiles.len() != 0 {
            queue.push_back(profiles);
        }
    }
    selected
}

// ---------------------------------------------------------------------------
// tcp-cache.json：兼容新旧两种历史格式
// ---------------------------------------------------------------------------

struct TcpRow {
    server: String,
    port: i64,
    ip: Option<String>,
    ms: i64,
    node: Node,
}

fn cache_key(node: &Node) -> String {
    format!(
        "{}:{}",
        server_string(node).to_lowercase(),
        util::ni64_or(node, "port", 0)
    )
}

/// 新格式：`{ "server:port": {"ip": ..., "ms": ...} }`；
/// 旧格式：`[[node, ip, ms], ...]`。无法解析的条目跳过（与 Python 相同）。
fn load_tcp_cache(path: &Path) -> Result<HashMap<String, i64>> {
    let raw = read_json(path, Value::Null)?;
    let mut cache: HashMap<String, i64> = HashMap::new();
    match raw {
        Value::Object(entries) => {
            for (key, value) in entries {
                let ms = match &value {
                    Value::Object(fields) => fields.get("ms").and_then(util::value_i64),
                    // 旧式 list 值：Python 取 v[3]；字符串则取第 4 个字符。
                    Value::Array(items) => items.get(3).and_then(util::value_i64),
                    Value::String(text) => text
                        .chars()
                        .nth(3)
                        .and_then(|c| c.to_digit(10))
                        .map(i64::from),
                    _ => None,
                };
                if let Some(ms) = ms {
                    cache.insert(key, ms);
                }
            }
        }
        Value::Array(rows) => {
            for row in rows {
                let Value::Array(items) = row else { continue };
                if items.len() != 3 {
                    continue;
                }
                let Some(node) = items[0].as_object() else {
                    continue;
                };
                if items[2].is_null() {
                    continue;
                }
                let Some(ms) = util::value_i64(&items[2]) else {
                    continue;
                };
                let Some(server) = node.get("server") else {
                    continue;
                };
                let Some(port) = node.get("port").and_then(util::value_i64) else {
                    continue;
                };
                cache.insert(
                    format!("{}:{port}", value_string(server).to_lowercase()),
                    ms,
                );
            }
        }
        _ => {}
    }
    Ok(cache)
}

fn save_tcp_cache(path: &Path, rows: &[TcpRow]) -> Result<()> {
    let mut out: Map<String, Value> = Map::new();
    for row in rows {
        let mut entry: Map<String, Value> = Map::new();
        entry.insert(
            "ip".to_string(),
            row.ip.clone().map(Value::String).unwrap_or(Value::Null),
        );
        entry.insert("ms".to_string(), Value::from(row.ms));
        out.insert(
            format!("{}:{}", row.server.to_lowercase(), row.port),
            Value::Object(entry),
        );
    }
    write_json(path, &Value::Object(out))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// TUN 双保险：RAII guard + ctrlc
// ---------------------------------------------------------------------------

/// 临时内核与 Ctrl-C 回调共享；中断时先恢复 TUN，再关闭内核。
#[derive(Default)]
struct CoreGuard {
    cores: Arc<[Mutex<Option<TempCore>>; 2]>,
}

impl CoreGuard {
    fn get(&self, lane: usize) -> Result<std::sync::MutexGuard<'_, Option<TempCore>>> {
        let guard = self.cores[lane]
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if guard.is_none() {
            bail!("临时内核未就绪或已被中断关闭");
        }
        Ok(guard)
    }

    fn start(
        &self,
        lane: usize,
        tun: &crate::tun::TunGuard,
        create: impl FnOnce() -> Result<TempCore>,
    ) -> Result<()> {
        let mut slot = self.cores[lane]
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        tun.ensure_active()?;
        let mut core = create()?;
        core.prepare_while(|| tun.ensure_active())?;
        tun.ensure_active()?;
        core.start()?;
        slot.replace(core);
        Ok(())
    }
}

impl Drop for CoreGuard {
    fn drop(&mut self) {
        close_shared_cores(self.cores.as_ref());
        std::thread::sleep(Duration::from_millis(400));
    }
}

fn close_shared_cores(cores: &[Mutex<Option<TempCore>>]) {
    for slot in cores {
        let mut slot = slot.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(mut core) = slot.take() {
            core.close();
        }
    }
}

// ---------------------------------------------------------------------------
// 出口探测（经临时内核混合端口的代理）
// ---------------------------------------------------------------------------

struct ExitInfo {
    exit: Value,
    /// `None` 表示不写 `_exit_city`（Cloudflare 分支）。
    city: Option<Value>,
    ip: Value,
    isp: Value,
}

fn probe_exit(client: &reqwest::blocking::Client) -> Result<ExitInfo> {
    let text = client
        .get("https://www.cloudflare.com/cdn-cgi/trace")
        .timeout(Duration::from_secs(10))
        .send()?
        .text()?;
    let mut loc: Option<String> = None;
    let mut ip: Option<String> = None;
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            match key {
                "loc" => loc = Some(value.to_string()),
                "ip" => ip = Some(value.to_string()),
                _ => {}
            }
        }
    }
    match loc {
        Some(loc) if !loc.is_empty() => Ok(ExitInfo {
            exit: Value::String(loc),
            city: None,
            ip: ip.map(Value::String).unwrap_or(Value::Null),
            isp: Value::String("cloudflare".to_string()),
        }),
        _ => {
            let value = ipapi_exit(client)?;
            let map = value
                .as_object()
                .cloned()
                .ok_or_else(|| anyhow!("ip-api 返回格式错误"))?;
            Ok(ExitInfo {
                exit: map.get("countryCode").cloned().unwrap_or(Value::Null),
                city: Some(map.get("city").cloned().unwrap_or(Value::Null)),
                ip: map.get("query").cloned().unwrap_or(Value::Null),
                isp: map.get("isp").cloned().unwrap_or(Value::Null),
            })
        }
    }
}

fn ipapi_exit(client: &reqwest::blocking::Client) -> Result<Value> {
    let url = "http://ip-api.com/json/?fields=countryCode,city,query,isp";
    for attempt in 0..2u64 {
        // 本 workspace 的 reqwest 未启用 json feature，手动解析响应文本。
        let parsed = client
            .get(url)
            .timeout(Duration::from_secs(8))
            .send()
            .and_then(|resp| resp.text())
            .map_err(anyhow::Error::from)
            .and_then(|text| serde_json::from_str::<Value>(&text).map_err(anyhow::Error::from));
        match parsed {
            Ok(value) => return Ok(value),
            Err(_) if attempt == 0 => std::thread::sleep(Duration::from_secs(3)),
            Err(err) => return Err(err.context("出口查询重试失败")),
        }
    }
    Err(anyhow!("ip-api failed"))
}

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

fn detach_meta(node: &Node) -> Node {
    let mut node = node.clone();
    for key in ["_why", "_src", "_srv_cc"] {
        node.remove(key);
    }
    node
}

/// 从源节点生成 `mNNNN` 命名的握手样本；返回样本名。
fn push_sample(nodes: &mut Vec<Node>, source: &Node) -> String {
    let mut node = detach_meta(source);
    let name = format!("m{:04}", nodes.len());
    node.insert("name".to_string(), Value::String(name.clone()));
    nodes.push(node);
    name
}

/// 握手样本的原始元数据（出口写回 `_src/_why/_srv_cc/_ip/_tcp_ms` 用）。
#[derive(Clone, Default)]
struct NodeMeta {
    node: Node,
    ip: Option<String>,
    ms: Option<i64>,
}

/// 一轮或多轮 delay 的结果。
struct DelaySample {
    node: Node,
    rounds: Vec<i64>,
    best: i64,
}

fn build_rows(
    tcp_c: &[Node],
    fresh: &HashMap<String, (String, i64)>,
    cache: &HashMap<String, i64>,
) -> Vec<TcpRow> {
    tcp_c
        .iter()
        .filter_map(|node| {
            let key = cache_key(node);
            let (ip, ms) = if let Some((ip, ms)) = fresh.get(&key) {
                (Some(ip.clone()), *ms)
            } else {
                (None, *cache.get(&key)?)
            };
            Some(TcpRow {
                server: server_string(node),
                port: util::ni64_or(node, "port", 0),
                ip,
                ms,
                node: node.clone(),
            })
        })
        .collect()
}

/// 执行扫描，返回可用节点并写 `scan.json`。
pub fn run(cfg: &Config, run_dir: &Run, args: &ScanArgs) -> Result<Vec<Node>> {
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
            &recent_verified(cfg),
            max_profiles,
            max_per_endpoint,
            &util::today(),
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
    let (udp_c, tcp_c): (Vec<_>, Vec<_>) = cleaned.into_iter().partition(is_udp);
    log(format!("清洗后 TCP {} + UDP {}", tcp_c.len(), udp_c.len()));

    let tun = Arc::new(crate::tun::TunGuard::new(cfg)?);
    let core_guard = CoreGuard::default();
    let interrupt_tun = Arc::clone(&tun);
    let interrupt_cores = Arc::clone(&core_guard.cores);
    let _interrupt_clear = interrupt::ClearGuard;
    if !interrupt::set_handler(move || {
        interrupt_tun.restore_or_log();
        close_shared_cores(interrupt_cores.as_ref());
    }) {
        bail!("无法注册 Ctrl-C 清理处理器");
    }
    let tun_started = Instant::now();
    let result = scan_with_tun(cfg, run_dir, &tcp_c, &udp_c, &core_guard, &tun);
    drop(core_guard);
    let result = tun.finish(result);
    if result.is_ok() {
        log(format!(
            "扫描 TUN 操作窗口 {:.1}s",
            tun_started.elapsed().as_secs_f64()
        ));
    }
    result
}

fn scan_with_tun(
    cfg: &Config,
    run_dir: &Run,
    tcp_c: &[Node],
    udp_c: &[Node],
    core_guard: &CoreGuard,
    tun: &crate::tun::TunGuard,
) -> Result<Vec<Node>> {
    tun.disable()?;
    std::thread::sleep(Duration::from_millis(1500));
    let target = cfg.get_str("network.control_target", "1.2.3.4:443");
    let control_ms = net::control_probe(&target, Duration::from_millis(2500));
    log(format!("控制探测 {control_ms:.0}ms"));
    if control_ms < cfg.get_f64("network.control_min_ms", 1500.0) {
        bail!("TUN 仍在拦截流量（控制探测过快），已中止");
    }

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
    let tcp_workers = cfg.get_i64("scan.tcp_workers", 200).max(1) as usize;
    let tcp_timeout = Duration::from_secs_f64(cfg.get_f64("scan.tcp_timeout", 2.2).max(0.001));
    let probes: Vec<(&str, net::TcpProbe)> = if todo.is_empty() {
        Vec::new()
    } else {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(tcp_workers.min(todo.len()))
            .build()?;
        pool.install(|| {
            todo.par_iter()
                .map(|(key, node)| (key.as_str(), net::tcp_probe_timed(node, tcp_timeout)))
                .collect()
        })
    };
    let resolve_time: Duration = probes.iter().map(|(_, probe)| probe.resolve_time).sum();
    let connect_time: Duration = probes.iter().map(|(_, probe)| probe.connect_time).sum();
    let fresh: HashMap<_, _> = probes
        .into_iter()
        .filter_map(|(key, probe)| probe.connected.map(|result| (key.to_owned(), result)))
        .collect();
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
        let name = push_sample(&mut nodes, &row.node);
        meta.insert(
            name,
            NodeMeta {
                node: row.node.clone(),
                ip: row.ip.clone(),
                ms: Some(row.ms),
            },
        );
    }
    for node in udp_c {
        let name = push_sample(&mut nodes, node);
        meta.insert(
            name,
            NodeMeta {
                node: node.clone(),
                ip: None,
                ms: None,
            },
        );
    }
    log(format!("握手样本 {}", nodes.len()));
    if nodes.is_empty() {
        log("没有可达候选，本次扫描为空");
        write_json(&run_dir.file("scan.json"), &Value::Array(Vec::new()))?;
        return Ok(Vec::new());
    }

    // --- 临时内核握手 -------------------------------------------------------
    let launch_started = Instant::now();
    core_guard.start(0, tun, || {
        TempCore::new(
            cfg,
            nodes,
            "scan",
            &run_dir.path,
            &run_dir.log_path("temp-core"),
            false,
        )
    })?;
    let core_nodes = {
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
        if let Some(pid) = core.pid() {
            log(format!(
                "临时内核 PID {pid}，校验及启动用时 {:.2}s",
                launch_started.elapsed().as_secs_f64()
            ));
        }
        core.nodes().to_vec()
    };

    let delay_timeout = cfg.get_i64("scan.delay_timeout", 6000).max(0) as u64;
    let started = Instant::now();
    let handshake_workers = cfg.get_i64("scan.handshake_workers", 80).max(1) as usize;
    let first: Vec<DelaySample> = {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(handshake_workers.min(core_nodes.len()).max(1))
            .build()?;
        let core = core_guard.get(0)?;
        let core = core.as_ref().expect("已检查内核");
        pool.install(|| {
            core_nodes
                .par_iter()
                .map(|node| {
                    let (rounds, best) = core.delay(&node_name(node), 1, delay_timeout);
                    DelaySample {
                        node: node.clone(),
                        rounds,
                        best,
                    }
                })
                .collect()
        })
    };
    let surv: Vec<(Node, i64)> = first
        .iter()
        .filter(|sample| sample.best > 0)
        .map(|sample| {
            (
                sample.node.clone(),
                sample.rounds.first().copied().unwrap_or(-1),
            )
        })
        .collect();
    log(format!(
        "第一轮握手通过 {}/{}，用时 {:.0}s",
        surv.len(),
        core_nodes.len(),
        started.elapsed().as_secs_f64()
    ));

    // --- 复测 ---------------------------------------------------------------
    let rounds = cfg.get_i64("scan.refine_rounds", 2).max(0) as usize;
    let refine_workers = cfg.get_i64("scan.refine_workers", 24).max(1) as usize;
    let refine_started = Instant::now();
    let mut res: Vec<DelaySample> = if rounds == 0 || surv.is_empty() {
        surv.into_iter()
            .map(|(node, ms)| DelaySample {
                node,
                rounds: vec![ms],
                best: ms,
            })
            .collect()
    } else {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(refine_workers.min(surv.len()))
            .build()?;
        let core = core_guard.get(0)?;
        let core = core.as_ref().expect("已检查内核");
        pool.install(|| {
            surv.par_iter()
                .map(|(node, first_round)| {
                    let (mut later, _) = core.delay(&node_name(node), rounds, delay_timeout);
                    let mut all = Vec::with_capacity(later.len() + 1);
                    all.push(*first_round);
                    all.append(&mut later);
                    let best = all.iter().copied().filter(|ms| *ms > 0).min().unwrap_or(-1);
                    DelaySample {
                        node: node.clone(),
                        rounds: all,
                        best,
                    }
                })
                .collect()
        })
    };
    log(format!(
        "握手复测用时 {:.1}s",
        refine_started.elapsed().as_secs_f64()
    ));
    // 稳定排序：可用节点按最优延迟升序，失败（<=0）排最后。
    res.sort_by_key(|sample| (sample.best <= 0, sample.best));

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
        let origin = meta.get(&node_name(&node)).cloned().unwrap_or_default();
        let mut q = node.clone();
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
            origin.ip.clone().map(Value::String).unwrap_or(Value::Null),
        );
        q.insert(
            "_src".to_string(),
            origin.node.get("_src").cloned().unwrap_or(Value::Null),
        );
        q.insert(
            "_why".to_string(),
            origin.node.get("_why").cloned().unwrap_or(Value::Null),
        );
        q.insert(
            "_srv_cc".to_string(),
            origin.node.get("_srv_cc").cloned().unwrap_or(Value::Null),
        );
        log(format!(
            "  D {best:>5}ms {:<16} {:<9} {}:{} [{}]",
            py_int_list(&all_rounds),
            nstr(&node, "type").unwrap_or_default(),
            nstr(&node, "server").unwrap_or_default(),
            util::ni64_or(&node, "port", 0),
            q.get("_why").map(value_string).unwrap_or_default(),
        ));
        ok.push(q);
    }
    log(format!("直连可用 {}", ok.len()));

    // --- 逐节点切 GLOBAL 并探测真实出口 -------------------------------------
    let exit_started = Instant::now();
    ok.sort_by_key(|node| util::ni64_or(node, "_best", i64::MAX));
    probe_exits(cfg, run_dir, core_guard, tun, &mut ok)?;
    tun.ensure_active()?;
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

fn exit_client(mixed_port: i64) -> Result<reqwest::blocking::Client> {
    // GLOBAL 在建立代理连接时生效，每个节点的探测都使用新连接。
    Ok(reqwest::blocking::Client::builder()
        .no_proxy()
        .proxy(reqwest::Proxy::all(format!(
            "http://127.0.0.1:{mixed_port}"
        ))?)
        .timeout(Duration::from_secs(12))
        .pool_max_idle_per_host(0)
        .build()?)
}

fn probe_exits(
    cfg: &Config,
    run: &Run,
    cores: &CoreGuard,
    tun: &crate::tun::TunGuard,
    nodes: &mut [Node],
) -> Result<()> {
    if nodes.is_empty() {
        return Ok(());
    }
    let primary = exit_client(cfg.get_i64("temp_core.mixed_port", 7893))?;
    let secondary = if nodes.len() > 1 && cfg.get_i64("scan.exit_workers", 2) >= 2 {
        let profiles = nodes.iter().map(util::strip_meta).collect();
        let started = cores.start(1, tun, || TempCore::isolated(cfg, profiles, run));
        match started.and_then(|()| {
            let slot = cores.get(1)?;
            let core = slot.as_ref().expect("已检查内核");
            if !core.dropped().is_empty() {
                bail!("第二个临时内核拒绝了 {} 条配置", core.dropped().len());
            }
            exit_client(core.mixed_port())
        }) {
            Ok(client) => Some(client),
            Err(err) => {
                tun.ensure_active()?;
                close_shared_cores(&cores.cores[1..]);
                log(format!("出口并发内核不可用，使用单内核：{err:#}"));
                None
            }
        }
    } else {
        None
    };
    log(format!(
        "出口探测开始：{} 条，{} 个临时内核",
        nodes.len(),
        1 + usize::from(secondary.is_some())
    ));

    // 每个内核串行切换自己的 GLOBAL。两个工作线程按完成速度领取下一个节点，
    // 原地更新节点，产物顺序仍由调用端的延迟排序决定。
    let pending = Mutex::new(nodes.iter_mut().rev().collect::<Vec<_>>());
    let work = |lane, client: &reqwest::blocking::Client| -> Result<()> {
        loop {
            tun.ensure_active()?;
            let next = pending.lock().unwrap_or_else(|err| err.into_inner()).pop();
            let Some(node) = next else { return Ok(()) };
            let switched = cores.get(lane)?.as_ref().expect("已检查内核").api(
                "/proxies/GLOBAL",
                "PUT",
                Some(&json!({ "name": node_name(node) })),
                None,
            );
            match (lane, switched) {
                (1, Err(err)) => {
                    log(format!("出口并发内核切换失败，剩余节点交由主内核：{err:#}"));
                    pending
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .push(node);
                    close_shared_cores(&cores.cores[1..]);
                    return Ok(());
                }
                (_, switched) => probe_node_exit(client, node, switched),
            }
        }
    };
    if let Some(secondary) = secondary {
        std::thread::scope(|scope| {
            let second = scope.spawn(|| work(1, &secondary));
            let first = work(0, &primary);
            first.and(second.join().expect("出口探测线程异常终止"))
        })?;
        // 第二个内核在首个工作线程结束后仍可能退回一个尚未探测的节点。
        work(0, &primary)
    } else {
        work(0, &primary)
    }
}

fn probe_node_exit(client: &reqwest::blocking::Client, node: &mut Node, switched: Result<String>) {
    let kind = nstr(node, "type").unwrap_or_default().to_string();
    let server = server_string(node);
    let port = util::ni64_or(node, "port", 0);
    let best = util::ni64_or(node, "_best", 0);
    let result = switched.and_then(|_| {
        std::thread::sleep(Duration::from_millis(300));
        probe_exit(client)
    });
    match result {
        Ok(exit) => {
            node.insert("_exit".to_string(), exit.exit);
            if let Some(city) = exit.city {
                node.insert("_exit_city".to_string(), city);
            }
            node.insert("_exit_ip".to_string(), exit.ip);
            node.insert("_isp".to_string(), exit.isp);
            log(format!(
                "  E {best:>5}ms {kind:<9} {server}:{port} -> {} {}",
                node.get("_exit").map(value_string).unwrap_or_default(),
                node.get("_exit_ip").map(value_string).unwrap_or_default(),
            ));
        }
        Err(err) => {
            node.insert("_exit".to_string(), Value::Null);
            log(format!(
                "  E {best:>5}ms {kind:<9} {server}:{port} -> 失败 {err}"
            ));
        }
    }
    std::thread::sleep(Duration::from_millis(150));
}

// ---------------------------------------------------------------------------
// 私有 helper 的单元测试（集成测试见 tests/scan.rs，只测 build_candidates）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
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
                "20261210"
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
                "20261210"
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
                "20261211"
            )),
            ["current"],
        );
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
