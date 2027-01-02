//! 临时 mihomo 内核：把候选节点装进独立实例做握手/延迟测试。
//!
//! 独立实例使用 `temp_core.port` 控制、`temp_core.mixed_port` 混合端口，
//! 与正在使用的 Clash Verge（9097/7897）互不影响。
//!
//! 核心职责：
//! - [`run_config_test`] 调用 `mihomo -t` 做纯配置校验；
//! - [`fix_subscription`] 用 `-t` 逐轮剔除内核拒绝的节点（正则 `proxy (\d+):`）；
//! - [`TempCore`] 启动独立内核（Windows 下放入独占私有作业对象），`prepare` 阶段用 `-t` 剔除非法节点，
//!   请求控制器 API 时**直连**（绕过系统代理和 TUN）。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
#[cfg(windows)]
mod job;
#[cfg(windows)]
use job::{spawn_core, Child};
#[cfg(not(windows))]
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
use regex::Regex;
use serde_json::{json, Map, Value};

use cnodes_domain::types::{Config, Node};
use cnodes_domain::util::{dump_yaml, log, truthy, value_string};

/// 内核报错里的节点索引，例如 `proxy 1: unsupport proxy type: nope`。
static PROXY_ERR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"proxy (\d+):").expect("内置正则必须合法"));

/// `-t` 校验超时，与 Python `run_config_test` 的默认值一致。
const CONFIG_TEST_TIMEOUT: Duration = Duration::from_secs(180);
/// `TempCore.prepare` 的最大剔除轮数（与 Python 一致）。
const PREPARE_LIMIT: usize = 300;
/// `/version` 轮询次数与间隔（120 × 0.5s ≈ 60s）。
const START_POLLS: usize = 120;
const START_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// 控制器 API 默认超时（秒）。
const API_DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// `close` 等待子进程退出的上限。
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// Python `urllib.parse.quote(text, safe="")` 的等价字符集：
/// 只保留字母、数字与 `_.-~`，其余 ASCII 全部百分号编码。
const QUOTE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'!')
    .add(b'"')
    .add(b'#')
    .add(b'$')
    .add(b'%')
    .add(b'&')
    .add(b'\'')
    .add(b'(')
    .add(b')')
    .add(b'*')
    .add(b'+')
    .add(b',')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

#[cfg(not(windows))]
fn spawn_core(
    exe: &str,
    dir: &Path,
    config: &Path,
    test: bool,
    output: &File,
) -> std::io::Result<Child> {
    let mut cmd = Command::new(exe);
    if test {
        cmd.arg("-t");
    }
    cmd.arg("-d")
        .arg(dir)
        .arg("-f")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output.try_clone()?)
        .spawn()
}

fn loopback(port: i64) -> Result<SocketAddr> {
    let port = u16::try_from(port).with_context(|| format!("临时内核端口非法：{port}"))?;
    Ok(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)))
}

struct PortReservations {
    controller: TcpListener,
    mixed: TcpListener,
    mixed_udp: UdpSocket,
    controller_port: u16,
    mixed_port: u16,
}

impl PortReservations {
    /// 混合端口同时监听 TCP 与 UDP；Windows 的系统保留端口可能只拒绝其中一种协议。
    fn reserve() -> Result<Self> {
        let controller =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("无法预留临时内核控制器端口")?;
        let controller_port = controller.local_addr()?.port();
        let os_port = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
            .ok()
            .and_then(|udp| udp.local_addr().ok().map(|addr| (udp, addr.port())));
        let (mixed, mixed_udp, mixed_port) = Self::reserve_mixed(controller_port, os_port)?;
        Ok(Self {
            controller,
            mixed,
            mixed_udp,
            controller_port,
            mixed_port,
        })
    }

    fn reserve_mixed(
        controller_port: u16,
        os_port: Option<(UdpSocket, u16)>,
    ) -> Result<(TcpListener, UdpSocket, u16)> {
        if let Some((mixed_udp, mixed_port)) = os_port {
            if mixed_port != controller_port {
                if let Ok(mixed) = TcpListener::bind((Ipv4Addr::LOCALHOST, mixed_port)) {
                    return Ok((mixed, mixed_udp, mixed_port));
                }
            }
        }
        // 系统临时端口可能整段落在另一协议的排除范围；退回低端口区间逐一尝试双协议绑定。
        const BASE: usize = 20000;
        const SPAN: usize = 49152 - BASE;
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.subsec_nanos() as usize)
            .unwrap_or(0);
        for step in 0..SPAN {
            let port = (BASE + (seed + step) % SPAN) as u16;
            if port == controller_port {
                continue;
            }
            let Ok(mixed_udp) = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)) else {
                continue;
            };
            let Ok(mixed) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)) else {
                continue;
            };
            return Ok((mixed, mixed_udp, port));
        }
        bail!("无法为辅助内核分配同时支持 TCP/UDP 的回环端口")
    }

    fn matches(&self, controller_port: i64, mixed_port: i64) -> bool {
        self.controller
            .local_addr()
            .is_ok_and(|addr| addr.port() == self.controller_port)
            && self
                .mixed
                .local_addr()
                .is_ok_and(|addr| addr.port() == self.mixed_port)
            && self
                .mixed_udp
                .local_addr()
                .is_ok_and(|addr| addr.port() == self.mixed_port)
            && i64::from(self.controller_port) == controller_port
            && i64::from(self.mixed_port) == mixed_port
    }
}

/// 临时内核的代理流量路由模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingMode {
    Auto,
    Direct,
    Global,
}

impl RoutingMode {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "direct" => Ok(Self::Direct),
            "global" => Ok(Self::Global),
            _ => bail!("temp_core.routing_mode 仅支持 auto、direct、global"),
        }
    }
}

/// 判断节点名称是否满足 `IN-USER,<user>,<name>` 规则格式要求：非空、唯一、
/// 无逗号/换行/空字符，且不与 mihomo 内置保留策略名冲突。
fn can_direct_route(nodes: &[Node]) -> bool {
    let mut seen = HashSet::with_capacity(nodes.len());
    for node in nodes {
        let Some(name) = node.get("name").and_then(Value::as_str) else {
            return false;
        };
        if name.is_empty()
            || name.contains([',', '\r', '\n', '\0'])
            || is_reserved_policy_name(name)
            || !seen.insert(name)
        {
            return false;
        }
    }
    true
}

fn is_reserved_policy_name(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "DIRECT" | "REJECT" | "REJECT-DROP" | "PASS" | "COMPATIBLE" | "GLOBAL"
    )
}

/// 连接失败只能说明端口现在不可连接；成功绑定仍可能与其他监听器竞争。
/// 启动前后都必须结合子进程状态确认，绝不清理不属于本实例的进程。
fn ensure_ports_available(port: i64, mixed_port: i64, need_udp: bool) -> Result<()> {
    let mut tcp_reservations = Vec::with_capacity(2);
    let mut udp_reservation = None;
    for (label, port) in [("控制器", port), ("mixed", mixed_port)] {
        if port == 0 {
            bail!("临时内核{label}端口不能为 0");
        }
        let address = loopback(port)?;
        if TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok() {
            bail!("临时内核{label}端口 {port} 已被占用，请关闭对应程序后重试");
        }
        if label == "mixed" && need_udp {
            udp_reservation = Some(UdpSocket::bind(address).with_context(|| {
                format!("临时内核{label}端口 {port} 的 UDP 不可用，请检查占用或修改 temp_core 配置")
            })?);
        }
        tcp_reservations.push(TcpListener::bind(address).with_context(|| {
            format!("临时内核{label}端口 {port} 不可用，请检查占用或修改 temp_core 配置")
        })?);
    }
    drop(tcp_reservations);
    drop(udp_reservation);
    Ok(())
}

/// 运行 `mihomo -t`，返回（是否通过，stdout+stderr 合并后的输出）。
///
/// 行为与 Python `core.run_config_test` 一致：合并输出、忽略大小写匹配
/// `test is successful`；`data_dir` 缺省时使用 `paths.coretest`。
/// 子进程无法启动或等待超时时返回 `false` 与错误描述；内部调用方应改用
/// 私有 `config_test`，让这类错误像 Python 的异常一样中止流程。
pub fn run_config_test(
    cfg: &Config,
    path: &Path,
    data_dir: Option<&Path>,
    timeout: Duration,
) -> (bool, String) {
    match config_test(cfg, path, data_dir, timeout) {
        Ok(result) => result,
        Err(err) => (false, format!("{err:#}")),
    }
}

/// 判断路径是否为普通可执行文件（Unix 检查执行位，非 Unix 仅检查 `is_file()`）。
pub fn is_executable_file(path: &Path) -> bool {
    is_executable_in_path(path)
}

fn is_executable_in_path(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// 内核可执行文件的只读探测状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExeStatus {
    /// `clash.exe` 未配置或为空
    MissingConfig,
    /// 可执行文件就绪
    Found(PathBuf),
    /// 指向目录而非文件
    IsDirectory(PathBuf),
    /// 文件存在但缺少可执行权限（Unix）
    NotExecutable(PathBuf),
    /// 指定路径或 PATH 中未找到
    NotFound(PathBuf),
}

fn find_non_exec_in_path_env(name: &Path, path_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path_env = path_env?;
    for dir in std::env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let p = dir.join(name);
        if p.is_file() && !is_executable_in_path(&p) {
            return Some(p);
        }
    }
    None
}

