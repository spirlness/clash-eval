//! 网络与 Clash 控制面：TUN 开关、控制探测、TCP 探测、HTTP 抓取。
//!
//! 所有对控制器的请求都必须**直连**（绕过系统代理），与 Python `net.DIRECT`
//! 打开器一致；抓取订阅源时按 `network.fetch_proxy_first` 决定先代理还是先直连。

use std::io::{self, Read, Write};
use std::net::{SocketAddr, SocketAddrV4, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use reqwest::blocking::{Client, ClientBuilder, Response};
use reqwest::{Method, Proxy};
use serde_json::{json, Value};

use crate::types::{Config, Node};
use crate::util;

/// 订阅源下载使用的 User-Agent（与 Python `net.UA` 一致）。
const UA: &str = "clash-eval/1.0";

/// 控制器请求的默认超时（Python `api` 的默认参数）。
const DEFAULT_API_TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) fn controller_endpoint(cfg: &Config) -> String {
    let base = cfg.get_str("clash.controller", "http://127.0.0.1:9097");
    base.trim_end_matches('/').to_string()
}

/// 直连客户端：显式禁用系统/环境代理，与 Python `net.DIRECT` 对齐。
fn direct_builder() -> ClientBuilder {
    Client::builder().no_proxy()
}

/// 调用 Clash 控制器 API，返回响应文本。
pub fn api(
    cfg: &Config,
    path: &str,
    method: &str,
    body: Option<&Value>,
    timeout: Option<Duration>,
) -> Result<String> {
    static CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
    if CLIENT.get().is_none() {
        let _ = CLIENT.set(direct_builder().build()?);
    }
    let client = CLIENT.get().expect("已初始化");
    let mut request = client
        .request(
            Method::from_bytes(method.as_bytes())?,
            format!("{}{path}", controller_endpoint(cfg)),
        )
        .timeout(timeout.unwrap_or(DEFAULT_API_TIMEOUT))
        .header(
            "Authorization",
            format!("Bearer {}", cfg.get_str("clash.secret", "")),
        );
    if let Some(body) = body {
        request = request
            .header("Content-Type", "application/json")
            .body(serde_json::to_vec(body)?);
    }
    let response = request.send()?.error_for_status()?;
    Ok(response.text()?)
}

/// 读取 TUN 当前状态；控制器不可达或响应异常时返回 `None`。
pub fn tun_state(cfg: &Config) -> Option<bool> {
    let text = api(cfg, "/configs", "GET", None, Some(Duration::from_secs(5))).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    let object = parsed.as_object()?;
    let enable = match object.get("tun") {
        None | Some(Value::Null) => false,
        Some(Value::Object(tun)) => tun.get("enable").map(util::truthy).unwrap_or(false),
        // Python: `(tun or {}).get(...)`；falsy 非 dict 被 `or {}` 吞掉，
        // truthy 非 dict 则在 `.get` 上抛异常，等价于 None。
        Some(other) => {
            if util::truthy(other) {
                return None;
            }
            false
        }
    };
    Some(enable)
}

/// 设置 TUN 开关。
pub fn set_tun(cfg: &Config, enable: bool) -> Result<bool> {
    let body = json!({"tun": {"enable": enable}});
    api(
        cfg,
        "/configs",
        "PATCH",
        Some(&body),
        Some(Duration::from_secs(10)),
    )?;
    Ok(enable)
}

/// 按读到的原状态恢复 TUN；失败只记日志。
pub fn restore_tun(cfg: &Config, state: Option<bool>) {
    let Some(state) = state else {
        return;
    };
    match set_tun(cfg, state) {
        Ok(_) => util::log(format!("TUN 已恢复为 {}", if state { "开" } else { "关" })),
        Err(err) => util::log(format!("!! TUN 恢复失败（请手动检查）：{err}")),
    }
}

/// 拆分 `host:port`（从右侧找冒号，和 Python `rsplit(":", 1)` 一致）。
fn split_host_port(target: &str) -> Option<(&str, u16)> {
    let (host, port) = target.rsplit_once(':')?;
    if host.is_empty() {
        return None;
    }
    Some((host, port.parse::<u16>().ok()?))
}

fn non_zero(timeout: Duration) -> Duration {
    // `TcpStream::connect_timeout` 不接受零时长。
    timeout.max(Duration::from_millis(1))
}

