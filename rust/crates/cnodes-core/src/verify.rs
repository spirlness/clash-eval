//! 真实流量验证：只有 gstatic/google/cloudflare 都通过才算可用。
//!
//! 免费节点里大量「延迟正常但一用就断」的假节点，握手测速无法识别，
//! 所以下发前必须过一次真实 HTTPS 请求。
//!
//! 与 `cnodes/verify.py` 对等：
//!
//! - [`select`] 按「地区 → UDP → 最快样本」的顺序抽样，按端点去重；
//! - [`run`] 读 `scan.json`，关 TUN、起临时内核、逐节点切换 GLOBAL 并请求
//!   四个检查站点，`verify.require` 全部匹配才写 `_https_ok=true`；
//! - TUN 用 RAII guard + Ctrl-C 兜底恢复，二者共享一次性状态；
//! - `_https` 结构为 `{key: [status, ms]}`，异常为 `[0, "ErrorName"]`。

use std::collections::HashSet;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

use crate::core::TempCore;
use crate::net;
use crate::types::{Config, Node, Run, VerifyArgs};
use crate::util;

/// UDP 传输协议：没有 TCP 握手，固定进入验证样本。
const UDP_TYPES: [&str; 2] = ["hysteria2", "tuic"];

/// 真实流量检查站点；`github` 只记录，不参与 `_https_ok` 判定。
const CHECKS: [(&str, &str); 4] = [
    ("gstatic", "https://www.gstatic.com/generate_204"),
    ("google", "https://www.google.com/generate_204"),
    ("cf", "https://www.cloudflare.com/cdn-cgi/trace"),
    ("github", "https://api.github.com/zen"),
];

/// 缺 `_best` 时的排序/阈值默认值（与 Python `p.get("_best", 99999)` 一致）。
const UNMEASURED_MS: f64 = 99999.0;

// ---------------------------------------------------------------------------
// 抽样
// ---------------------------------------------------------------------------

/// 按地区/UDP/最快样本抽样。
///
/// 顺序与 Python 一致：先取 `_exit ∈ want` 且 `_best ≤ verify.max_ms` 的节点
/// （扫描顺序），再取 UDP 协议节点（扫描顺序），最后按 `_best` 取
/// `verify.top_extra` 条最快样本；全程按端点去重，`limit` 非零时截断。
pub fn select(cfg: &Config, scan: &[Node], limit: usize) -> Vec<Node> {
    let mut want: HashSet<String> = HashSet::new();
    for key in ["pc.regions", "phone.regions", "phone.extra_regions"] {
        want.extend(cfg.get_string_list(key));
    }
    let max_ms = cfg.get_i64("verify.max_ms", 4000) as f64;
    let top_extra = cfg.get_i64("verify.top_extra", 14);

    let mut sel: Vec<Node> = Vec::new();
    let mut seen: HashSet<(String, i64)> = HashSet::new();

    for node in scan {
        let wanted = util::nstr(node, "_exit")
            .map(|cc| want.contains(cc))
            .unwrap_or(false);
        if wanted && util::nf64_or(node, "_best", UNMEASURED_MS) <= max_ms {
            add_unique(&mut sel, &mut seen, node);
        }
    }
    for node in scan {
        if util::nstr(node, "type").is_some_and(|kind| UDP_TYPES.contains(&kind)) {
            add_unique(&mut sel, &mut seen, node);
        }
    }

    let mut ranked: Vec<&Node> = scan.iter().collect();
    ranked.sort_by(|a, b| {
        util::nf64_or(a, "_best", UNMEASURED_MS).total_cmp(&util::nf64_or(
            b,
            "_best",
            UNMEASURED_MS,
        ))
    });
    // Python `sorted(scan, key=...)[: int(top_extra)]`：负值表示「除最慢 N 条
    // 外全部」（切片 `[:-N]`），与 Python 保持一致。
    let take = if top_extra >= 0 {
        top_extra as usize
    } else {
        ranked
            .len()
            .saturating_sub(top_extra.unsigned_abs() as usize)
    };
    for node in ranked.into_iter().take(take) {
        add_unique(&mut sel, &mut seen, node);
    }

    if limit > 0 {
        sel.truncate(limit);
    }
    sel
}