/// 只读检查配置中 `clash.exe` 的可用状态与具体问题分类。
pub fn inspect_exe(cfg: &Config) -> ExeStatus {
    inspect_exe_with_env(
        cfg,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
        cfg!(windows),
    )
}

fn inspect_exe_with_env(
    cfg: &Config,
    path_env: Option<&std::ffi::OsStr>,
    pathext_env: Option<&std::ffi::OsStr>,
    use_pathext: bool,
) -> ExeStatus {
    let raw = cfg.get_str("clash.exe", "");
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ExeStatus::MissingConfig;
    }
    let expanded = crate::runtime_cfg::expand_vars(trimmed);
    let candidate = PathBuf::from(&expanded);
    if candidate.is_absolute() || expanded.contains(['/', '\\']) {
        let p = if candidate.is_absolute() {
            candidate
        } else {
            cfg.root.join(candidate)
        };
        if p.is_dir() {
            return ExeStatus::IsDirectory(p);
        }
        if p.is_file() {
            return if !use_pathext && !is_executable_in_path(&p) {
                ExeStatus::NotExecutable(p)
            } else {
                ExeStatus::Found(p)
            };
        }
        return ExeStatus::NotFound(p);
    }

    let mut non_exec_fallback = None;
    let in_root = cfg.root.join(&candidate);
    if in_root.is_file() {
        if !use_pathext && !is_executable_in_path(&in_root) {
            non_exec_fallback = Some(in_root);
        } else {
            return ExeStatus::Found(in_root);
        }
    }
    if let Some(found) = find_in_path_env(&candidate, path_env, pathext_env, use_pathext) {
        return ExeStatus::Found(found);
    }
    if !use_pathext {
        if let Some(non_exec) =
            non_exec_fallback.or_else(|| find_non_exec_in_path_env(&candidate, path_env))
        {
            return ExeStatus::NotExecutable(non_exec);
        }
    }
    ExeStatus::NotFound(candidate)
}

fn find_in_path_env(
    name: &Path,
    path_env: Option<&std::ffi::OsStr>,
    pathext_env: Option<&std::ffi::OsStr>,
    use_pathext: bool,
) -> Option<PathBuf> {
    let path_env = path_env?;
    let exts: Vec<String> = if use_pathext {
        let raw = pathext_env
            .and_then(|v| v.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(".COM;.EXE;.BAT;.CMD");
        raw.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.starts_with('.') {
                    s.to_string()
                } else {
                    format!(".{s}")
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    for dir in std::env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if !use_pathext {
            let p = dir.join(name);
            if is_executable_in_path(&p) {
                return Some(p);
            }
            continue;
        }
        if name.extension().is_some() {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
        for ext in &exts {
            let mut with_ext = name.as_os_str().to_os_string();
            with_ext.push(ext);
            let p = dir.join(with_ext);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn resolve_exe(cfg: &Config, require_existing: bool) -> Option<PathBuf> {
    let raw = cfg.get_str("clash.exe", "");
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let expanded = crate::runtime_cfg::expand_vars(trimmed);
    let candidate = PathBuf::from(&expanded);
    if candidate.is_absolute() {
        return (!require_existing || candidate.is_file()).then_some(candidate);
    }
    if expanded.contains(['/', '\\']) {
        let p = cfg.root.join(candidate);
        return (!require_existing || p.is_file()).then_some(p);
    }
    let in_root = cfg.root.join(&candidate);
    if in_root.is_file() {
        return Some(in_root);
    }
    let found = find_in_path_env(
        &candidate,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
        cfg!(windows),
    );
    if require_existing {
        found
    } else {
        found.or(Some(candidate))
    }
}

/// 展开环境变量并解析 `clash.exe` 对应的实际文件路径（支持绝对路径、相对仓库根路径与 `PATH` 裸命令）。
pub fn resolve_exe_file(cfg: &Config) -> Option<PathBuf> {
    resolve_exe(cfg, true)
}

/// 展开环境变量并解析 `clash.exe` 路径；含路径分隔符、相对仓库根存在或命中 `PATH` 时返回实际路径，
/// 否则保留裸命令名以兼容 `PATH` 查找。
pub fn resolve_exe_path(cfg: &Config) -> Option<PathBuf> {
    resolve_exe(cfg, false)
}

fn resolve_core_exe(cfg: &Config) -> String {
    crate::bypass::active_core_exe()
        .or_else(|| resolve_exe_path(cfg))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `run_config_test` 的可失败版本：启动失败、等待失败与超时都返回 `Err`，
/// 与 Python 版抛出 `FileNotFoundError` / `TimeoutExpired` 的行为一致，
/// 避免把超时输出误当成 `proxy N:` 校验错误而误删节点。
fn config_test(
    cfg: &Config,
    path: &Path,
    data_dir: Option<&Path>,
    timeout: Duration,
) -> Result<(bool, String)> {
    config_test_while(cfg, path, data_dir, timeout, &|| Ok(()))
}

fn config_test_while(
    cfg: &Config,
    path: &Path,
    data_dir: Option<&Path>,
    timeout: Duration,
    ensure_active: &dyn Fn() -> Result<()>,
) -> Result<(bool, String)> {
    ensure_active()?;
    let exe = resolve_core_exe(cfg);
    let workdir = match data_dir {
        Some(dir) => dir.to_path_buf(),
        None => cfg
            .path("paths.coretest", Some("coretest"))
            .unwrap_or_else(|_| cfg.root.join("coretest")),
    };
    let _ = std::fs::create_dir_all(&workdir);

    let mut output = tempfile::tempfile()?;
    let child = spawn_core(&exe, &workdir, path, true, &output)
        .with_context(|| format!("无法启动内核 {exe}"))?;
    let timed_out =
        wait_for_test_while(child, timeout, ensure_active).context("等待内核 -t 失败")?;
    output.rewind()?;
    let mut bytes = Vec::new();
    output.read_to_end(&mut bytes)?;
    let out = String::from_utf8_lossy(&bytes).trim().to_owned();
    if timed_out {
        bail!("内核 -t 超时（{}s）：\n{out}", timeout.as_secs_f64());
    }
    let ok = out.to_lowercase().contains("test is successful");
    Ok((ok, out))
}

fn wait_for_test_while(
    mut child: Child,
    timeout: Duration,
    ensure_active: &dyn Fn() -> Result<()>,
) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Err(err) = ensure_active() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        let state = child.try_wait();
        match state {
            Ok(Some(_)) => return Ok(false),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                child.wait()?;
                return state.map(|_| true).map_err(Into::into);
            }
        }
    }
}

fn resolve_temp_secret(cfg: &Config) -> Result<String> {
    let raw = match cfg.get_value("temp_core.secret") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Null) | None => String::new(),
        Some(_) => cfg.get_str("temp_core.secret", ""),
    };
    if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
        cnodes_domain::util::random_hex_token(16)
    } else {
        Ok(raw)
    }
}

/// 组装临时内核配置（键顺序固定，密钥未配置时使用随机一次性密钥）。
pub fn build_config(cfg: &Config, nodes: &[Node]) -> Result<Value> {
    let secret = resolve_temp_secret(cfg)?;
    Ok(build_config_with_secret(cfg, nodes, &secret))
}

fn build_config_with_secret(cfg: &Config, nodes: &[Node], secret: &str) -> Value {
    let names: Vec<Value> = nodes
        .iter()
        .map(|node| node.get("name").cloned().unwrap_or(Value::Null))
        .collect();
    let proxies: Vec<Value> = nodes.iter().cloned().map(Value::Object).collect();
    let mut root = Map::new();
    root.insert(
        "mixed-port".to_string(),
        json!(cfg.get_i64("temp_core.mixed_port", 7893)),
    );
    root.insert("allow-lan".to_string(), Value::Bool(false));
    root.insert("mode".to_string(), Value::String("global".to_string()));
    root.insert(
        "log-level".to_string(),
        Value::String("warning".to_string()),
    );
    root.insert(
        "external-controller".to_string(),
        Value::String(format!("127.0.0.1:{}", cfg.get_i64("temp_core.port", 9099))),
    );
    root.insert("secret".to_string(), Value::String(secret.to_string()));
    if let Some(iface) = crate::bypass::active_interface_name() {
        root.insert("interface-name".to_string(), Value::String(iface));
    }
    root.insert("proxies".to_string(), Value::Array(proxies));
    root.insert(
        "proxy-groups".to_string(),
        json!([{"name": "GLOBAL", "type": "select", "proxies": names}]),
    );
    root.insert("rules".to_string(), json!(["MATCH,DIRECT"]));
    Value::Object(root)
}

/// 组装基于 `listeners` + `IN-USER` 的单核直连路由配置，末尾以 `MATCH,REJECT` 兜底防止泄露本机 IP。
fn build_direct_config_with_secret(cfg: &Config, nodes: &[Node], secret: &str) -> Value {
    let names: Vec<Value> = nodes
        .iter()
        .map(|node| node.get("name").cloned().unwrap_or(Value::Null))
        .collect();
    let proxies: Vec<Value> = nodes.iter().cloned().map(Value::Object).collect();
    let mut users: Vec<Value> = Vec::with_capacity(nodes.len());
    let mut rules: Vec<Value> = Vec::with_capacity(nodes.len() + 1);
    for (idx, node) in nodes.iter().enumerate() {
        let user = format!("u{idx:04}");
        let name = node.get("name").and_then(Value::as_str).unwrap_or_default();
        users.push(json!({"username": user, "password": secret}));
        rules.push(Value::String(format!("IN-USER,{user},{name}")));
    }
    rules.push(Value::String("MATCH,REJECT".to_string()));
    let mixed_port = cfg.get_i64("temp_core.mixed_port", 7893);
    let mut root = Map::new();
    root.insert("allow-lan".to_string(), Value::Bool(false));
    root.insert("mode".to_string(), Value::String("rule".to_string()));
    root.insert(
        "log-level".to_string(),
        Value::String("warning".to_string()),
    );
    root.insert(
        "external-controller".to_string(),
        Value::String(format!("127.0.0.1:{}", cfg.get_i64("temp_core.port", 9099))),
    );
    root.insert("secret".to_string(), Value::String(secret.to_string()));
    if let Some(iface) = crate::bypass::active_interface_name() {
        root.insert("interface-name".to_string(), Value::String(iface));
    }
    root.insert(
        "listeners".to_string(),
        json!([{
            "name": "probe-http",
            "type": "http",
            "port": mixed_port,
            "listen": "127.0.0.1",
            "users": users,
        }]),
    );
    root.insert("proxies".to_string(), Value::Array(proxies));
    root.insert(
        "proxy-groups".to_string(),
        json!([{"name": "GLOBAL", "type": "select", "proxies": names}]),
    );
    root.insert("rules".to_string(), Value::Array(rules));
    Value::Object(root)
}

/// 用内核 `-t` 逐条剔除订阅里内核拒绝的节点；返回被剔除的名称。
///
/// 每轮把配置写到 `<workdir>/check-<tag>.yaml` 再跑 `-t`，按 `proxy N:`
/// 的索引删除节点、同步从所有分组的 `proxies` 中剔除，并删除因此变空的分组。
pub fn fix_subscription(
    cfg: &Config,
    data: &mut Value,
    workdir: &Path,
    tag: &str,
    max_rounds: usize,
) -> Result<Vec<String>> {
    std::fs::create_dir_all(workdir)
        .with_context(|| format!("无法创建目录 {}", workdir.display()))?;
    let path = workdir.join(format!("check-{tag}.yaml"));
    let data_dir = cfg.path("paths.coretest", Some("coretest")).ok();
    let mut dropped: Vec<String> = Vec::new();
    for _ in 0..max_rounds {
        dump_yaml(&path, data)?;
        let (ok, msg) = config_test(cfg, &path, data_dir.as_deref(), CONFIG_TEST_TIMEOUT)?;
        if ok {
            return Ok(dropped);
        }
        let name = apply_drop_from_error(data, &msg)?;
        dropped.push(name);
    }
    bail!("剔除节点超过上限，配置仍有错误")
}

/// 根据 `-t` 报错输出里的 `proxy N:` 索引剔除节点并同步清理分组。
fn apply_drop_from_error(data: &mut Value, msg: &str) -> Result<String> {
    let Some(idx) = proxy_index(msg) else {
        bail!("配置校验失败且无法定位节点：\n{}", tail_chars(msg, 1500));
    };
    let available = proxy_array(data).len();
    if idx >= available {
        bail!(
            "内核报错索引越界 {idx}/{available}：\n{}",
            tail_chars(msg, 800)
        );
    }
    let victim = remove_proxy(data, idx);
    let name = victim
        .get("name")
        .map(value_string)
        .unwrap_or_else(|| format!("#{idx}"));
    log(format!(
        "  剔除内核拒绝节点 {name} ({} {}:{})",
        field_string(&victim, "type"),
        field_string(&victim, "server"),
        field_string(&victim, "port")
    ));
    prune_groups(data, &name);
    Ok(name)
}

/// 从内核输出里解析报错的节点索引。
fn proxy_index(msg: &str) -> Option<usize> {
    PROXY_ERR_RE
        .captures(msg)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<usize>().ok())
}