/// 控制探测：连接目标并返回耗时（毫秒，失败也返回耗时）。
pub fn control_probe(target: &str, timeout: Duration) -> f64 {
    let start = Instant::now();
    if let Some((host, port)) = split_host_port(target) {
        if let Ok(mut addresses) = (host, port).to_socket_addrs() {
            // Python 默认 socket 是 AF_INET，只会尝试解析出的 IPv4 地址。
            if let Some(address) = addresses.find(|addr| addr.is_ipv4()) {
                let _ = TcpStream::connect_timeout(&address, non_zero(timeout));
            }
        }
    }
    start.elapsed().as_secs_f64() * 1000.0
}

/// TCP 探测：解析 IPv4，连接两次取最小延迟；全部失败返回 `None`。
/// 返回 `(ip, best_ms)`。
pub fn tcp_probe(node: &Node, timeout: Duration) -> Option<(String, i64)> {
    tcp_probe_timed(node, timeout, &DnsCache::default()).connected
}

pub(crate) struct TcpProbe {
    pub connected: Option<(String, i64)>,
    pub resolve_time: Duration,
    pub connect_time: Duration,
}

pub(crate) type DnsCache = std::sync::Mutex<std::collections::HashMap<String, std::net::Ipv4Addr>>;
pub(crate) fn tcp_probe_timed(node: &Node, timeout: Duration, dns: &DnsCache) -> TcpProbe {
    let started = Instant::now();
    let target = resolve_tcp_target(node, dns);
    let resolve_time = started.elapsed();
    let started = Instant::now();
    let connected = target.and_then(|target| connect_twice(target, timeout));
    TcpProbe {
        connected,
        resolve_time,
        connect_time: started.elapsed(),
    }
}

fn resolve_tcp_target(node: &Node, dns: &DnsCache) -> Option<SocketAddrV4> {
    let host = node
        .get("server")
        .map(util::value_string)
        .unwrap_or_default();
    let port = u16::try_from(node.get("port").and_then(util::value_i64)?).ok()?;
    if host.is_empty() {
        return None;
    }
    if let Ok(ip) = host.parse() {
        return Some(SocketAddrV4::new(ip, port));
    }
    if let Some(ip) = dns.lock().ok()?.get(&host) {
        return Some(SocketAddrV4::new(*ip, port));
    }
    let ip = (host.as_str(), port)
        .to_socket_addrs()
        .ok()?
        .find_map(|address| match address {
            SocketAddr::V4(v4) => Some(*v4.ip()),
            SocketAddr::V6(_) => None,
        })?;
    dns.lock().ok()?.insert(host, ip);
    Some(SocketAddrV4::new(ip, port))
}

fn connect_twice(target: SocketAddrV4, timeout: Duration) -> Option<(String, i64)> {
    let timeout = non_zero(timeout);
    let mut best: Option<i64> = None;
    for _ in 0..2 {
        let start = Instant::now();
        if TcpStream::connect_timeout(&SocketAddr::V4(target), timeout).is_ok() {
            // Python 用 `int()` 截断毫秒。
            let ms = (start.elapsed().as_secs_f64() * 1000.0) as i64;
            best = Some(best.map_or(ms, |current| current.min(ms)));
        }
    }
    best.map(|ms| (target.ip().to_string(), ms))
}

/// 抓取 URL：按配置决定先走本机代理还是先直连，全部失败返回错误。
pub fn fetch(url: &str, cfg: &Config, timeout: Option<Duration>) -> Result<Vec<u8>> {
    let limit = download_limit(cfg)?;
    fetch_into(url, cfg, timeout, limit, || Ok(Vec::new())).map(|(bytes, _)| bytes)
}

pub(crate) fn size_limit(cfg: &Config, key: &str, default: u64) -> Result<u64> {
    match cfg.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|limit| *limit > 0)
            .with_context(|| format!("{key} 必须是大于 0 的整数字节数")),
    }
}

pub(crate) fn download_limit(cfg: &Config) -> Result<u64> {
    size_limit(cfg, "fetch.max_download_bytes", 8 * 1024 * 1024)
}

pub(crate) fn fetch_file(
    url: &str,
    cfg: &Config,
    directory: &Path,
    limit: u64,
) -> Result<(tempfile::NamedTempFile, u64)> {
    fetch_into(url, cfg, None, limit, || {
        tempfile::NamedTempFile::new_in(directory)
    })
}