/// 按端点（`server.lower()` + `port`）去重后追加。
fn add_unique(sel: &mut Vec<Node>, seen: &mut HashSet<(String, i64)>, node: &Node) {
    let key = util::endpoint_key(node);
    if seen.insert(key) {
        sel.push(node.clone());
    }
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
    let scan_raw = util::read_json(&run.file("scan.json"), Value::Null)?;
    if scan_raw.is_null() {
        bail!(
            "{} 缺少 scan.json，请先运行 `python -m cnodes scan`",
            run.name()
        );
    }
    let scan = scan_nodes(scan_raw)?;
    let mut sel = select(cfg, &scan, args.limit);
    util::log(format!("验证样本 {}", sel.len()));

    let Some(prev_tun) = net::tun_state(cfg) else {
        bail!("Clash 控制器不可达，无法关闭 TUN");
    };

    // Ctrl-C 兜底：中断时恢复 TUN 并停掉临时内核（与 Python `finally` 同序）。
    let state = Arc::new(InterruptState::new(cfg.clone(), prev_tun));
    install_ctrl_c_state(Arc::clone(&state));
    let _guard = TunGuard(Arc::clone(&state));

    let outcome = verify_selected(cfg, run, &mut sel, &state);

    // 与 Python `finally` 同序：先停内核，再恢复 TUN（guard 在函数结束时执行）。
    let core = {
        let mut slot = state.core.lock().unwrap_or_else(|err| err.into_inner());
        slot.take()
    };
    if let Some(mut core) = core {
        core.close();
        std::thread::sleep(Duration::from_millis(400));
    }
    outcome.map(|()| sel)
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
    state: &InterruptState,
) -> Result<()> {
    net::set_tun(cfg, false)?;
    std::thread::sleep(Duration::from_millis(1500));

    let target = cfg.get_str("network.control_target", "1.2.3.4:443");
    let probe_ms = net::control_probe(&target, Duration::from_millis(2500));
    util::log(format!("控制探测 {probe_ms:.0}ms"));
    let min_ms = cfg.get_f64("network.control_min_ms", 1500.0);
    if probe_ms < min_ms {
        bail!("TUN 仍在拦截流量（控制探测过快），已中止");
    }

    // 剥离 `_` 元数据后送入临时内核；name 保留（缺失时生成 v000 风格的名字）。
    let mut work: Vec<Node> = Vec::with_capacity(sel.len());
    // 顺序表模拟 Python dict：同名时保留首次插入位置、值指向最后一个节点。
    let mut origin: Vec<(String, usize)> = Vec::with_capacity(sel.len());
    for (idx, node) in sel.iter().enumerate() {
        let mut clean = util::strip_meta(node);
        let name = match node.get("name") {
            Some(value) if util::truthy(value) => util::value_string(value),
            _ => format!("v{:03}", work.len()),
        };
        clean.insert("name".to_string(), Value::String(name.clone()));
        match origin.iter_mut().find(|(existing, _)| *existing == name) {
            Some((_, slot)) => *slot = idx,
            None => origin.push((name, idx)),
        }
        work.push(clean);
    }

    let core = TempCore::ready(cfg, work, "verify", &run.path, &run.log_path("temp-core"))?;
    if !core.dropped().is_empty() {
        util::log(format!("内核剔除 {} 条", core.dropped().len()));
    }
    let alive: HashSet<String> = core
        .nodes()
        .iter()
        .map(|node| util::nstr_or(node, "name", ""))
        .collect();

    // 先交给共享状态，确保后续任何失败（含 Ctrl-C）都能停掉内核。
    *state.core.lock().unwrap_or_else(|err| err.into_inner()) = Some(core);

    let mixed_port = cfg.get_i64("temp_core.mixed_port", 7893);
    let client = build_proxy_client(mixed_port)?;
    let require = match cfg.get("verify.require") {
        Some(value) if !value.is_object() => {
            bail!("verify.require 必须是对象，例如 {{gstatic: 204}}");
        }
        Some(value) => value.clone(),
        None => Value::Object(Map::new()),
    };

    for (name, idx) in &origin {
        let idx = *idx;
        if !alive.contains(name) {
            sel[idx].insert("_https_ok".to_string(), Value::Bool(false));
            let mut rejected = Map::new();
            rejected.insert(
                "error".to_string(),
                Value::String("core-rejected".to_string()),
            );
            sel[idx].insert("_https".to_string(), Value::Object(rejected));
            continue;
        }

        put_global(state, name)?;
        std::thread::sleep(Duration::from_millis(300));

        let res = run_checks(&client);
        let good = https_ok(&res, &require);

        util::log(format!(
            "  {} {:>5}ms {:<9} {}:{} exit={} g={} go={} cf={} gh={}",
            if good { "OK " } else { "BAD" },
            util::ni64_or(&sel[idx], "_best", 0),
            util::nstr_or(&sel[idx], "type", "?"),
            util::nstr_or(&sel[idx], "server", "?"),
            util::ni64_or(&sel[idx], "port", 0),
            sel[idx]
                .get("_exit")
                .map(util::value_string)
                .unwrap_or_else(|| "None".to_string()),
            status_of(&res, "gstatic"),
            status_of(&res, "google"),
            status_of(&res, "cf"),
            status_of(&res, "github"),
        ));

        sel[idx].insert("_https_ok".to_string(), Value::Bool(good));
        sel[idx].insert("_https".to_string(), Value::Object(res));
    }

    util::write_json(&run.file("verified.json"), &serde_json::to_value(&*sel)?)?;
    let ok = sel
        .iter()
        .filter(|node| util::nbool(node, "_https_ok"))
        .count();
    util::log(format!("真实流量通过 {ok}/{}", sel.len()));
    Ok(())
}