fn proxy_array(data: &Value) -> &[Value] {
    data.get("proxies")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn remove_proxy(data: &mut Value, idx: usize) -> Value {
    data.get_mut("proxies")
        .and_then(Value::as_array_mut)
        .map(|arr| arr.remove(idx))
        .unwrap_or(Value::Null)
}

/// 与 Python `_prune_groups` 一致：先剔除成员，再级联删除所有空分组及对它们的引用。
fn prune_groups(data: &mut Value, removed: &str) {
    let Some(groups) = data.get_mut("proxy-groups").and_then(Value::as_array_mut) else {
        return;
    };
    for group in groups.iter_mut() {
        if let Some(members) = group.get_mut("proxies").and_then(Value::as_array_mut) {
            members.retain(|member| member.as_str() != Some(removed));
        }
    }
    loop {
        let empty: HashSet<String> = groups
            .iter()
            .filter(|group| !group.get("proxies").map(truthy).unwrap_or(false))
            .map(|group| group.get("name").map(value_string).unwrap_or_default())
            .collect();
        if empty.is_empty() {
            break;
        }
        groups.retain(|group| {
            let name = group.get("name").map(value_string).unwrap_or_default();
            !empty.contains(&name)
        });
        for group in groups.iter_mut() {
            if let Some(members) = group.get_mut("proxies").and_then(Value::as_array_mut) {
                members.retain(|member| match member.as_str() {
                    Some(name) => !empty.contains(name),
                    None => true,
                });
            }
        }
    }
}

fn field_string(node: &Value, key: &str) -> String {
    node.get(key)
        .map(value_string)
        .unwrap_or_else(|| "None".to_string())
}

/// 保留字符串末尾 `limit` 个字符（Python `msg[-limit:]`）。
fn tail_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        text.to_string()
    } else {
        text.chars().skip(count - limit).collect()
    }
}

/// 临时内核实例，带 `-t` 自动剔除非法节点。
pub struct TempCore {
    cfg: Config,
    nodes: Vec<Node>,
    dropped: Vec<String>,
    path: PathBuf,
    log_path: PathBuf,
    control: CoreClient,
    routing_mode: RoutingMode,
    direct_routing: bool,
    route_users: Arc<HashMap<String, String>>,
    pins: HashMap<String, String>,
    config_synced: bool,
    log_handle: Option<File>,
    _private_home: Option<tempfile::TempDir>,
    port_reservations: Option<PortReservations>,
}

// 请求句柄不持有槽位锁。只有 TempCore 负责结束进程。
#[derive(Clone)]
pub struct CoreClient {
    port: i64,
    secret: String,
    auth_header: String,
    client: reqwest::blocking::Client,
    proc: Option<Arc<Mutex<Child>>>,
    quoted_test_url: String,
}

impl TempCore {
    pub fn new(
        cfg: &Config,
        nodes: Vec<Node>,
        tag: &str,
        workdir: &Path,
        log_path: &Path,
        prepare: bool,
    ) -> Result<Self> {
        Self::new_with_routing(
            cfg,
            nodes,
            tag,
            workdir,
            log_path,
            prepare,
            RoutingMode::Global,
        )
    }

    /// 供 `scan` / `verify` 主临时内核使用：读取 `temp_core.routing_mode`（默认 `auto`）启用单核直连路由并在不支持时自动回退。
    pub fn for_probe(
        cfg: &Config,
        nodes: Vec<Node>,
        tag: &str,
        workdir: &Path,
        log_path: &Path,
        prepare: bool,
    ) -> Result<Self> {
        let routing_mode = RoutingMode::parse(&cfg.get_str("temp_core.routing_mode", "auto"))?;
        Self::new_with_routing(cfg, nodes, tag, workdir, log_path, prepare, routing_mode)
    }