fn fetch_into<W: Write>(
    url: &str,
    cfg: &Config,
    timeout: Option<Duration>,
    limit: u64,
    mut sink: impl FnMut() -> io::Result<W>,
) -> Result<(W, u64)> {
    let timeout = match timeout {
        Some(value) if !value.is_zero() => value,
        _ => {
            // Python: `timeout or int(cfg.get("fetch.timeout", 30))`
            Duration::from_secs(cfg.get_i64("fetch.timeout", 30).max(0) as u64)
        }
    };
    let proxy = cfg
        .get("network.proxy")
        .filter(|value| util::truthy(value))
        .map(util::value_string);
    let proxy_first = cfg.get_bool("network.fetch_proxy_first", true);
    // 与 Python 一致：没有代理时两种顺序都退化成（可能重复的）直连尝试。
    let order: Vec<Option<String>> = if proxy_first && proxy.is_some() {
        vec![proxy.clone(), None]
    } else {
        vec![None, proxy.clone()]
    };

    let mut errors = Vec::new();
    for entry in order {
        let label = if entry.is_some() { "proxy" } else { "direct" };
        let mut response = match fetch_response(url, entry.as_deref(), timeout) {
            Ok(response) => response,
            Err(error) => {
                errors.push(format!("{label}:{}", failure_kind(&error)));
                continue;
            }
        };
        if response
            .content_length()
            .is_some_and(|length| length > limit)
        {
            bail!("下载响应超过 {limit} 字节（Content-Length）");
        }
        let mut output = sink().context("创建下载临时文件失败")?;
        match copy_limited(&mut response, &mut output, limit) {
            Ok(bytes) => return Ok((output, bytes)),
            Err(CopyError::Limit) => bail!("下载响应超过 {limit} 字节"),
            Err(CopyError::Write(err)) => return Err(err).context("写入下载临时文件失败"),
            Err(CopyError::Read(err)) => {
                let reason = err
                    .get_ref()
                    .and_then(|source| source.downcast_ref::<reqwest::Error>())
                    .map(failure_kind)
                    .unwrap_or_else(|| "读响应体失败".into());
                errors.push(format!("{label}:{reason}"));
            }
        }
    }
    Err(anyhow!(errors.join(" / ")))
}

fn failure_kind(error: &reqwest::Error) -> String {
    // URLs may include private tokens. Keep diagnostics limited to the error category.
    if let Some(status) = error.status() {
        format!("HTTP {}", status.as_u16())
    } else if error.is_timeout() {
        "超时".into()
    } else if error.is_connect() {
        "连接失败".into()
    } else if error.is_builder() {
        "请求或代理配置无效".into()
    } else {
        "HTTP 传输失败".into()
    }
}

fn fetch_response(url: &str, proxy: Option<&str>, timeout: Duration) -> reqwest::Result<Response> {
    let builder = match proxy {
        // `.proxy()` 会自动关闭系统代理；显式代理优先且不叠加环境代理。
        Some(proxy) => Client::builder().proxy(Proxy::all(proxy)?),
        None => direct_builder(),
    };
    // 关闭自动 gzip：Python 的 fetch 返回服务器原始字节，由 sources 判断 magic。
    let client = builder.gzip(false).timeout(timeout).build()?;
    client
        .get(url)
        .header("User-Agent", UA)
        .header("Accept", "*/*")
        .send()?
        .error_for_status()
}

pub(crate) enum CopyError {
    Read(io::Error),
    Write(io::Error),
    Limit,
}

/// Stream up to the cap and check one extra byte to distinguish an exact fit from overflow.
pub(crate) fn copy_limited(
    reader: &mut impl Read,
    writer: &mut impl Write,
    limit: u64,
) -> std::result::Result<u64, CopyError> {
    let mut buffer = [0; 8192];
    let mut bytes = 0;
    loop {
        let remaining = limit - bytes;
        let chunk = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
        let size = match reader.read(&mut buffer[..chunk]) {
            Ok(0) => return Ok(bytes),
            Ok(size) => size,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(CopyError::Read(err)),
        };
        if size as u64 > remaining {
            return Err(CopyError::Limit);
        }
        writer
            .write_all(&buffer[..size])
            .map_err(CopyError::Write)?;
        bytes += size as u64;
    }
}
