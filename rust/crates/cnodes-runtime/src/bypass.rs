//! 免关全局 TUN 不断网直连旁路：支持物理网卡绑定与进程规则旁路。
//!
//! 两种旁路均在真正发起探测前通过 `net::control_probe` 核验流量确实绕过了代理/TUN，
//! 失败时按 `BypassMode::Auto` 安全回退或中止，绝不破坏正在使用的线上网络。

use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::Value;
use socket2::{SockAddr, Socket};

use crate::net;
use cnodes_domain::types::Config;

/// 直连探测旁路模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BypassMode {
    /// 默认传统模式：临时关闭 TUN 并登记恢复日志，结束后恢复。
    DisableTun,
    /// 智能模式：优先物理网卡绑定，其次进程规则旁路，均不可用时回退临时关闭 TUN。
    Auto,
    /// 强制使用物理网卡出站绑定（失败直接中止，不触碰线上 TUN）。
    Interface,
    /// 强制使用进程名直连规则与独立内核别名（失败直接中止，不触碰线上 TUN）。
    Process,
}

impl BypassMode {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "disable_tun" | "off" => Ok(Self::DisableTun),
            "auto" => Ok(Self::Auto),
            "interface" => Ok(Self::Interface),
            "process" | "process_rule" => Ok(Self::Process),
            other => {
                bail!("不支持的旁路模式 {other}（支持 disable_tun、auto、interface、process）")
            }
        }
    }
}

/// 物理出站网卡绑定信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundBind {
    pub interface_name: String,
    pub ipv4: Option<Ipv4Addr>,
    pub if_index: Option<u32>,
}

/// 当前正在运行的探测会话旁路上下文。
#[derive(Debug, Clone, Default)]
pub struct ActiveBypass {
    pub outbound: Option<OutboundBind>,
    pub core_exe: Option<PathBuf>,
}

static ACTIVE_BYPASS: OnceLock<RwLock<ActiveBypass>> = OnceLock::new();

fn active_slot() -> &'static RwLock<ActiveBypass> {
    ACTIVE_BYPASS.get_or_init(|| RwLock::new(ActiveBypass::default()))
}

/// RAII 旁路会话守卫：进入扫描/验证会话时激活，退出或 unwind 时自动清空。
pub struct BypassSessionGuard;

impl BypassSessionGuard {
    pub fn activate(active: ActiveBypass) -> Self {
        let mut guard = active_slot().write().unwrap_or_else(|e| e.into_inner());
        *guard = active;
        Self
    }
}

impl Drop for BypassSessionGuard {
    fn drop(&mut self) {
        clear_active();
    }
}

pub fn clear_active() {
    let mut guard = active_slot().write().unwrap_or_else(|e| e.into_inner());
    *guard = ActiveBypass::default();
}

/// 当前会话激活的物理出站网卡（未开启网卡旁路时返回 `None`）。
pub fn active_outbound() -> Option<OutboundBind> {
    active_slot()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .outbound
        .clone()
}

/// 当前会话注入到临时 `mihomo` 的 `interface-name`。
pub fn active_interface_name() -> Option<String> {
    active_slot()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .outbound
        .as_ref()
        .map(|b| b.interface_name.clone())
        .filter(|name| !name.is_empty())
}

/// 当前会话使用的独立内核可执行文件别名（进程规则旁路时生效）。
pub fn active_core_exe() -> Option<PathBuf> {
    active_slot()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .core_exe
        .clone()
}

/// 识别虚拟/隧道网卡名称或描述，防止把流量重新绑定进 TUN 环路。
pub fn is_virtual_interface_name(name_or_desc: &str) -> bool {
    let lower = name_or_desc.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    const KEYWORDS: &[&str] = &[
        "meta",
        "clash",
        "mihomo",
        "wintun",
        "sing-box",
        "singbox",
        "utun",
        "tun",
        "tap",
        "wireguard",
        "wg",
        "tailscale",
        "zerotier",
        "vethernet",
        "hyper-v",
        "vmware",
        "virtualbox",
        "vbox",
        "docker",
        "veth",
        "br-",
        "virbr",
        "loopback",
        "npcap",
        "teredo",
        "isatap",
    ];
    KEYWORDS.iter().any(|kw| {
        if *kw == "tun" || *kw == "tap" || *kw == "wg" {
            // 避免误伤含子串的普通名称，按边界匹配或前缀匹配
            lower == *kw
                || lower.starts_with(&format!("{kw}0"))
                || lower.starts_with(&format!("{kw}-"))
                || lower.starts_with(&format!("{kw}_"))
                || lower.contains(&format!(" {kw}"))
                || lower.contains(&format!("-{kw}"))
                || lower.contains(&format!("_{kw}"))
        } else {
            lower.contains(kw)
        }
    })
}