    fn new_with_routing(
        cfg: &Config,
        nodes: Vec<Node>,
        tag: &str,
        workdir: &Path,
        log_path: &Path,
        prepare: bool,
        routing_mode: RoutingMode,
    ) -> Result<Self> {
        std::fs::create_dir_all(workdir)
            .with_context(|| format!("无法创建目录 {}", workdir.display()))?;
        if let Some(parent) = log_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("无法创建目录 {}", parent.display()))?;
        }
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .context("无法创建临时内核 HTTP 客户端")?;
        let secret = resolve_temp_secret(cfg)?;
        let mut core = Self {
            cfg: cfg.clone(),
            nodes,
            dropped: Vec::new(),
            path: workdir.join(format!("core-{tag}.yaml")),
            log_path: log_path.to_path_buf(),
            routing_mode,
            direct_routing: routing_mode != RoutingMode::Global,
            route_users: Arc::new(HashMap::new()),
            pins: Default::default(),
            config_synced: false,
            control: CoreClient::new(
                cfg.get_i64("temp_core.port", 9099),
                secret,
                client,
                None,
                &cfg.get_str("clash.test_url", "https://www.gstatic.com/generate_204"),
            ),
            log_handle: None,
            _private_home: None,
            port_reservations: None,
        };
        if prepare {
            core.prepare()?;
        }
        Ok(core)
    }

    /// 每个辅助实例使用独立的数据目录和两个回环端口。
    pub fn isolated(
        cfg: &Config,
        nodes: Vec<Node>,
        run: &cnodes_domain::types::Run,
        lane: usize,
    ) -> Result<Self> {
        Self::isolated_with(
            cfg,
            nodes,
            run,
            "scan-exit-",
            &format!("scan-exit-{lane}"),
            &format!("temp-core-exit-{lane}"),
        )
    }

    /// 首轮握手分片用的临时辅助实例，使用独立前缀与日志名，测完即关。
    pub fn isolated_handshake(
        cfg: &Config,
        nodes: Vec<Node>,
        run: &cnodes_domain::types::Run,
    ) -> Result<Self> {
        Self::isolated_with(cfg, nodes, run, "scan-hs-", "scan-hs", "temp-core-hs")
    }

    fn isolated_with(
        cfg: &Config,
        nodes: Vec<Node>,
        run: &cnodes_domain::types::Run,
        prefix: &str,
        tag: &str,
        log_name: &str,
    ) -> Result<Self> {
        let home = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(&run.path)?;
        if let Ok(source) = cfg.path("paths.coretest", Some("coretest")) {
            let mmdb = source.join("Country.mmdb");
            if mmdb.try_exists()? {
                std::fs::copy(mmdb, home.path().join("Country.mmdb"))?;
            }
        }
        // 持有 TCP+UDP 端口直到实际启动前，避免选到系统排除端口或被并发线程重选。
        let reserved = PortReservations::reserve()?;
        let controller_port = reserved.controller_port;
        let mixed_port = reserved.mixed_port;
        let mut cfg = cfg.clone();
        cfg.data = crate::runtime_cfg::deep_merge(
            &cfg.data,
            &json!({
                "paths": {"coretest": home.path()},
                "temp_core": {"port": controller_port, "mixed_port": mixed_port},
            }),
        );
        let mut core = Self::new(
            &cfg,
            nodes,
            tag,
            home.path(),
            &run.log_path(log_name),
            false,
        )?;
        core._private_home = Some(home);
        core.port_reservations = Some(reserved);
        Ok(core)
    }

    pub fn mixed_port(&self) -> i64 {
        self.cfg.get_i64("temp_core.mixed_port", 7893)
    }

    /// 准备（`-t` 剔除）并启动。
    pub fn ready(
        cfg: &Config,
        nodes: Vec<Node>,
        tag: &str,
        workdir: &Path,
        log_path: &Path,
    ) -> Result<Self> {
        let mut core = Self::new(cfg, nodes, tag, workdir, log_path, true)?;
        core.start()?;
        Ok(core)
    }

    // 只修改临时配置，保留节点原始连接身份用于去重、复测和下发。
    pub fn restrict_endpoints(
        &mut self,
        dns: &crate::net::DnsCache,
        tun: &crate::tun::TunGuard,
    ) -> Result<()> {
        use rayon::prelude::*;
        let approved: Vec<_> =
            self.nodes
                .par_iter()
                .map(|node| {
                    tun.ensure_active()?;
                    let Some(host) = cnodes_domain::util::nstr(node, "server") else {
                        return Ok(None);
                    };
                    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
                        return Ok(cnodes_domain::parsing::public_endpoint(ip).then_some(ip));
                    }
                    Ok(crate::net::resolve_tcp_target(node, dns)
                        .map(|a| std::net::IpAddr::V4(*a.ip())))
                })
                .collect::<Result<_>>()?;
        let mut changed = false;
        let mut resolved = approved.into_iter();
        self.nodes.retain(|node| {
            let Some(ip) = resolved.next().expect("一条节点对应一次检查") else {
                changed = true;
                self.dropped
                    .push(cnodes_domain::util::nstr_or(node, "name", "").to_owned());
                return false;
            };
            let host = cnodes_domain::util::nstr(node, "server").unwrap_or("");
            if host.parse::<std::net::IpAddr>().is_err() {
                let ip_str = ip.to_string();
                if self.pins.get(host).map(String::as_str) != Some(ip_str.as_str()) {
                    self.pins.insert(host.to_owned(), ip_str);
                    changed = true;
                }
            }
            true
        });
        if changed {
            self.config_synced = false;
        }
        tun.ensure_active()
    }

    fn rebuild_route_users(&mut self) {
        if !self.direct_routing {
            self.route_users = Arc::new(HashMap::new());
            return;
        }
        let mut map = HashMap::with_capacity(self.nodes.len());
        for (idx, node) in self.nodes.iter().enumerate() {
            if let Some(name) = node.get("name").and_then(Value::as_str) {
                map.insert(name.to_string(), format!("u{idx:04}"));
            }
        }
        self.route_users = Arc::new(map);
    }

    pub fn direct_routing(&self) -> bool {
        self.direct_routing
    }

    pub fn route_auth(&self, name: &str) -> Option<(String, String)> {
        if !self.direct_routing {
            return None;
        }
        self.route_users
            .get(name)
            .map(|user| (user.clone(), self.control.secret.clone()))
    }

    pub fn route_users(&self) -> Arc<HashMap<String, String>> {
        Arc::clone(&self.route_users)
    }

    fn runtime_config(&self) -> Value {
        let mut config = if self.direct_routing {
            build_direct_config_with_secret(&self.cfg, &self.nodes, &self.control.secret)
        } else {
            build_config_with_secret(&self.cfg, &self.nodes, &self.control.secret)
        };
        if !self.pins.is_empty() {
            for node in config["proxies"].as_array_mut().expect("proxies 数组") {
                let Some((host, ip)) = node["server"]
                    .as_str()
                    .and_then(|s| self.pins.get_key_value(s))
                else {
                    continue;
                };
                let key = match node["type"].as_str() {
                    Some("vmess" | "vless") => "servername",
                    Some("trojan" | "hysteria2" | "tuic") => "sni",
                    _ => "",
                };
                if !key.is_empty() && node[key].as_str().is_none_or(str::is_empty) {
                    node[key] = json!(host);
                }
                match node["network"].as_str() {
                    Some("ws" | "httpupgrade") => {
                        if node["ws-opts"]["headers"]["Host"].is_null()
                            && node["ws-opts"]["headers"]["host"].is_null()
                            && (node["ws-opts"].is_null() || node["ws-opts"].is_object())
                            && (node["ws-opts"]["headers"].is_null()
                                || node["ws-opts"]["headers"].is_object())
                        {
                            node["ws-opts"]["headers"]["Host"] = json!(host);
                        }
                    }
                    Some("http") => {
                        if node["http-opts"]["headers"]["Host"].is_null()
                            && node["http-opts"]["headers"]["host"].is_null()
                            && (node["http-opts"].is_null() || node["http-opts"].is_object())
                            && (node["http-opts"]["headers"].is_null()
                                || node["http-opts"]["headers"].is_object())
                        {
                            node["http-opts"]["headers"]["Host"] = json!([host]);
                        }
                    }
                    Some("h2") => {
                        let missing_h2_host = match node["h2-opts"]["host"].as_array() {
                            Some(arr) => arr.is_empty(),
                            None => node["h2-opts"]["host"].is_null(),
                        };
                        if missing_h2_host
                            && (node["h2-opts"].is_null() || node["h2-opts"].is_object())
                        {
                            node["h2-opts"]["host"] = json!([host]);
                        }
                    }
                    _ => {}
                }
                node["server"] = json!(ip);
            }
        }
        config
    }

    /// `-t` 循环剔除内核拒绝的节点。
    pub fn prepare(&mut self) -> Result<()> {
        self.prepare_while(|| Ok(()))
    }

    pub fn prepare_while(&mut self, ensure_active: impl Fn() -> Result<()>) -> Result<()> {
        let data_dir = self.cfg.path("paths.coretest", Some("coretest")).ok();
        if self.direct_routing && !can_direct_route(&self.nodes) {
            match self.routing_mode {
                RoutingMode::Direct => {
                    bail!("直连路由要求节点名称非空、唯一且不含逗号或换行");
                }
                RoutingMode::Auto => {
                    log("节点名称不满足直连路由要求，自动回退 GLOBAL 模式");
                    self.direct_routing = false;
                    self.config_synced = false;
                    self.route_users = Arc::new(HashMap::new());
                }
                RoutingMode::Global => {}
            }
        }
        for _ in 0..PREPARE_LIMIT {
            ensure_active()?;
            if self.nodes.is_empty() {
                bail!("没有可用的候选节点");
            }
            self.config_synced = false;
            dump_yaml(&self.path, &self.runtime_config())?;
            let (ok, msg) = config_test_while(
                &self.cfg,
                &self.path,
                data_dir.as_deref(),
                CONFIG_TEST_TIMEOUT,
                &ensure_active,
            )?;
            if ok {
                self.rebuild_route_users();
                self.config_synced = true;
                return Ok(());
            }
            let Some(idx) = proxy_index(&msg) else {
                if self.direct_routing && self.routing_mode == RoutingMode::Auto {
                    log(format!(
                        "临时内核不支持直连规则路由，自动回退 GLOBAL 模式：{}",
                        tail_chars(&msg, 200)
                    ));
                    self.direct_routing = false;
                    self.config_synced = false;
                    self.route_users = Arc::new(HashMap::new());
                    continue;
                }
                bail!("临时内核配置无效：\n{}", tail_chars(&msg, 1500));
            };
            if idx >= self.nodes.len() {
                bail!("内核报错索引越界 {idx}/{}", self.nodes.len());
            }
            let victim = self.nodes.remove(idx);
            self.config_synced = false;
            let name = victim
                .get("name")
                .map(value_string)
                .unwrap_or_else(|| idx.to_string());
            self.dropped.push(name);
        }
        bail!("剔除节点超过上限")
    }

    /// 启动内核并轮询 `/version`。
    pub fn start(&mut self) -> Result<()> {
        self.start_while(|| Ok(()))
    }

    pub fn start_while(&mut self, ensure_active: impl Fn() -> Result<()>) -> Result<()> {
        ensure_active()?;
        let mixed_port = self.cfg.get_i64("temp_core.mixed_port", 7893);
        let reserved = self.port_reservations.take();
        if let Some(ports) = reserved.as_ref() {
            if !ports.matches(self.control.port, mixed_port) {
                bail!("临时内核端口预留与配置不一致");
            }
        } else {
            ensure_ports_available(self.control.port, mixed_port, !self.direct_routing)?;
        }
        if self.direct_routing && self.route_users.is_empty() && !self.nodes.is_empty() {
            self.rebuild_route_users();
        }
        let mixed_addr = loopback(mixed_port)?;
        if !self.config_synced || !self.path.is_file() {
            dump_yaml(&self.path, &self.runtime_config())?;
            self.config_synced = true;
        }
        let handle = File::create(&self.log_path)
            .with_context(|| format!("无法写入内核日志 {}", self.log_path.display()))?;
        let coretest = self
            .cfg
            .path("paths.coretest", Some("coretest"))
            .unwrap_or_else(|_| self.cfg.root.join("coretest"));
        let exe = resolve_core_exe(&self.cfg);
        drop(reserved);
        let child = spawn_core(&exe, &coretest, &self.path, false, &handle)
            .with_context(|| format!("无法启动隔离临时内核 {exe}"))?;
        self.log_handle = Some(handle);
        self.control.proc = Some(Arc::new(Mutex::new(child)));

        for _ in 0..START_POLLS {
            if let Err(err) = ensure_active() {
                self.close();
                return Err(err);
            }
            std::thread::sleep(START_POLL_INTERVAL);
            if let Err(err) = ensure_active() {
                self.close();
                return Err(err);
            }
            let exited = match self.control.proc.as_ref() {
                Some(proc) => matches!(
                    proc.lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .try_wait(),
                    Ok(Some(_))
                ),
                None => true,
            };
            if exited {
                break;
            }
            if self
                .api("/version", "GET", None, Some(Duration::from_millis(500)))
                .is_ok()
            {
                let log = std::fs::read(&self.log_path)
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default();
                if listener_start_failed(&log) {
                    self.close();
                    bail!("临时内核代理监听启动失败：\n{}", tail_chars(&log, 800));
                }
                if TcpStream::connect_timeout(&mixed_addr, Duration::from_millis(250)).is_ok() {
                    return Ok(());
                }
            }
        }

        let tail = match std::fs::read(&self.log_path) {
            Ok(bytes) => tail_chars(&String::from_utf8_lossy(&bytes), 800),
            Err(_) => String::new(),
        };
        self.close();
        bail!("临时内核启动失败：\n{tail}")
    }

    pub fn control(&self) -> CoreClient {
        self.control.clone()
    }
    pub fn api(
        &self,
        path: &str,
        method: &str,
        body: Option<&Value>,
        timeout: Option<Duration>,
    ) -> Result<String> {
        self.control.api(path, method, body, timeout)
    }
    pub fn delay(&self, name: &str, rounds: usize, timeout_ms: u64) -> Result<(Vec<i64>, i64)> {
        self.control.delay(name, rounds, timeout_ms, || true)
    }

    /// 停止内核并关闭日志句柄。
    pub fn close(&mut self) {
        self.close_confirmed();
    }

    pub fn close_confirmed(&mut self) -> bool {
        let mut exited = true;
        if let Some(proc) = self.control.proc.take() {
            let mut child = proc.lock().unwrap_or_else(|err| err.into_inner());
            let _ = child.kill();
            exited = wait_briefly(&mut child, CLOSE_WAIT);
        }
        self.log_handle = None;
        self.port_reservations = None;
        exited
    }

    /// 返回本次子进程 PID，供调用方记录和诊断；不用于查找或终止其他进程。
    pub fn pid(&self) -> Option<u32> {
        self.control
            .proc
            .as_ref()
            .map(|proc| proc.lock().unwrap_or_else(|err| err.into_inner()).id())
    }

    /// 剔除后实际可用的节点。
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// 被内核剔除的节点名称。
    pub fn dropped(&self) -> &[String] {
        &self.dropped
    }

    /// 当前实例使用的临时控制器密钥。
    pub fn secret(&self) -> &str {
        &self.control.secret
    }
}