/// 把临时内核的 GLOBAL 选择器切到 `name`。
///
/// 与 Ctrl-C 处理器共享同一把锁：要么切换成功，要么内核已被中断流程关闭。
fn put_global(state: &InterruptState, name: &str) -> Result<()> {
    let body = json!({ "name": name });
    let slot = state.core.lock().unwrap_or_else(|err| err.into_inner());
    let Some(core) = slot.as_ref() else {
        bail!("临时内核已被关闭（可能收到了中断信号）");
    };
    core.api("/proxies/GLOBAL", "PUT", Some(&body), None)?;
    Ok(())
}

/// 依次请求四个检查站点，返回 `_https` 结构。
fn run_checks(client: &reqwest::blocking::Client) -> Map<String, Value> {
    let mut res: Map<String, Value> = Map::new();
    for (key, url) in CHECKS {
        let start = Instant::now();
        let entry = match check_once(client, url) {
            Ok(status) => Value::Array(vec![
                Value::from(status),
                Value::from(start.elapsed().as_millis() as u64),
            ]),
            Err(name) => Value::Array(vec![Value::from(0), Value::String(name)]),
        };
        res.insert(key.to_string(), entry);
        // 与 Python 一致：每个站点之间留 0.12s，避免瞬时并发。
        std::thread::sleep(Duration::from_millis(120));
    }
    res
}