/// 判断 IPv4 地址是否可用于自动探测到的物理出站（排除回环、链路本地、Fake-IP 等）。
pub fn is_usable_physical_ipv4(ip: Ipv4Addr) -> bool {
    if ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
    {
        return false;
    }
    let [a, b, ..] = ip.octets();
    // 排除 Clash Fake-IP 段 198.18.0.0/15
    if a == 198 && (b == 18 || b == 19) {
        return false;
    }
    // 排除 CGNAT / Tailscale 段 100.64.0.0/10
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    true
}

/// 结合用户显式配置与系统网卡列表解析出出站物理绑定信息。
pub fn resolve_outbound_bind(cfg: &Config) -> Result<OutboundBind> {
    let explicit_iface = cfg.get_str("network.bind_interface", "").trim().to_string();
    let explicit_ip_raw = cfg.get_str("network.bind_ip", "").trim().to_string();
    let explicit_ip: Option<Ipv4Addr> = if explicit_ip_raw.is_empty() {
        None
    } else {
        let ip: Ipv4Addr = explicit_ip_raw
            .parse()
            .with_context(|| format!("network.bind_ip 非法：{explicit_ip_raw}"))?;
        if ip.is_unspecified() {
            bail!("network.bind_ip 不能为 0.0.0.0");
        }
        Some(ip)
    };

    let adapters = enumerate_adapters();
    if !explicit_iface.is_empty() && explicit_ip.is_some() {
        let matched = adapters.iter().find(|a| {
            a.interface_name.eq_ignore_ascii_case(&explicit_iface)
                || a.adapter_id
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&explicit_iface))
                || a.ipv4 == explicit_ip
        });
        return Ok(OutboundBind {
            interface_name: explicit_iface,
            ipv4: explicit_ip,
            if_index: matched.and_then(|a| a.if_index),
        });
    }

    if !explicit_iface.is_empty() {
        if let Some(found) = adapters.iter().find(|a| {
            a.interface_name.eq_ignore_ascii_case(&explicit_iface)
                || a.adapter_id
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&explicit_iface))
        }) {
            return Ok(OutboundBind {
                interface_name: found.interface_name.clone(),
                ipv4: explicit_ip.or(found.ipv4),
                if_index: found.if_index,
            });
        }
        #[cfg(windows)]
        bail!("指定的网卡不存在或未启用，无法绑定物理出站");
        #[cfg(not(windows))]
        return Ok(OutboundBind {
            interface_name: explicit_iface,
            ipv4: explicit_ip,
            if_index: None,
        });
    }

    if let Some(ip) = explicit_ip {
        if let Some(found) = adapters.iter().find(|a| a.ipv4 == Some(ip)) {
            return Ok(OutboundBind {
                interface_name: found.interface_name.clone(),
                ipv4: Some(ip),
                if_index: found.if_index,
            });
        }
        return Ok(OutboundBind {
            interface_name: String::new(),
            ipv4: Some(ip),
            if_index: None,
        });
    }

    let mut physical: Vec<&DetectedAdapter> = adapters
        .iter()
        .filter(|a| !a.is_virtual)
        .filter(|a| a.ipv4.is_some_and(is_usable_physical_ipv4))
        .collect();
    physical.sort_by_key(|a| (!a.has_gateway, !a.is_wired_or_wifi, a.metric));

    if let Some(best) = physical.first() {
        return Ok(OutboundBind {
            interface_name: best.interface_name.clone(),
            ipv4: best.ipv4,
            if_index: best.if_index,
        });
    }

    // 非 Linux/Windows 平台兜底尝试仅通过系统默认物理通道探测源 IP
    if let Some(fallback) = adapters.iter().find(|a| !a.is_virtual) {
        return Ok(OutboundBind {
            interface_name: fallback.interface_name.clone(),
            ipv4: fallback.ipv4,
            if_index: fallback.if_index,
        });
    }

    bail!("未自动探测到可用的非虚拟物理出站网卡，请检查网络连接或在 settings.yaml 中配置 network.bind_interface / network.bind_ip")
}