impl CoreClient {
    fn new(
        port: i64,
        secret: String,
        client: reqwest::blocking::Client,
        proc: Option<Arc<Mutex<Child>>>,
        test_url: &str,
    ) -> Self {
        let auth_header = format!("Bearer {secret}");
        let quoted_test_url = utf8_percent_encode(test_url, QUOTE_SET).to_string();
        Self {
            port,
            secret,
            auth_header,
            client,
            proc,
            quoted_test_url,
        }
    }

    pub fn test_handle(port: i64) -> Self {
        Self::new(
            port,
            "pw".to_string(),
            reqwest::blocking::Client::builder()
                .no_proxy()
                .build()
                .unwrap(),
            None,
            "",
        )
    }

    pub fn ensure_running(&self) -> Result<u32> {
        let proc = self
            .proc
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("临时内核尚未启动"))?;
        let mut child = proc.lock().unwrap_or_else(|err| err.into_inner());
        match child.try_wait() {
            Ok(None) => Ok(child.id()),
            Ok(Some(status)) => bail!("临时内核已退出（{status}）"),
            Err(err) => Err(err).context("无法确认临时内核进程状态"),
        }
    }

    /// 直连调用临时内核控制器 API（绕过系统代理）。
    pub fn api(
        &self,
        path: &str,
        method: &str,
        body: Option<&Value>,
        timeout: Option<Duration>,
    ) -> Result<String> {
        let response = self
            .request(path, method, body, timeout)?
            .error_for_status()
            .context("临时内核返回错误")?;
        Ok(response.text()?)
    }
    fn request(
        &self,
        path: &str,
        method: &str,
        body: Option<&Value>,
        timeout: Option<Duration>,
    ) -> Result<reqwest::blocking::Response> {
        let pid = self.ensure_running()?;
        let url = format!("http://127.0.0.1:{}{}", self.port, path);
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .with_context(|| format!("非法 HTTP 方法：{method}"))?;
        let mut request = self
            .client
            .request(method, &url)
            .header(reqwest::header::AUTHORIZATION, self.auth_header.as_str())
            .timeout(timeout.unwrap_or(API_DEFAULT_TIMEOUT));
        if let Some(body) = body {
            let data = serde_json::to_vec(body)?;
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(data);
        }
        let response = request
            .send()
            .with_context(|| format!("请求临时内核失败：{url}"))?;
        let after = self.ensure_running()?;
        if after != pid {
            bail!("临时内核实例已变化，拒绝继续请求：{url}");
        }
        Ok(response)
    }

    /// 多轮延迟测试，返回（各轮结果，最小正值或 -1）。
    pub fn delay(
        &self,
        name: &str,
        rounds: usize,
        timeout_ms: u64,
        active: impl Fn() -> bool,
    ) -> Result<(Vec<i64>, i64)> {
        // Python: timeout = timeout_ms / 1000 + 6（秒）。
        let request_timeout = Duration::from_millis(timeout_ms.saturating_add(6000));
        self.delay_with_timeout(name, rounds, timeout_ms, request_timeout, active)
    }

    fn delay_with_timeout(
        &self,
        name: &str,
        rounds: usize,
        timeout_ms: u64,
        request_timeout: Duration,
        active: impl Fn() -> bool,
    ) -> Result<(Vec<i64>, i64)> {
        let quoted_name = utf8_percent_encode(name, QUOTE_SET);
        let path = format!(
            "/proxies/{quoted_name}/delay?timeout={timeout_ms}&url={}",
            self.quoted_test_url
        );
        let mut results: Vec<i64> = Vec::with_capacity(rounds);
        for _ in 0..rounds {
            if !active() {
                return Err(crate::delay::DelayError::Cancelled.into());
            }
            let delay = match self.request(&path, "GET", None, Some(request_timeout)) {
                Ok(response) => crate::delay::decode(response)?.ms(),
                Err(err) => {
                    let is_timeout = err
                        .downcast_ref::<reqwest::Error>()
                        .is_some_and(|req_err| req_err.is_timeout());
                    if is_timeout {
                        self.ensure_running().map_err(|proc_err| {
                            crate::delay::DelayError::ControllerFault(format!("{proc_err:#}"))
                        })?;
                        match self.api("/version", "GET", None, Some(Duration::from_secs(2))) {
                            Ok(_) => -1,
                            Err(probe_err) => {
                                return Err(crate::delay::DelayError::ControllerFault(format!(
                                    "{probe_err:#}"
                                ))
                                .into());
                            }
                        }
                    } else {
                        return Err(
                            crate::delay::DelayError::ControllerFault(format!("{err:#}")).into(),
                        );
                    }
                }
            };
            results.push(delay);
        }
        let best = results.iter().copied().filter(|value| *value > 0).min();
        Ok((results, best.unwrap_or(-1)))
    }
}
impl Drop for TempCore {
    fn drop(&mut self) {
        self.close();
    }
}