/// 单次 HTTPS 请求；成功返回状态码，失败返回 Python 风格的异常名。
fn check_once(client: &reqwest::blocking::Client, url: &str) -> std::result::Result<u16, String> {
    let mut response = match client.get(url).send() {
        Ok(response) => response,
        Err(err) => return Err(error_name(&err)),
    };
    let status = response.status().as_u16();
    // urllib 对非 2xx（跟随重定向后）抛 HTTPError，这里同样按异常记录。
    if !(200..300).contains(&status) {
        return Err("HTTPError".to_string());
    }
    // Python `r.read(64)`：读失败（如读取超时）也算检查失败。
    let mut buf = [0u8; 64];
    if let Err(err) = response.read(&mut buf) {
        return Err(io_error_name(&err));
    }
    Ok(status)
}

/// 把 reqwest 的 IO 错误映射为 Python 风格异常名。
fn io_error_name(err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::TimedOut => "TimeoutError",
        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted => {
            "ConnectionResetError"
        }
        _ => "URLError",
    }
    .to_string()
}

fn error_name(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "TimeoutError".to_string()
    } else {
        "URLError".to_string()
    }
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
// TUN 与临时内核的 Ctrl-C 兜底
// ---------------------------------------------------------------------------

/// 一次性恢复器：guard 与 Ctrl-C 处理器都可能调用 `restore`，只有第一次生效。
struct RestoreOnce {
    cfg: Config,
    prev: bool,
    done: AtomicBool,
}

impl RestoreOnce {
    fn new(cfg: Config, prev: bool) -> Self {
        Self {
            cfg,
            prev,
            done: AtomicBool::new(false),
        }
    }

    fn restore(&self) {
        if !self.done.swap(true, Ordering::SeqCst) {
            net::restore_tun(&self.cfg, Some(self.prev));
        }
    }
}

/// 进程级中断状态：Ctrl-C 时恢复 TUN 并停掉临时内核（对应 Python `finally`）。
struct InterruptState {
    restorer: RestoreOnce,
    /// 当前验证使用的临时内核；与 Ctrl-C 处理器共享，避免中断时泄漏子进程
    /// 占用 9099/7893。
    core: Mutex<Option<TempCore>>,
}

impl InterruptState {
    fn new(cfg: Config, prev: bool) -> Self {
        Self {
            restorer: RestoreOnce::new(cfg, prev),
            core: Mutex::new(None),
        }
    }
}

/// 作用域结束时恢复 TUN 原状态。
struct TunGuard(Arc<InterruptState>);

impl Drop for TunGuard {
    fn drop(&mut self) {
        self.0.restorer.restore();
    }
}

static CTRL_C_STATE: OnceLock<Mutex<Option<Arc<InterruptState>>>> = OnceLock::new();
static CTRL_C_HANDLER: Once = Once::new();

/// 注册进程级 Ctrl-C 处理器；重复调用只更新「当前中断状态」。
///
/// 处理器只注册一次（`ctrlc` 不支持反注册），每次 `run` 把它指向最新的状态，
/// 因此同一进程多次验证时仍能恢复正确的 TUN 状态并停掉当前临时内核。
fn install_ctrl_c_state(state: Arc<InterruptState>) {
    let slot = CTRL_C_STATE.get_or_init(|| Mutex::new(None));
    *slot.lock().unwrap_or_else(|err| err.into_inner()) = Some(state);
    CTRL_C_HANDLER.call_once(|| {
        let registered = ctrlc::set_handler(|| {
            let slot = CTRL_C_STATE.get_or_init(|| Mutex::new(None));
            let current = slot.lock().unwrap_or_else(|err| err.into_inner()).clone();
            if let Some(state) = current {
                // 先恢复 TUN（最关键），再停掉临时内核。
                state.restorer.restore();
                let core = {
                    let mut slot = state.core.lock().unwrap_or_else(|err| err.into_inner());
                    slot.take()
                };
                if let Some(mut core) = core {
                    core.close();
                }
            }
            std::process::exit(130);
        });
        if registered.is_err() {
            util::log("!! 未能注册 Ctrl-C 兜底处理器，仅依赖 RAII 恢复 TUN");
        }
    });
}