/// 在发起 TCP 连接前将 IPv4 套接字绑定到指定物理网卡或源 IP（回环目标自动豁免）。
pub fn bind_socket_v4(sock: &Socket, target: SocketAddrV4, bind: &OutboundBind) -> io::Result<()> {
    if target.ip().is_loopback() {
        return Ok(());
    }

    #[cfg(windows)]
    if let Some(if_index) = bind.if_index.filter(|&idx| idx != 0) {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{setsockopt, IPPROTO_IP, IP_UNICAST_IF};

        let be_index = if_index.to_be();
        let rc = unsafe {
            setsockopt(
                sock.as_raw_socket() as _,
                IPPROTO_IP,
                IP_UNICAST_IF,
                (&be_index as *const u32).cast(),
                std::mem::size_of::<u32>() as i32,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    if !bind.interface_name.is_empty() {
        match sock.bind_device(Some(bind.interface_name.as_bytes())) {
            Ok(()) => {}
            Err(err)
                if err.kind() == io::ErrorKind::PermissionDenied
                    && bind.ipv4.is_some_and(|ip| !ip.is_loopback()) =>
            {
                // 非特权容器若无 CAP_NET_RAW，退回到下方的源 IP 绑定
            }
            Err(err) => return Err(err),
        }
    }

    if let Some(ip) = bind.ipv4.filter(|ip| !ip.is_loopback()) {
        sock.bind(&SockAddr::from(SocketAddrV4::new(ip, 0)))?;
    }
    Ok(())
}

/// 为进程规则旁路准备独立命名的临时内核可执行文件（例如 `coretest/cnodes-mihomo.exe`）。
pub fn stage_distinct_core_binary(cfg: &Config) -> Result<PathBuf> {
    let source = crate::core::resolve_exe_file(cfg)
        .ok_or_else(|| match crate::core::resolve_exe_path(cfg) {
            Some(path) => anyhow::anyhow!("未找到内核可执行文件：{}", path.display()),
            None => anyhow::anyhow!("未配置 clash.exe"),
        })?
        .canonicalize()
        .context("无法解析内核可执行文件的真实路径")?;
    let coretest = cfg.path("paths.coretest", Some("coretest"))?;
    std::fs::create_dir_all(&coretest)?;
    let alias_name = if cfg!(windows) {
        "cnodes-mihomo.exe"
    } else {
        "cnodes-mihomo"
    };
    let alias = coretest.join(alias_name);

    if alias.is_file() && source == alias.canonicalize()? {
        return Ok(alias);
    }
    if alias.symlink_metadata().is_ok() {
        std::fs::remove_file(&alias)
            .with_context(|| format!("清理旧进程旁路内核失败：{}", alias.display()))?;
    }
    if std::fs::hard_link(&source, &alias).is_err() {
        std::fs::copy(&source, &alias).with_context(|| {
            format!(
                "复制进程旁路内核失败：{} -> {}",
                source.display(),
                alias.display()
            )
        })?;
    }
    Ok(alias)
}

/// 检查线上 Clash 控制器是否已正确配置放行当前 CLI 与独立内核进程的 DIRECT 规则。
pub fn check_process_rules(cfg: &Config, alias_exe: &Path) -> Result<()> {
    let conf_text = net::api(cfg, "/configs", "GET", None, Some(Duration::from_secs(5)))
        .context("进程规则旁路需要访问线上 Clash 控制器 /configs")?;
    let conf: Value = serde_json::from_str(&conf_text).context("解析控制器 /configs 失败")?;
    let tun_on = conf
        .get("tun")
        .and_then(|t| t.get("enable"))
        .and_then(Value::as_bool)
        .context("控制器未返回有效 tun.enable")?;
    if !tun_on {
        return Ok(());
    }

    let mode = conf.get("mode").and_then(Value::as_str).unwrap_or("");
    if !mode.eq_ignore_ascii_case("rule") {
        bail!("线上 Clash 未确认处于 rule 模式；请改为 rule 模式或使用 --bypass interface");
    }
    let find_proc = conf
        .get("find-process-mode")
        .and_then(Value::as_str)
        .unwrap_or("");
    if find_proc.eq_ignore_ascii_case("off") {
        bail!("线上 Clash 的 find-process-mode 为 off，无法匹配进程规则；请开启进程匹配或使用 --bypass interface");
    }

    let rules_text = net::api(cfg, "/rules", "GET", None, Some(Duration::from_secs(5)))
        .context("读取线上 Clash /rules 失败")?;
    let rules_json: Value = serde_json::from_str(&rules_text).context("解析控制器 /rules 失败")?;
    let rules = rules_json
        .get("rules")
        .and_then(Value::as_array)
        .context("控制器 /rules 缺少 rules 数组")?;

    let cli = std::env::current_exe()?;
    let alias = alias_exe.canonicalize()?;
    let cli_name = cli
        .file_name()
        .context("无法确定 CLI 名称")?
        .to_string_lossy();
    let alias_name = alias
        .file_name()
        .context("无法确定内核名称")?
        .to_string_lossy();
    let cli_ok = has_direct_process_rule(rules, &cli);
    let alias_ok = has_direct_process_rule(rules, &alias);
    if !cli_ok || !alias_ok {
        bail!(
            "线上 Clash 规则未放行直连探测进程；请在 Clash Verge 中补充前置规则：\n  - PROCESS-NAME,{cli_name},DIRECT\n  - PROCESS-NAME,{alias_name},DIRECT"
        );
    }
    Ok(())
}

fn process_matches(actual: &str, expected: &str) -> bool {
    #[cfg(windows)]
    {
        let normalize = |s: &str| s.trim_start_matches(r"\\?\").replace('/', "\\");
        normalize(actual).eq_ignore_ascii_case(&normalize(expected))
    }
    #[cfg(not(windows))]
    {
        actual == expected
    }
}

// 只接受能证明优先直连的规则，无法排除提前分流时拒绝旁路。
fn has_direct_process_rule(rules: &[Value], exe: &Path) -> bool {
    for rule in rules {
        let direct = rule["proxy"].as_str() == Some("DIRECT");
        let kind = rule["type"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let target = match kind.as_str() {
            "processname" | "process-name" => exe.file_name().and_then(|v| v.to_str()),
            "processpath" | "process-path" => exe.to_str(),
            _ if direct => continue,
            _ => return false,
        };
        let (Some(target), Some(payload)) = (target, rule["payload"].as_str()) else {
            return false;
        };
        if process_matches(payload, target) {
            return direct;
        }
    }
    false
}

#[derive(Debug, Clone)]
struct DetectedAdapter {
    interface_name: String,
    adapter_id: Option<String>,
    ipv4: Option<Ipv4Addr>,
    if_index: Option<u32>,
    has_gateway: bool,
    is_wired_or_wifi: bool,
    is_virtual: bool,
    metric: u32,
}

#[cfg(windows)]
type Adapter = windows_sys::Win32::NetworkManagement::IpHelper::IP_ADAPTER_ADDRESSES_LH;

#[cfg(windows)]
fn adapter_buffer(
    mut query: impl FnMut(*mut Adapter, &mut u32) -> u32,
) -> Option<Vec<std::mem::MaybeUninit<Adapter>>> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    let mut bytes = 16 * 1024u32;
    for _ in 0..3 {
        let count = (bytes as usize).div_ceil(std::mem::size_of::<Adapter>());
        let mut buf = Vec::new();
        buf.try_reserve_exact(count).ok()?;
        buf.resize_with(count, std::mem::MaybeUninit::<Adapter>::zeroed);
        match query(buf.as_mut_ptr().cast(), &mut bytes) {
            NO_ERROR => return Some(buf),
            ERROR_BUFFER_OVERFLOW if bytes > 0 => continue,
            _ => return None,
        }
    }
    None
}

#[cfg(windows)]
#[test]
fn adapter_query_requires_success() {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, NO_ERROR};
    let mut n = 0;
    assert!(adapter_buffer(|ptr, len| {
        assert!(ptr.is_aligned());
        n += 1;
        *len += 512;
        ERROR_BUFFER_OVERFLOW
    })
    .is_none());
    assert_eq!(n, 3);
    assert!(adapter_buffer(|_, _| ERROR_NO_DATA).is_none());
    assert!(adapter_buffer(|_, len| if *len == 16384 {
        *len += 1;
        ERROR_BUFFER_OVERFLOW
    } else {
        NO_ERROR
    })
    .is_some());
}

#[cfg(windows)]
fn enumerate_adapters() -> Vec<DetectedAdapter> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, IF_TYPE_ETHERNET_CSMACD,
        IF_TYPE_IEEE80211, IF_TYPE_PROP_VIRTUAL, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    unsafe fn pwstr_to_string(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }

    unsafe fn pstr_to_string(ptr: *const u8) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        Some(String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned())
    }

    // 仅成功时遍历系统填充的链表。缓冲区按 Adapter 对齐且在整个遍历期间不移动。
    let Some(buf) = adapter_buffer(|ptr, len| unsafe {
        GetAdaptersAddresses(
            u32::from(AF_INET),
            GAA_FLAG_INCLUDE_GATEWAYS,
            std::ptr::null(),
            ptr,
            len,
        )
    }) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !cur.is_null() {
        let adapter = unsafe { &*cur };
        if adapter.OperStatus == IfOperStatusUp {
            let friendly = unsafe { pwstr_to_string(adapter.FriendlyName) };
            let desc = unsafe { pwstr_to_string(adapter.Description) };
            let adapter_id = unsafe { pstr_to_string(adapter.AdapterName) };
            let if_index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };

            let mut ipv4: Option<Ipv4Addr> = None;
            let mut uni = adapter.FirstUnicastAddress;
            while !uni.is_null() {
                let u = unsafe { &*uni };
                let sa = u.Address.lpSockaddr;
                if !sa.is_null()
                    && u.Address.iSockaddrLength >= std::mem::size_of::<SOCKADDR_IN>() as i32
                    && unsafe { (*sa).sa_family } == AF_INET
                {
                    let sin = unsafe { &*(sa.cast::<SOCKADDR_IN>()) };
                    let addr = Ipv4Addr::from(u32::from_be(unsafe { sin.sin_addr.S_un.S_addr }));
                    if ipv4.is_none() || is_usable_physical_ipv4(addr) {
                        ipv4 = Some(addr);
                        if is_usable_physical_ipv4(addr) {
                            break;
                        }
                    }
                }
                uni = u.Next;
            }

            let is_virtual = adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK
                || adapter.IfType == IF_TYPE_TUNNEL
                || adapter.IfType == IF_TYPE_PROP_VIRTUAL
                || adapter.TunnelType != 0
                || is_virtual_interface_name(&friendly)
                || is_virtual_interface_name(&desc);

            out.push(DetectedAdapter {
                interface_name: if friendly.is_empty() { desc } else { friendly },
                adapter_id,
                ipv4,
                if_index: (if_index != 0).then_some(if_index),
                has_gateway: !adapter.FirstGatewayAddress.is_null(),
                is_wired_or_wifi: matches!(
                    adapter.IfType,
                    IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211
                ),
                is_virtual,
                metric: adapter.Ipv4Metric,
            });
        }
        cur = adapter.Next;
    }
    out
}