/// 轮询等待子进程退出，最多 `timeout`；返回是否已退出。
fn wait_briefly(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(_) => return false,
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn listener_start_failed(log: &str) -> bool {
    log.lines().any(|line| {
        line.contains("Start Mixed(http+socks) server error")
            || ((line.contains("Start HTTP") || line.contains("Start listener"))
                && line.contains("error"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_public_answers_without_changing_identity() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::new(crate::runtime_cfg::defaults(), None, dir.path().into());
        let tun =
            crate::tun::TunGuard::new_bypass(&cfg, crate::tun::DirectPath::AlreadyOff).unwrap();
        let dns = crate::net::DnsCache::default();
        let mut nodes = vec![];
        for (host, ip) in [
            ("allowed.example", "8.8.4.4"),
            ("denied.example", "10.1.2.3"),
        ] {
            dns.lock()
                .unwrap()
                .insert(host.into(), Some(ip.parse().unwrap()));
            nodes.push(
                serde_json::from_value(
                    json!({"name":host,"server":host,"port":443,"type":"vless","network":"ws"}),
                )
                .unwrap(),
            );
        }
        let mut core = TempCore::new(
            &cfg,
            nodes,
            "pin",
            dir.path(),
            &dir.path().join("log"),
            false,
        )
        .unwrap();
        core.restrict_endpoints(&dns, &tun).unwrap();
        let config = core.runtime_config();
        assert_eq!(core.nodes.len(), 1);
        assert_eq!(core.nodes[0]["server"], "allowed.example");
        assert_eq!(config["proxies"][0]["server"], "8.8.4.4");
        assert_eq!(config["proxies"][0]["servername"], "allowed.example");
        assert_eq!(
            config["proxies"][0]["ws-opts"]["headers"]["Host"],
            "allowed.example"
        );
        assert_eq!(core.dropped, ["denied.example"]);
    }

    #[test]
    fn proxy_index_parses_zero_based_indices() {
        assert_eq!(proxy_index("proxy 0: invalid server"), Some(0));
        assert_eq!(
            proxy_index("time=12:00 level=error msg=\"Parse config error: proxy 12: unsupport proxy type: nope\""),
            Some(12)
        );
        assert_eq!(proxy_index("dial tcp timeout without proxy index"), None);
    }

    #[test]
    fn prune_groups_removes_member_empty_groups_and_dangling_refs() {
        let mut data = json!({
            "proxies": [{"name": "good"}],
            "proxy-groups": [
                {"name": "OnlyBad", "type": "select", "proxies": ["bad"]},
                {"name": "Main", "type": "select", "proxies": ["good", "bad", "OnlyBad"]}
            ]
        });
        prune_groups(&mut data, "bad");
        let groups = data["proxy-groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["name"], json!("Main"));
        assert_eq!(groups[0]["proxies"], json!(["good"]));
    }

    #[test]
    fn apply_drop_from_error_handles_valid_missing_and_oob_indices() {
        let mut data = json!({
            "proxies": [
                {"name": "n0", "type": "socks5", "server": "1.1.1.1", "port": 1080},
                {"name": "n1", "type": "nope", "server": "2.2.2.2", "port": 1080}
            ],
            "proxy-groups": [
                {"name": "OnlyN1", "type": "select", "proxies": ["n1"]},
                {"name": "GLOBAL", "type": "select", "proxies": ["n0", "n1", "OnlyN1"]}
            ]
        });

        let dropped = apply_drop_from_error(&mut data, "proxy 1: unsupport proxy type").unwrap();
        assert_eq!(dropped, "n1");
        assert_eq!(data["proxies"].as_array().unwrap().len(), 1);
        assert_eq!(data["proxy-groups"].as_array().unwrap().len(), 1);
        assert_eq!(data["proxy-groups"][0]["proxies"], json!(["n0"]));

        let err = apply_drop_from_error(&mut data, "proxy 5: out of bounds").unwrap_err();
        assert!(err.to_string().contains("越界 5/1"), "{err}");

        let err = apply_drop_from_error(&mut data, "yaml syntax error").unwrap_err();
        assert!(err.to_string().contains("无法定位节点"), "{err}");
    }

    #[test]
    fn isolated_port_reservations_cover_tcp_and_udp() {
        let reservations: Vec<_> = (0..32)
            .map(|_| PortReservations::reserve().unwrap())
            .collect();
        let ports: Vec<_> = reservations.iter().map(|r| r.mixed_port).collect();
        assert!(reservations
            .iter()
            .all(|r| r.controller_port != r.mixed_port));
        let unique: std::collections::HashSet<_> = ports.iter().copied().collect();
        assert_eq!(unique.len(), ports.len());
        assert!(reservations.iter().all(|r| {
            r.mixed.local_addr().unwrap().port() == r.mixed_port
                && r.mixed_udp.local_addr().unwrap().port() == r.mixed_port
                && r.controller.local_addr().unwrap().port() == r.controller_port
        }));
    }

    #[test]
    fn mixed_port_fallback_uses_dual_protocol_low_range() {
        let (mixed, udp, port) = PortReservations::reserve_mixed(0, None).unwrap();
        assert!((20000..49152).contains(&port));
        assert_eq!(mixed.local_addr().unwrap().port(), port);
        assert_eq!(udp.local_addr().unwrap().port(), port);
    }

    #[test]
    fn port_check_rejects_udp_only_conflict() {
        let (udp, mixed_port) = (20000..49152)
            .find_map(|port| {
                let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).ok()?;
                let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok()?;
                drop(tcp);
                Some((udp, port))
            })
            .expect("找到 TCP 空闲但 UDP 被占用的端口");
        let controller_port = (20000..49152)
            .find(|port| {
                *port != mixed_port && TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).is_ok()
            })
            .expect("找到空闲控制器端口");
        let err =
            ensure_ports_available(controller_port.into(), mixed_port.into(), true).unwrap_err();
        assert!(err.to_string().contains("UDP"), "{err}");
        assert!(ensure_ports_available(controller_port.into(), mixed_port.into(), false).is_ok());
        drop(udp);
    }

    #[test]
    fn direct_config_uses_in_user_listener_reject_fallback_and_pins() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::new(crate::runtime_cfg::defaults(), None, dir.path().into());
        cfg.data["temp_core"]["port"] = json!(9311);
        cfg.data["temp_core"]["mixed_port"] = json!(9312);
        cfg.data["temp_core"]["secret"] = json!("s3cr3t");
        cfg.data["temp_core"]["routing_mode"] = json!("direct");
        let dns = crate::net::DnsCache::default();
        dns.lock()
            .unwrap()
            .insert("edge.example".into(), Some("8.8.4.4".parse().unwrap()));
        let tun =
            crate::tun::TunGuard::new_bypass(&cfg, crate::tun::DirectPath::AlreadyOff).unwrap();
        let nodes = vec![serde_json::from_value(
            json!({"name":"m0000","server":"edge.example","port":443,"type":"vless","network":"ws"}),
        )
        .unwrap()];
        let mut core = TempCore::for_probe(
            &cfg,
            nodes,
            "direct",
            dir.path(),
            &dir.path().join("direct.log"),
            false,
        )
        .unwrap();
        core.restrict_endpoints(&dns, &tun).unwrap();
        core.rebuild_route_users();
        assert!(core.direct_routing());
        assert_eq!(
            core.route_auth("m0000"),
            Some(("u0000".to_string(), "s3cr3t".to_string()))
        );
        let config = core.runtime_config();
        assert!(config.get("mixed-port").is_none());
        assert_eq!(config["mode"], "rule");
        assert_eq!(config["listeners"][0]["type"], "http");
        assert_eq!(config["listeners"][0]["port"], 9312);
        assert_eq!(config["listeners"][0]["listen"], "127.0.0.1");
        assert_eq!(
            config["listeners"][0]["users"],
            json!([{"username":"u0000","password":"s3cr3t"}])
        );
        assert_eq!(
            config["rules"],
            json!(["IN-USER,u0000,m0000", "MATCH,REJECT"])
        );
        assert_eq!(config["proxies"][0]["server"], "8.8.4.4");
        assert_eq!(config["proxies"][0]["servername"], "edge.example");
        assert_eq!(
            config["proxies"][0]["ws-opts"]["headers"]["Host"],
            "edge.example"
        );
    }

    #[test]
    fn unsafe_node_name_falls_back_in_auto_and_errors_in_direct() {
        let dir = tempfile::tempdir().unwrap();
        let make_node = |name: &str| {
            serde_json::from_value(
                json!({"name": name, "server": "127.0.0.1", "port": 1080, "type": "socks5"}),
            )
            .unwrap()
        };
        assert!(!can_direct_route(&[make_node("a,b")]));
        assert!(!can_direct_route(&[make_node("a\nb")]));
        assert!(!can_direct_route(&[make_node("dup"), make_node("dup")]));
        assert!(!can_direct_route(&[make_node("")]));
        assert!(can_direct_route(&[make_node("m0000"), make_node("m0001")]));

        let mut cfg = Config::new(crate::runtime_cfg::defaults(), None, dir.path().into());
        cfg.data["clash"]["exe"] = json!(dir.path().join("missing-mihomo.exe"));
        cfg.data["temp_core"]["routing_mode"] = json!("direct");
        let mut direct_core = TempCore::for_probe(
            &cfg,
            vec![make_node("bad,name")],
            "bad-direct",
            dir.path(),
            &dir.path().join("bad-direct.log"),
            false,
        )
        .unwrap();
        let err = direct_core.prepare().unwrap_err();
        assert!(err.to_string().contains("直连路由"), "{err}");

        cfg.data["temp_core"]["routing_mode"] = json!("auto");
        let mut auto_core = TempCore::for_probe(
            &cfg,
            vec![make_node("bad,name")],
            "bad-auto",
            dir.path(),
            &dir.path().join("bad-auto.log"),
            false,
        )
        .unwrap();
        let err = auto_core.prepare().unwrap_err();
        assert!(!auto_core.direct_routing());
        assert!(err.to_string().contains("无法启动内核"), "{err}");
    }

    #[test]
    fn temp_core_delay_propagates_controller_or_process_error() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::new(crate::runtime_cfg::defaults(), None, dir.path().into());
        let core = TempCore::new(
            &cfg,
            vec![],
            "unstarted-delay",
            dir.path(),
            &dir.path().join("unstarted.log"),
            false,
        )
        .unwrap();
        let err = core.delay("p1", 1, 500).unwrap_err();
        assert!(
            err.downcast_ref::<crate::delay::DelayError>()
                .is_some_and(|e| matches!(e, crate::delay::DelayError::ControllerFault(_))),
            "expected ControllerFault, got {err:#}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn core_client_delay_survives_single_node_client_timeout_when_controller_healthy() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let version_status = Arc::new(std::sync::atomic::AtomicU16::new(200));
        let v_flag = Arc::clone(&version_status);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let server_thread = std::thread::spawn(move || {
            while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
                let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(100)) else {
                    continue;
                };
                if req.url().contains("/delay?") {
                    std::thread::sleep(Duration::from_millis(600));
                    let _ =
                        req.respond(tiny_http::Response::from_string("{}").with_status_code(200));
                } else if req.url().starts_with("/version") {
                    let code = v_flag.load(std::sync::atomic::Ordering::Relaxed);
                    let body = if code == 200 {
                        r#"{"version":"test"}"#
                    } else {
                        ""
                    };
                    let _ =
                        req.respond(tiny_http::Response::from_string(body).with_status_code(code));
                }
            }
        });
        let output = tempfile::tempfile().unwrap();
        let child = job::spawn_for_test(
            &[
                // Keep the fixture alive independently of ICMP permissions.
                std::ffi::OsStr::new("powershell.exe"),
                std::ffi::OsStr::new("-NoProfile"),
                std::ffi::OsStr::new("-NonInteractive"),
                std::ffi::OsStr::new("-Command"),
                std::ffi::OsStr::new("Start-Sleep -Seconds 20"),
            ],
            &output,
        )
        .unwrap();
        let proc = Arc::new(Mutex::new(child));
        let control = CoreClient::new(
            i64::from(port),
            String::new(),
            reqwest::blocking::Client::builder()
                .no_proxy()
                .build()
                .unwrap(),
            Some(Arc::clone(&proc)),
            "https://example.invalid/204",
        );
        let (rounds, best) = control
            .delay_with_timeout("n1", 1, 100, Duration::from_millis(200), || true)
            .unwrap();
        assert_eq!((rounds, best), (vec![-1], -1));

        version_status.store(503, std::sync::atomic::Ordering::Relaxed);
        let err = control
            .delay_with_timeout("n1", 1, 100, Duration::from_millis(200), || true)
            .unwrap_err();
        assert!(
            err.downcast_ref::<crate::delay::DelayError>()
                .is_some_and(|e| matches!(e, crate::delay::DelayError::ControllerFault(_))),
            "expected ControllerFault when /version fails, got {err:#}"
        );

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = proc.lock().unwrap().kill();
        let _ = proc.lock().unwrap().wait();
        server_thread.join().unwrap();
    }

    #[test]
    fn can_direct_route_rejects_reserved_policy_names() {
        for reserved in [
            "DIRECT",
            "direct",
            "REJECT",
            "REJECT-DROP",
            "PASS",
            "COMPATIBLE",
            "GLOBAL",
        ] {
            let nodes = vec![json!({"name": reserved}).as_object().unwrap().clone()];
            assert!(
                !can_direct_route(&nodes),
                "should reject reserved policy {reserved}"
            );
        }
        let ok = vec![json!({"name": "m0000"}).as_object().unwrap().clone()];
        assert!(can_direct_route(&ok));
    }

    #[test]
    fn listener_start_failed_checks_per_line() {
        assert!(!listener_start_failed(
            "level=info msg=\"Start HTTP server listening at 127.0.0.1:7893\"\nlevel=warning msg=\"other error\""
        ));
        assert!(listener_start_failed(
            "level=error msg=\"Start HTTP server error: address already in use\""
        ));
        assert!(listener_start_failed(
            "level=error msg=\"Start listener[probe-http] error: bind failed\""
        ));
        assert!(listener_start_failed(
            "level=error msg=\"Start Mixed(http+socks) server error: bind failed\""
        ));
    }

    #[test]
    fn prune_groups_cascades_nested_empty_parents() {
        let mut data = json!({
            "proxy-groups": [
                {"name": "leaf", "type": "select", "proxies": ["victim"]},
                {"name": "parent", "type": "select", "proxies": ["leaf"]},
                {"name": "root", "type": "select", "proxies": ["parent", "keep"]},
                {"name": "keep", "type": "select", "proxies": ["alive"]}
            ]
        });
        prune_groups(&mut data, "victim");
        let groups = data["proxy-groups"].as_array().unwrap();
        let names: Vec<&str> = groups.iter().map(|g| g["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["root", "keep"]);
        assert_eq!(groups[0]["proxies"], json!(["keep"]));
    }

    #[test]
    fn runtime_config_pins_host_headers_for_http_h2_and_httpupgrade() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = Config::new(
            crate::runtime_cfg::defaults(),
            None,
            tmp.path().to_path_buf(),
        );
        cfg.data["temp_core"]["port"] = json!(19091);
        cfg.data["temp_core"]["mixed_port"] = json!(19092);
        let uuid = "11111111-1111-4111-8111-111111111111";
        let nodes = vec![
            json!({"name": "n0", "type": "vless", "uuid": uuid, "server": "cdn.example", "port": 443, "network": "httpupgrade"})
                .as_object()
                .unwrap()
                .clone(),
            json!({"name": "n1", "type": "vmess", "uuid": uuid, "alterId": 0, "cipher": "auto", "server": "cdn.example", "port": 443, "network": "http"})
                .as_object()
                .unwrap()
                .clone(),
            json!({"name": "n2", "type": "vless", "uuid": uuid, "server": "cdn.example", "port": 443, "network": "h2"})
                .as_object()
                .unwrap()
                .clone(),
        ];
        let mut core = TempCore::for_probe(
            &cfg,
            nodes,
            "pin-http",
            tmp.path(),
            &tmp.path().join("c.log"),
            false,
        )
        .unwrap();
        core.pins
            .insert("cdn.example".into(), "203.0.113.10".into());
        let rc = core.runtime_config();
        let proxies = rc["proxies"].as_array().unwrap();
        assert_eq!(proxies.len(), 3);
        assert_eq!(
            proxies[0]["ws-opts"]["headers"]["Host"],
            json!("cdn.example")
        );
        assert_eq!(
            proxies[1]["http-opts"]["headers"]["Host"],
            json!(["cdn.example"])
        );
        assert_eq!(proxies[2]["h2-opts"]["host"], json!(["cdn.example"]));
        for p in proxies {
            assert_eq!(p["server"], json!("203.0.113.10"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn wait_for_test_while_cancels_long_child_promptly() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancelled);
        let output = tempfile::tempfile().unwrap();
        let child = job::spawn_for_test(
            &[
                // Keep the fixture alive independently of ICMP permissions.
                std::ffi::OsStr::new("powershell.exe"),
                std::ffi::OsStr::new("-NoProfile"),
                std::ffi::OsStr::new("-NonInteractive"),
                std::ffi::OsStr::new("-Command"),
                std::ffi::OsStr::new("Start-Sleep -Seconds 20"),
            ],
            &output,
        )
        .unwrap();
        let trigger = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            flag.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let err = wait_for_test_while(child, Duration::from_secs(15), &|| {
            if cancelled.load(Ordering::Acquire) {
                bail!("cancelled");
            }
            Ok(())
        })
        .expect_err("取消后应立即中止等待");
        trigger.join().unwrap();
        assert!(err.to_string().contains("cancelled"), "{err:#}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "取消响应过慢：{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn core_client_precomputes_auth_header_and_quoted_test_url() {
        let client = CoreClient::new(
            9099,
            "s3cr3t".to_string(),
            reqwest::blocking::Client::builder()
                .no_proxy()
                .build()
                .unwrap(),
            None,
            "https://www.gstatic.com/generate_204?a=1&b=2",
        );
        assert_eq!(client.auth_header, "Bearer s3cr3t");
        assert_eq!(
            client.quoted_test_url,
            "https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204%3Fa%3D1%26b%3D2"
        );
        let handle = CoreClient::test_handle(9100);
        assert_eq!(handle.auth_header, "Bearer pw");
        assert_eq!(handle.quoted_test_url, "");
    }

    #[test]
    fn temp_core_config_synced_tracks_mutations_and_skips_redundant_dump() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::new(crate::runtime_cfg::defaults(), None, dir.path().into());
        let reserved = PortReservations::reserve().unwrap();
        cfg.data["temp_core"]["port"] = json!(reserved.controller_port);
        cfg.data["temp_core"]["mixed_port"] = json!(reserved.mixed_port);
        cfg.data["temp_core"]["routing_mode"] = json!("auto");
        cfg.data["clash"]["exe"] = json!(dir.path().join("missing-mihomo.exe"));
        let dns = crate::net::DnsCache::default();
        dns.lock()
            .unwrap()
            .insert("edge.example".into(), Some("8.8.4.4".parse().unwrap()));
        let tun =
            crate::tun::TunGuard::new_bypass(&cfg, crate::tun::DirectPath::AlreadyOff).unwrap();
        let node: Node = serde_json::from_value(
            json!({"name": "n0", "server": "edge.example", "port": 443, "type": "vless"}),
        )
        .unwrap();
        let mut core = TempCore::for_probe(
            &cfg,
            vec![node],
            "sync",
            dir.path(),
            &dir.path().join("sync.log"),
            false,
        )
        .unwrap();
        core.port_reservations = Some(reserved);
        assert!(!core.config_synced);

        // 1) restrict_endpoints 新增 pin 会保持/重置 config_synced = false。
        core.config_synced = true;
        core.restrict_endpoints(&dns, &tun).unwrap();
        assert!(!core.config_synced);

        // 2) 无变更再次 restrict_endpoints 不破坏 config_synced。
        core.config_synced = true;
        core.restrict_endpoints(&dns, &tun).unwrap();
        assert!(core.config_synced);

        // 3) config_synced == true 且文件已存在时，start_while 不覆盖已有文件。
        std::fs::write(&core.path, "sentinel: true\n").unwrap();
        let err = core.start_while(|| Ok(())).unwrap_err();
        assert!(err.to_string().contains("无法启动隔离临时内核"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&core.path).unwrap(),
            "sentinel: true\n"
        );
        assert!(core.config_synced);

        // 4) 文件缺失时，即使 config_synced == true 也会重新 dump_yaml。
        core.port_reservations = Some(PortReservations::reserve().unwrap());
        let ports = core.port_reservations.as_ref().unwrap();
        core.cfg.data["temp_core"]["port"] = json!(ports.controller_port);
        core.cfg.data["temp_core"]["mixed_port"] = json!(ports.mixed_port);
        core.control.port = i64::from(ports.controller_port);
        std::fs::remove_file(&core.path).unwrap();
        let err = core.start_while(|| Ok(())).unwrap_err();
        assert!(err.to_string().contains("无法启动隔离临时内核"), "{err}");
        assert!(core.path.is_file());
        assert!(std::fs::read_to_string(&core.path)
            .unwrap()
            .contains("8.8.4.4"));
        assert!(core.config_synced);

        // 5) prepare_while 回退 direct_routing = false 时重置 config_synced = false。
        let bad_node: Node = serde_json::from_value(
            json!({"name": "bad,name", "server": "127.0.0.1", "port": 1080, "type": "socks5"}),
        )
        .unwrap();
        let mut auto_core = TempCore::for_probe(
            &cfg,
            vec![bad_node],
            "sync-fallback",
            dir.path(),
            &dir.path().join("sync-fallback.log"),
            false,
        )
        .unwrap();
        auto_core.config_synced = true;
        let _ = auto_core.prepare_while(|| Ok(())).unwrap_err();
        assert!(!auto_core.direct_routing());
        assert!(!auto_core.config_synced);
    }

    #[test]
    fn prune_groups_handles_no_empty_and_sibling_cascade() {
        let mut untouched = json!({
            "proxy-groups": [
                {"name": "A", "type": "select", "proxies": ["n1", "n2"]},
                {"name": "B", "type": "select", "proxies": ["n2", 123]}
            ]
        });
        prune_groups(&mut untouched, "missing");
        assert_eq!(untouched["proxy-groups"].as_array().unwrap().len(), 2);
        assert_eq!(untouched["proxy-groups"][1]["proxies"], json!(["n2", 123]));

        let mut cascade = json!({
            "proxy-groups": [
                {"name": "e1", "type": "select", "proxies": ["gone"]},
                {"name": "e2", "type": "select", "proxies": ["gone"]},
                {"name": "mid", "type": "select", "proxies": ["e1", "e2"]},
                {"name": "top", "type": "select", "proxies": ["mid", "alive", 42]},
                {"name": "alive", "type": "select", "proxies": ["ok"]}
            ]
        });
        prune_groups(&mut cascade, "gone");
        let groups = cascade["proxy-groups"].as_array().unwrap();
        let names: Vec<&str> = groups.iter().map(|g| g["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["top", "alive"]);
        assert_eq!(groups[0]["proxies"], json!(["alive", 42]));
    }

    #[test]
    fn find_in_path_env_handles_dirs_and_pathext() {
        let dir1 = tempfile::tempdir().unwrap();
        let dir2 = tempfile::tempdir().unwrap();
        let dir3 = tempfile::tempdir().unwrap();
        // 同名目录应被跳过。
        std::fs::create_dir(dir1.path().join("mihomo")).unwrap();
        // dir2 放入不可执行普通文件，dir3 放入可执行文件；Unix 下应跳过 dir2。
        let non_exec = dir2.path().join("mihomo");
        let exec = dir3.path().join("mihomo");
        std::fs::write(&non_exec, b"not-exec").unwrap();
        std::fs::write(&exec, b"bin").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
            std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path_env = std::env::join_paths([dir1.path(), dir2.path(), dir3.path()]).unwrap();

        let expected = if cfg!(unix) { &exec } else { &non_exec };
        assert_eq!(
            find_in_path_env(Path::new("mihomo"), Some(&path_env), None, false),
            Some(expected.clone())
        );
        assert_eq!(
            find_in_path_env(Path::new("missing-core"), Some(&path_env), None, false),
            None
        );

        // use_pathext=true 时不把无扩展名普通文件当成可执行程序。
        assert_eq!(
            find_in_path_env(
                Path::new("mihomo"),
                Some(&path_env),
                Some(std::ffi::OsStr::new(".com;.exe")),
                true,
            ),
            None
        );
        // 写入带 PATHEXT 的可执行文件后应准确命中。
        std::fs::write(dir2.path().join("mihomo.exe"), b"exe").unwrap();
        assert_eq!(
            find_in_path_env(
                Path::new("mihomo"),
                Some(&path_env),
                Some(std::ffi::OsStr::new(".com;.exe")),
                true,
            ),
            Some(dir2.path().join("mihomo.exe"))
        );
        assert_eq!(
            find_in_path_env(Path::new("mihomo"), None, None, false),
            None
        );
    }

    #[test]
    fn resolve_exe_file_finds_bare_path_command() {
        let root = tempfile::tempdir().unwrap();
        let bare = if cfg!(windows) { "cmd" } else { "sh" };
        let mut cfg = Config::new(crate::runtime_cfg::defaults(), None, root.path().into());
        cfg.data["clash"]["exe"] = json!(bare);
        let found = resolve_exe_file(&cfg).expect("PATH 中的裸命令应解析到文件");
        assert!(found.is_file());

        cfg.data["clash"]["exe"] = json!("cnodes-nonexistent-core-xyz");
        assert!(resolve_exe_file(&cfg).is_none());
    }

    #[test]
    fn inspect_exe_distinguishes_missing_dir_path_and_unix_permissions() {
        let root = tempfile::tempdir().unwrap();
        let mut cfg = Config::new(crate::runtime_cfg::defaults(), None, root.path().into());

        // 空配置 -> MissingConfig
        cfg.data["clash"]["exe"] = json!("   ");
        assert_eq!(inspect_exe(&cfg), ExeStatus::MissingConfig);

        // 指向目录 -> IsDirectory
        let dir = root.path().join("mihomo-dir");
        std::fs::create_dir_all(&dir).unwrap();
        cfg.data["clash"]["exe"] = json!(dir.to_string_lossy().to_string());
        assert_eq!(inspect_exe(&cfg), ExeStatus::IsDirectory(dir));

        // 显式不存在的路径 -> NotFound
        let missing = root.path().join("missing-mihomo.exe");
        cfg.data["clash"]["exe"] = json!(missing.to_string_lossy().to_string());
        assert_eq!(inspect_exe(&cfg), ExeStatus::NotFound(missing));

        // PATH 裸命令 -> Found
        let bare = if cfg!(windows) { "cmd" } else { "sh" };
        cfg.data["clash"]["exe"] = json!(bare);
        assert!(matches!(inspect_exe(&cfg), ExeStatus::Found(_)));

        // PATH 中不存在的裸命令 -> NotFound
        cfg.data["clash"]["exe"] = json!("cnodes-nonexistent-core-xyz");
        assert_eq!(
            inspect_exe(&cfg),
            ExeStatus::NotFound(PathBuf::from("cnodes-nonexistent-core-xyz"))
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bin = root.path().join("mihomo-bin");
            std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o644)).unwrap();
            cfg.data["clash"]["exe"] = json!(bin.to_string_lossy().to_string());
            assert_eq!(inspect_exe(&cfg), ExeStatus::NotExecutable(bin.clone()));

            // 裸命令在 PATH 中缺少 +x 权限时也返回 NotExecutable
            let path_dir = tempfile::tempdir().unwrap();
            let path_bin = path_dir.path().join("my-mihomo");
            std::fs::write(&path_bin, b"#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path_bin, std::fs::Permissions::from_mode(0o644)).unwrap();
            cfg.data["clash"]["exe"] = json!("my-mihomo");
            assert_eq!(
                inspect_exe_with_env(&cfg, Some(path_dir.path().as_os_str()), None, false),
                ExeStatus::NotExecutable(path_bin.clone())
            );

            // 赋权 0o755 后应返回 Found
            std::fs::set_permissions(&path_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(
                inspect_exe_with_env(&cfg, Some(path_dir.path().as_os_str()), None, false),
                ExeStatus::Found(path_bin)
            );
        }
    }
}