/// 解析 `/proc/net/route` 文本中的默认网关路由 `(interface_name, gateway_ipv4, metric)`。
pub fn parse_linux_proc_route(text: &str) -> Vec<(String, Ipv4Addr, u32)> {
    let mut routes = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 8 {
            continue;
        }
        let iface = cols[0];
        let dest = cols[1];
        let gw_hex = cols[2];
        let flags = u32::from_str_radix(cols[3], 16).unwrap_or(0);
        let metric = cols[6].parse::<u32>().unwrap_or(u32::MAX);
        // RTF_UP (0x1) | RTF_GATEWAY (0x2) 且 Destination == 0.0.0.0
        if dest != "00000000" || (flags & 0x3) != 0x3 {
            continue;
        }
        if let Ok(raw) = u32::from_str_radix(gw_hex, 16) {
            // /proc/net/route 以主机序十六进制输出网络序 IPv4 数值，按本机字节序取 4 字节即还原网络序 IP
            let gw = Ipv4Addr::from(raw.to_ne_bytes());
            routes.push((iface.to_string(), gw, metric));
        }
    }
    routes
}

#[cfg(target_os = "linux")]
fn enumerate_adapters() -> Vec<DetectedAdapter> {
    let Ok(route_text) = std::fs::read_to_string("/proc/net/route") else {
        return Vec::new();
    };
    let mut routes = parse_linux_proc_route(&route_text);
    routes.sort_by_key(|(_, _, metric)| *metric);
    routes
        .into_iter()
        .map(|(iface, gw, metric)| {
            let is_virtual = is_virtual_interface_name(&iface);
            let ipv4 = probe_local_ip_for_gateway(gw, Some(&iface));
            DetectedAdapter {
                interface_name: iface,
                adapter_id: None,
                ipv4,
                if_index: None,
                has_gateway: true,
                is_wired_or_wifi: !is_virtual,
                is_virtual,
                metric,
            }
        })
        .collect()
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn enumerate_adapters() -> Vec<DetectedAdapter> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn probe_local_ip_for_gateway(gw: Ipv4Addr, iface: Option<&str>) -> Option<Ipv4Addr> {
    use std::net::{IpAddr, UdpSocket};
    let sock = Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .ok()?;
    if let Some(name) = iface.filter(|s| !s.is_empty()) {
        let _ = sock.bind_device(Some(name.as_bytes()));
    }
    sock.bind(&SockAddr::from(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)))
        .ok()?;
    let udp: UdpSocket = sock.into();
    udp.connect((gw, 53)).ok()?;
    match udp.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_cfg as config;
    use serde_json::json;

    #[test]
    fn process_rules_require_effective_order_and_exact_identity() {
        let exe = Path::new("/one/core");
        let allow = json!({"type":"ProcessName","payload":"core","proxy":"DIRECT"});
        let other = json!({"type":"PROCESS-NAME","payload":"cli","proxy":"DIRECT"});
        let block = json!({"type":"Match","proxy":"Proxy"});
        assert!(has_direct_process_rule(
            &[other, allow.clone(), block.clone()],
            exe
        ));
        assert!(!has_direct_process_rule(&[block, allow.clone()], exe));
        assert!(!has_direct_process_rule(
            &[
                json!({"type":"ProcessName","payload":"core","proxy":"Proxy"}),
                allow
            ],
            exe
        ));
        for (kind, path, ok) in [
            ("ProcessPath", "/one/core", true),
            ("PROCESS-PATH", "/two/core", false),
            ("ProcessName", "/one/core", false),
            ("ProcessNameRegex", "core", false),
        ] {
            assert_eq!(
                has_direct_process_rule(
                    &[json!({"type":kind,"payload":path,"proxy":"DIRECT"})],
                    exe
                ),
                ok
            );
        }
    }

    #[test]
    fn alias_tracks_same_size_replacement() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("core");
        let mut data = config::defaults();
        data["clash"]["exe"] = json!(src);
        let cfg = Config {
            data,
            source: None,
            root: root.path().into(),
            settings: cnodes_domain::schema::Settings::default(),
        };
        std::fs::write(&src, b"old").unwrap();
        stage_distinct_core_binary(&cfg).unwrap();
        std::fs::remove_file(&src).unwrap();
        std::fs::write(&src, b"new").unwrap();
        assert_eq!(
            std::fs::read(stage_distinct_core_binary(&cfg).unwrap()).unwrap(),
            b"new"
        );
    }

    #[test]
    fn virtual_interface_and_ip_filters_exclude_tun_and_fake_ip() {
        for name in [
            "Meta",
            "Clash",
            "mihomo-tun",
            "Wintun Userspace Tunnel",
            "utun3",
            "tun0",
            "vEthernet (Default Switch)",
            "Tailscale",
            "docker0",
        ] {
            assert!(is_virtual_interface_name(name), "{name} 应被识别为虚拟网卡");
        }
        for phys in ["以太网", "WLAN", "Ethernet 2", "eth0", "enp3s0", "wlp2s0"] {
            assert!(
                !is_virtual_interface_name(phys),
                "{phys} 不应被误判为虚拟网卡"
            );
        }

        assert!(!is_usable_physical_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_usable_physical_ipv4(Ipv4Addr::new(0, 0, 0, 0)));
        assert!(!is_usable_physical_ipv4(Ipv4Addr::new(169, 254, 10, 2)));
        assert!(!is_usable_physical_ipv4(Ipv4Addr::new(198, 18, 0, 1)));
        assert!(!is_usable_physical_ipv4(Ipv4Addr::new(198, 19, 255, 254)));
        assert!(!is_usable_physical_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_usable_physical_ipv4(Ipv4Addr::new(192, 168, 1, 50)));
        assert!(is_usable_physical_ipv4(Ipv4Addr::new(10, 0, 0, 8)));
    }

    #[test]
    fn linux_proc_route_parser_picks_lowest_metric_physical_gateway() {
        let sample = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
tun0\t00000000\t00000000\t0001\t0\t0\t0\t00000000\t0\t0\t0
eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0
wlan0\t00000000\t0102A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
eth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0
";
        let mut routes = parse_linux_proc_route(sample);
        routes.sort_by_key(|(_, _, m)| *m);
        assert_eq!(routes.len(), 2);
        assert_eq!(routes[0].0, "eth0");
        assert_eq!(routes[0].1, Ipv4Addr::new(192, 168, 1, 1));
        assert_eq!(routes[1].0, "wlan0");
        assert_eq!(routes[1].1, Ipv4Addr::new(192, 168, 2, 1));
    }

    #[test]
    fn bind_socket_v4_skips_loopback_and_binds_local_loopback_ip() {
        let sock = Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )
        .unwrap();
        let bind = OutboundBind {
            interface_name: "MockNIC".to_string(),
            ipv4: Some(Ipv4Addr::new(192, 168, 1, 2)),
            if_index: Some(999999),
        };
        bind_socket_v4(&sock, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 80), &bind)
            .expect("回环目标必须豁免出站绑卡");
    }

    #[test]
    fn explicit_bind_interface_and_ip_short_circuits_probe() {
        let mut data = config::defaults();
        data["network"]["bind_interface"] = json!("WLAN");
        data["network"]["bind_ip"] = json!("192.168.50.10");
        let cfg = Config {
            data,
            source: None,
            root: PathBuf::from("."),
            settings: cnodes_domain::schema::Settings::default(),
        };
        let bind = resolve_outbound_bind(&cfg).unwrap();
        assert_eq!(bind.interface_name, "WLAN");
        assert_eq!(bind.ipv4, Some(Ipv4Addr::new(192, 168, 50, 10)));
    }

    #[test]
    fn stage_distinct_core_binary_resolves_bare_path_command() {
        let root = tempfile::tempdir().unwrap();
        let mut data = config::defaults();
        data["clash"]["exe"] = json!(if cfg!(windows) { "cmd" } else { "sh" });
        let cfg = Config {
            data,
            source: None,
            root: root.path().into(),
            settings: cnodes_domain::schema::Settings::default(),
        };
        let alias = stage_distinct_core_binary(&cfg).unwrap();
        assert!(alias.is_file());
        assert!(alias.starts_with(root.path().join("coretest")));
    }

    #[cfg(unix)]
    #[test]
    fn stage_distinct_core_binary_canonicalizes_relative_symlink() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = tempfile::tempdir().unwrap();
        let real_dir = root.path().join("cellar/bin");
        let link_dir = root.path().join("local/bin");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&link_dir).unwrap();
        let real_bin = real_dir.join("mihomo");
        std::fs::write(&real_bin, b"#!/bin/sh\necho ok\n").unwrap();
        std::fs::set_permissions(&real_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let rel_link = link_dir.join("mihomo");
        symlink("../../cellar/bin/mihomo", &rel_link).unwrap();

        let mut data = config::defaults();
        data["clash"]["exe"] = json!(rel_link.to_string_lossy().to_string());
        let cfg = Config {
            data,
            source: None,
            root: root.path().into(),
            settings: cnodes_domain::schema::Settings::default(),
        };
        let alias = stage_distinct_core_binary(&cfg).unwrap();
        assert!(
            !alias.symlink_metadata().unwrap().file_type().is_symlink(),
            "阶段产物不应是悬空相对软链"
        );
        assert_eq!(std::fs::read(&alias).unwrap(), b"#!/bin/sh\necho ok\n");
    }
}
