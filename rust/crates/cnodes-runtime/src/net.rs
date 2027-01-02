//! 网络与 Clash 控制面：TUN 开关、控制探测、TCP 探测、HTTP 抓取。
//!
//! 所有对控制器的请求都必须**直连**（绕过系统代理），与 Python `net.DIRECT`
//! 打开器一致；抓取订阅源时按 `network.fetch_proxy_first` 决定先代理还是先直连。

use std::io::{self, Read, Write};
use std::net::{SocketAddr, SocketAddrV4, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use reqwest::blocking::{Client, ClientBuilder, Response};
use reqwest::{Method, Proxy};
use serde_json::{json, Value};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use crate::util;
use cnodes_domain::types::{Config, Node};

/// 订阅源下载使用的 User-Agent（与 Python `net.UA` 一致）。
const UA: &str = "clash-eval/1.0";

/// 控制器请求的默认超时（Python `api` 的默认参数）。
const DEFAULT_API_TIMEOUT: Duration = Duration::from_secs(20);

pub fn controller_endpoint(cfg: &Config) -> String {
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
    Ok(controller_request(cfg, path, method, body, timeout)?
        .error_for_status()?
        .text()?)
}
pub fn controller_request(
    cfg: &Config,
    path: &str,
    method: &str,
    body: Option<&Value>,
    timeout: Option<Duration>,
) -> Result<Response> {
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
    Ok(request.send()?)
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

fn connect_stream_v4(
    addr: SocketAddrV4,
    timeout: Duration,
    bind: Option<&crate::bypass::OutboundBind>,
) -> io::Result<TcpStream> {
    let timeout = non_zero(timeout);
    let Some(bind) = bind else {
        return TcpStream::connect_timeout(&SocketAddr::V4(addr), timeout);
    };
    let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    crate::bypass::bind_socket_v4(&sock, addr, bind)?;
    sock.connect_timeout(&SockAddr::from(SocketAddr::V4(addr)), timeout)?;
    Ok(TcpStream::from(sock))
}

/// 控制探测：连接目标并返回耗时（毫秒，失败也返回耗时），自动应用当前活跃出站网卡绑定。
pub fn control_probe(target: &str, timeout: Duration) -> f64 {
    let bind = crate::bypass::active_outbound();
    control_probe_with_bind(target, timeout, bind.as_ref())
}

/// 带显式出站绑定信息的控制探测。
pub fn control_probe_with_bind(
    target: &str,
    timeout: Duration,
    bind: Option<&crate::bypass::OutboundBind>,
) -> f64 {
    let start = Instant::now();
    if let Some((host, port)) = split_host_port(target) {
        if let Ok(mut addresses) = (host, port).to_socket_addrs() {
            // 默认仅尝试解析出的首个 IPv4 地址。
            if let Some(SocketAddr::V4(v4)) = addresses.find(|addr| addr.is_ipv4()) {
                let _ = connect_stream_v4(v4, timeout, bind);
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

pub struct TcpProbe {
    pub connected: Option<(String, i64)>,
    pub resolve_time: Duration,
    pub connect_time: Duration,
}

pub type DnsCache = std::sync::Mutex<std::collections::HashMap<String, Option<std::net::Ipv4Addr>>>;
pub fn tcp_probe_timed(node: &Node, timeout: Duration, dns: &DnsCache) -> TcpProbe {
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

pub fn effective_tcp_workers(workers: usize, count: usize) -> usize {
    let cap = if cfg!(windows) { 384 } else { 1024 };
    workers.clamp(1, cap).min(count)
}
#[test]
fn tcp_budget_honors_user_limit() {
    assert_eq!(effective_tcp_workers(1, 400), 1);
    assert_eq!(effective_tcp_workers(64, 30), 30);
    assert_eq!(
        effective_tcp_workers(1024, 1024),
        if cfg!(windows) { 384 } else { 1024 }
    );
}

// 第二次只取更小值，超过首轮用时后已不可能改善结果。保留计时精度余量。
fn repeat_timeout(timeout: Duration, first_ms: i64) -> Duration {
    timeout.min(Duration::from_millis(
        (first_ms.max(0) as u64).saturating_add(100).max(500),
    ))
}

#[test]
fn repeat_budget_never_cuts_a_possible_improvement() {
    let timeout = Duration::from_millis(2200);
    for ms in 0..=2200 {
        let repeat = repeat_timeout(timeout, ms);
        assert!(repeat <= timeout && repeat >= Duration::from_millis(ms as u64));
    }
    assert_eq!(repeat_timeout(timeout, 80), Duration::from_millis(500));
    assert_eq!(repeat_timeout(timeout, 1700), Duration::from_millis(1800));
}

/// 批量并发 TCP 探活：纯 IP 优先零等待直发，同域名去重解析，按原始下标回填结果。
pub fn tcp_probe_batch<'a>(
    todo: &[(&'a str, &Node)],
    timeout: Duration,
    dns: &DnsCache,
    workers: usize,
    on_done: &(impl Fn() + Sync),
    cancelled: &(impl Fn() -> bool + Sync),
) -> Vec<(&'a str, TcpProbe)> {
    tcp_probe_batch_with_fake_dns(todo, timeout, dns, workers, false, on_done, cancelled).0
}

/// 批量并发 TCP 探活，可选在解析或命中缓存到 TUN Fake-IP（`198.18.0.0/15`）时立即中止。
/// 返回 `(探活结果, 是否检测到 Fake-IP)`。
pub fn tcp_probe_batch_with_fake_dns<'a>(
    todo: &[(&'a str, &Node)],
    timeout: Duration,
    dns: &DnsCache,
    workers: usize,
    abort_on_fake_ip: bool,
    on_done: &(impl Fn() + Sync),
    cancelled: &(impl Fn() -> bool + Sync),
) -> (Vec<(&'a str, TcpProbe)>, bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    if todo.is_empty() {
        return (Vec::new(), false);
    }
    let outbound = crate::bypass::active_outbound();
    let fake_ip_found = AtomicBool::new(false);
    let should_stop = || cancelled() || (abort_on_fake_ip && fake_ip_found.load(Ordering::Relaxed));
    let (resolved, connected) = std::thread::scope(|scope| {
        // 先直发纯 IPv4 与缓存命中端点，再按唯一域名并行查询 DNS，避免慢域名阻塞早期连接预算。
        let (tx, rx) = std::sync::mpsc::channel();
        let fake_ip_ref = &fake_ip_found;
        let stop_ref = &should_stop;
        let resolver = scope.spawn(move || {
            let mut resolve_times = vec![Duration::ZERO; todo.len()];
            let mut pending_hosts: std::collections::HashMap<String, Vec<(usize, u16)>> =
                std::collections::HashMap::new();
            let mut uncached_domains: Vec<(usize, String, u16)> = Vec::new();

            for (idx, (_, node)) in todo.iter().enumerate() {
                if stop_ref() {
                    break;
                }
                let host = node
                    .get("server")
                    .map(util::value_string)
                    .unwrap_or_default();
                let port = node
                    .get("port")
                    .and_then(util::value_i64)
                    .and_then(|p| u16::try_from(p).ok());
                let (Some(port), false) = (port, host.is_empty()) else {
                    on_done();
                    continue;
                };
                if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
                    if cnodes_domain::parsing::public_endpoint(ip.into()) && port != 0 {
                        let _ = tx.send((idx, SocketAddrV4::new(ip, port)));
                    } else {
                        on_done();
                    }
                } else {
                    uncached_domains.push((idx, host, port));
                }
            }

            if !uncached_domains.is_empty() && !stop_ref() {
                let cache = dns.lock().ok();
                for (idx, host, port) in uncached_domains {
                    if stop_ref() {
                        break;
                    }
                    if let Some(cached) = cache.as_ref().and_then(|map| map.get(&host)) {
                        match cached {
                            Some(ip) if is_fake_ip(*ip) => {
                                fake_ip_ref.store(true, Ordering::Relaxed);
                                if abort_on_fake_ip {
                                    break;
                                }
                                on_done();
                            }
                            Some(ip)
                                if cnodes_domain::parsing::public_endpoint((*ip).into())
                                    && port != 0 =>
                            {
                                let _ = tx.send((idx, SocketAddrV4::new(*ip, port)));
                            }
                            _ => on_done(),
                        }
                    } else {
                        pending_hosts.entry(host).or_default().push((idx, port));
                    }
                }
            }

            if !pending_hosts.is_empty() && !stop_ref() {
                let unique: Vec<(String, Vec<(usize, u16)>)> = pending_hosts.into_iter().collect();
                let resolve_threads = workers.clamp(1, 128).min(unique.len());
                let resolve_one = |(host, ports): &(String, Vec<(usize, u16)>)| {
                    if stop_ref() {
                        return Vec::new();
                    }
                    let started = Instant::now();
                    let first_port = ports[0].1;
                    let ip = (host.as_str(), first_port).to_socket_addrs().ok().and_then(
                        |mut addresses| {
                            addresses.find_map(|address| match address {
                                SocketAddr::V4(v4) => Some(*v4.ip()),
                                SocketAddr::V6(_) => None,
                            })
                        },
                    );
                    let elapsed = started.elapsed();
                    // 同一域名的并发查询以首先写入的结果为准。
                    let resolved_ip = dns
                        .lock()
                        .ok()
                        .map(|mut map| *map.entry(host.clone()).or_insert(ip))
                        .unwrap_or(ip);
                    let mut timings = Vec::with_capacity(ports.len());
                    if resolved_ip.is_some_and(is_fake_ip) {
                        fake_ip_ref.store(true, Ordering::Relaxed);
                        if abort_on_fake_ip {
                            return timings;
                        }
                    }
                    for (pos, &(idx, port)) in ports.iter().enumerate() {
                        if stop_ref() {
                            break;
                        }
                        let valid = resolved_ip.filter(|addr| {
                            cnodes_domain::parsing::public_endpoint((*addr).into()) && port != 0
                        });
                        if let Some(addr) = valid {
                            let _ = tx.send((idx, SocketAddrV4::new(addr, port)));
                        } else {
                            on_done();
                        }
                        timings.push((idx, if pos == 0 { elapsed } else { Duration::ZERO }));
                    }
                    timings
                };
                let all_timings: Vec<Vec<(usize, Duration)>> = match rayon::ThreadPoolBuilder::new()
                    .num_threads(resolve_threads)
                    .build()
                {
                    Ok(pool) => pool.install(|| unique.par_iter().map(resolve_one).collect()),
                    Err(_) => unique.iter().map(resolve_one).collect(),
                };
                for group in all_timings {
                    for (idx, elapsed) in group {
                        resolve_times[idx] = elapsed;
                    }
                }
            }

            resolve_times
        });
        let connections = connect_batch(
            todo.len(),
            rx,
            non_zero(timeout),
            workers,
            outbound.as_ref(),
            on_done,
            stop_ref,
        );
        (resolver.join().expect("TCP 解析线程异常"), connections)
    });
    let results = todo
        .iter()
        .zip(resolved)
        .zip(connected)
        .map(|(((key, _), resolve_time), (conn, connect_time))| {
            (
                *key,
                TcpProbe {
                    connected: conn,
                    resolve_time,
                    connect_time,
                },
            )
        })
        .collect();
    (results, fake_ip_found.load(Ordering::Relaxed))
}

#[cfg(windows)]
fn connect_batch(
    count: usize,
    ready_targets: std::sync::mpsc::Receiver<(usize, SocketAddrV4)>,
    timeout: Duration,
    workers: usize,
    outbound: Option<&crate::bypass::OutboundBind>,
    on_done: &(impl Fn() + Sync),
    cancelled: &(impl Fn() -> bool + Sync),
) -> Vec<(Option<(String, i64)>, Duration)> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{WSAPoll, POLLERR, POLLOUT, WSAPOLLFD};

    enum StartOutcome {
        Pending(Socket),
        Immediate(i64),
        Failed,
    }

    struct Inflight {
        idx: usize,
        target: SocketAddrV4,
        socket: Socket,
        attempt: u8,
        first_ms: Option<i64>,
        attempt_started: Instant,
        total_started: Instant,
    }

    fn start_nonblocking(
        target: SocketAddrV4,
        outbound: Option<&crate::bypass::OutboundBind>,
    ) -> StartOutcome {
        let Ok(sock) = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)) else {
            return StartOutcome::Failed;
        };
        if let Some(bind) = outbound {
            if crate::bypass::bind_socket_v4(&sock, target, bind).is_err() {
                return StartOutcome::Failed;
            }
        }
        if sock.set_nonblocking(true).is_err() {
            return StartOutcome::Failed;
        }
        match sock.connect(&SockAddr::from(SocketAddr::V4(target))) {
            Ok(()) => StartOutcome::Immediate(0),
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || matches!(err.raw_os_error(), Some(10035 | 10036)) =>
            {
                StartOutcome::Pending(sock)
            }
            Err(_) => StartOutcome::Failed,
        }
    }

    // 确保 Winsock 已初始化。
    let _ = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP));

    let mut out: Vec<(Option<(String, i64)>, Duration)> = vec![(None, Duration::ZERO); count];
    let max_inflight = effective_tcp_workers(workers, count);
    let mut inflight: Vec<Inflight> = Vec::with_capacity(max_inflight);
    let mut fds = Vec::with_capacity(max_inflight);

    let finish = |out: &mut [(Option<(String, i64)>, Duration)],
                  idx: usize,
                  target: SocketAddrV4,
                  ms: Option<i64>,
                  total_started: Instant| {
        out[idx] = (
            ms.map(|v| (target.ip().to_string(), v)),
            total_started.elapsed(),
        );
        on_done();
    };

    loop {
        if cancelled() {
            break;
        }
        while inflight.len() < max_inflight {
            if cancelled() {
                break;
            }
            // Never wait for DNS while a socket has a live timeout.
            let next = if inflight.is_empty() {
                match ready_targets.recv_timeout(Duration::from_millis(25)) {
                    Ok(item) => Some(item),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if cancelled() {
                            break;
                        }
                        continue;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
                }
            } else {
                ready_targets.try_recv().ok()
            };
            let Some((idx, target)) = next else { break };
            let total_started = Instant::now();
            match start_nonblocking(target, outbound) {
                StartOutcome::Pending(socket) => inflight.push(Inflight {
                    idx,
                    target,
                    socket,
                    attempt: 1,
                    first_ms: None,
                    attempt_started: total_started,
                    total_started,
                }),
                StartOutcome::Immediate(ms) => {
                    let second_started = Instant::now();
                    match start_nonblocking(target, outbound) {
                        StartOutcome::Pending(socket) => inflight.push(Inflight {
                            idx,
                            target,
                            socket,
                            attempt: 2,
                            first_ms: Some(ms),
                            attempt_started: second_started,
                            total_started,
                        }),
                        StartOutcome::Immediate(ms2) => {
                            finish(&mut out, idx, target, Some(ms.min(ms2)), total_started);
                        }
                        StartOutcome::Failed => {
                            finish(&mut out, idx, target, Some(ms), total_started);
                        }
                    }
                }
                StartOutcome::Failed => finish(&mut out, idx, target, None, total_started),
            }
        }
        if cancelled() || inflight.is_empty() {
            break;
        }
        fds.clear();
        fds.extend(inflight.iter().map(|slot| WSAPOLLFD {
            fd: slot.socket.as_raw_socket() as usize,
            events: POLLOUT,
            revents: 0,
        }));
        let ready = unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, 25) };
        if cancelled() {
            break;
        }
        if ready < 0 {
            std::thread::sleep(Duration::from_millis(5));
        }

        for pos in (0..inflight.len()).rev() {
            if cancelled() {
                break;
            }
            let revents = if ready >= 0 { fds[pos].revents } else { 0 };
            let limit = inflight[pos]
                .first_ms
                .map_or(timeout, |ms| repeat_timeout(timeout, ms));
            let timed_out = inflight[pos].attempt_started.elapsed() >= limit;
            if revents == 0 && !timed_out {
                continue;
            }
            let succeeded = revents != 0
                && (revents & POLLOUT) != 0
                && (revents & POLLERR) == 0
                && matches!(inflight[pos].socket.take_error(), Ok(None));

            if succeeded {
                let ms = (inflight[pos].attempt_started.elapsed().as_secs_f64() * 1000.0) as i64;
                if inflight[pos].attempt == 1 {
                    let second_started = Instant::now();
                    let target = inflight[pos].target;
                    match start_nonblocking(target, outbound) {
                        StartOutcome::Pending(socket) => {
                            inflight[pos].socket = socket;
                            inflight[pos].attempt = 2;
                            inflight[pos].first_ms = Some(ms);
                            inflight[pos].attempt_started = second_started;
                        }
                        StartOutcome::Immediate(ms2) => {
                            let done = inflight.swap_remove(pos);
                            finish(
                                &mut out,
                                done.idx,
                                done.target,
                                Some(ms.min(ms2)),
                                done.total_started,
                            );
                        }
                        StartOutcome::Failed => {
                            let done = inflight.swap_remove(pos);
                            finish(
                                &mut out,
                                done.idx,
                                done.target,
                                Some(ms),
                                done.total_started,
                            );
                        }
                    }
                } else {
                    let done = inflight.swap_remove(pos);
                    let best = done.first_ms.map_or(ms, |first| first.min(ms));
                    finish(
                        &mut out,
                        done.idx,
                        done.target,
                        Some(best),
                        done.total_started,
                    );
                }
            } else {
                let done = inflight.swap_remove(pos);
                let result = if done.attempt == 1 {
                    None
                } else {
                    done.first_ms
                };
                finish(&mut out, done.idx, done.target, result, done.total_started);
            }
        }
    }

    out
}

#[cfg(not(windows))]
fn connect_batch(
    count: usize,
    ready_targets: std::sync::mpsc::Receiver<(usize, SocketAddrV4)>,
    timeout: Duration,
    workers: usize,
    outbound: Option<&crate::bypass::OutboundBind>,
    on_done: &(impl Fn() + Sync),
    cancelled: &(impl Fn() -> bool + Sync),
) -> Vec<(Option<(String, i64)>, Duration)> {
    use std::sync::Mutex;

    let out = Mutex::new(vec![(None, Duration::ZERO); count]);
    let rx = Mutex::new(ready_targets);
    let max_workers = effective_tcp_workers(workers, count).max(1);
    std::thread::scope(|scope| {
        for _ in 0..max_workers {
            let rx_ref = &rx;
            let out_ref = &out;
            scope.spawn(move || loop {
                if cancelled() {
                    break;
                }
                let next = {
                    let guard = rx_ref.lock().unwrap_or_else(|e| e.into_inner());
                    if cancelled() {
                        break;
                    }
                    guard.recv_timeout(Duration::from_millis(25))
                };
                let (idx, addr) = match next {
                    Ok(item) => item,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                };
                if cancelled() {
                    break;
                }
                let started = Instant::now();
                let res = connect_twice_with_bind(addr, timeout, outbound, cancelled);
                if cancelled() {
                    break;
                }
                out_ref.lock().unwrap_or_else(|e| e.into_inner())[idx] = (res, started.elapsed());
                on_done();
            });
        }
    });
    out.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// 判断 IPv4 地址是否落在 Clash TUN Fake-IP 网段（`198.18.0.0/15`）。
pub fn is_fake_ip(ip: std::net::Ipv4Addr) -> bool {
    matches!(ip.octets(), [198, 18 | 19, _, _])
}

/// 实际节点域名可能被系统 DNS 映射为 TUN Fake-IP，而数字控制目标不会。
pub fn has_fake_dns(nodes: &[&Node], dns: &DnsCache, workers: usize) -> Result<bool> {
    if nodes.is_empty() {
        return Ok(false);
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers.clamp(1, 128).min(nodes.len()))
        .build()?;
    Ok(pool.install(|| {
        nodes
            .par_iter()
            .any(|node| lookup_target(node, dns).is_some_and(|addr| is_fake_ip(*addr.ip())))
    }))
}

pub fn resolve_tcp_target(node: &Node, dns: &DnsCache) -> Option<SocketAddrV4> {
    lookup_target(node, dns).filter(|addr| {
        cnodes_domain::parsing::public_endpoint((*addr.ip()).into()) && addr.port() != 0
    })
}

// Fake-IP 检测需要原始解析结果，发起连接前必须通过上面的公网检查。
fn lookup_target(node: &Node, dns: &DnsCache) -> Option<SocketAddrV4> {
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
        return ip.map(|ip| SocketAddrV4::new(ip, port));
    }
    let ip = (host.as_str(), port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut addresses| {
            addresses.find_map(|address| match address {
                SocketAddr::V4(v4) => Some(*v4.ip()),
                SocketAddr::V6(_) => None,
            })
        });
    // 同一域名的并发查询以首先写入的结果为准。
    let cached = *dns.lock().ok()?.entry(host).or_insert(ip);
    cached.map(|ip| SocketAddrV4::new(ip, port))
}

fn connect_twice(target: SocketAddrV4, timeout: Duration) -> Option<(String, i64)> {
    let outbound = crate::bypass::active_outbound();
    connect_twice_with_bind(target, timeout, outbound.as_ref(), &|| false)
}

fn connect_twice_with_bind(
    target: SocketAddrV4,
    timeout: Duration,
    bind: Option<&crate::bypass::OutboundBind>,
    cancelled: &dyn Fn() -> bool,
) -> Option<(String, i64)> {
    let timeout = non_zero(timeout);
    // 首次失败直接短路，避免对不可达端口再等一次完整超时。
    let mut budget = timeout;
    connect_twice_with(|| {
        if cancelled() {
            return None;
        }
        let start = Instant::now();
        connect_stream_v4(target, budget, bind).ok()?;
        let ms = (start.elapsed().as_secs_f64() * 1000.0) as i64;
        budget = repeat_timeout(timeout, ms);
        Some(ms)
    })
    .map(|best| (target.ip().to_string(), best))
}

fn connect_twice_with(mut try_connect: impl FnMut() -> Option<i64>) -> Option<i64> {
    let first = try_connect()?;
    Some(match try_connect() {
        Some(second) => first.min(second),
        None => first,
    })
}

/// 抓取 URL：按配置决定先走本机代理还是先直连，全部失败返回错误。
pub fn fetch(url: &str, cfg: &Config, timeout: Option<Duration>) -> Result<Vec<u8>> {
    let limit = download_limit(cfg)?;
    FetchClients::new(cfg, timeout)
        .fetch_into(url, limit, || Ok(Vec::new()))
        .map(|(bytes, _)| bytes)
}

pub fn size_limit(cfg: &Config, key: &str, default: u64) -> Result<u64> {
    match cfg.get_value(key) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|limit| *limit > 0)
            .with_context(|| format!("{key} 必须是大于 0 的整数字节数")),
    }
}

pub fn download_limit(cfg: &Config) -> Result<u64> {
    size_limit(cfg, "fetch.max_download_bytes", 8 * 1024 * 1024)
}

fn fetch_timeout(cfg: &Config) -> Duration {
    Duration::try_from_secs_f64(cfg.get_f64("fetch.timeout", 15.0))
        .unwrap_or(Duration::from_secs(15))
        .max(Duration::from_nanos(1))
}

#[test]
fn fractional_fetch_timeout() {
    let mut cfg = Config::new(crate::runtime_cfg::defaults(), None, Default::default());
    assert_eq!(fetch_timeout(&cfg), Duration::from_secs(15));
    for (seconds, ms) in [(0.5, 500), (1.9, 1900), (15.0, 15000), (30.0, 30000)] {
        cfg.data["fetch"]["timeout"] = serde_json::json!(seconds);
        crate::runtime_cfg::validate(&cfg).unwrap();
        assert_eq!(fetch_timeout(&cfg), Duration::from_millis(ms));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FetchErrorKind {
    Http,
    Timeout,
    Connect,
    Decode,
    Limit,
    Other,
}

impl FetchErrorKind {
    const ALL: &[Self] = &[
        Self::Http,
        Self::Timeout,
        Self::Connect,
        Self::Decode,
        Self::Limit,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Timeout => "timeout",
            Self::Connect => "connect",
            Self::Decode => "decode",
            Self::Limit => "limit",
            Self::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|kind| kind.as_str() == s)
    }

    fn priority(self) -> u8 {
        match self {
            Self::Http => 5,
            Self::Timeout => 4,
            Self::Connect => 3,
            Self::Decode => 2,
            Self::Limit => 1,
            Self::Other => 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FetchError {
    pub message: String,
    pub kind: FetchErrorKind,
    pub both_unreachable: bool,
}

impl FetchError {
    pub fn new(kind: FetchErrorKind, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind,
            both_unreachable: false,
        }
    }

    pub fn with_both_unreachable(mut self) -> Self {
        self.both_unreachable = true;
        self
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RouteLabel {
    Proxy,
    Direct,
    Total,
}

impl RouteLabel {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Proxy => "proxy",
            Self::Direct => "direct",
            Self::Total => "total",
        }
    }
}

#[derive(Debug, Clone)]
struct RouteFailure {
    label: RouteLabel,
    kind: FetchErrorKind,
    reason: String,
}

impl RouteFailure {
    fn new(label: RouteLabel, kind: FetchErrorKind, reason: impl Into<String>) -> Self {
        Self {
            label,
            kind,
            reason: reason.into(),
        }
    }

    fn format_message(&self) -> String {
        format!("{}:{}", self.label.as_str(), self.reason)
    }
}

type RouteClient = std::result::Result<Client, RouteFailure>;

pub struct FetchClients {
    total_timeout: Option<Duration>,
    timeout: Duration,
    order: Vec<(RouteLabel, RouteClient)>,
}

impl FetchClients {
    pub fn new(cfg: &Config, timeout: Option<Duration>) -> Self {
        let timeout = match timeout {
            Some(value) if !value.is_zero() => value,
            _ => fetch_timeout(cfg),
        };
        let proxy = cfg
            .get_value("network.proxy")
            .filter(util::truthy)
            .map(|v| util::value_string(&v));
        let proxy_first = cfg.get_bool("network.fetch_proxy_first", true);
        let direct = build_fetch_client(None, timeout)
            .map_err(|err| route_failure(RouteLabel::Direct, &err));
        let order = match (proxy_first, proxy) {
            (true, Some(p)) => {
                let proxied = build_fetch_client(Some(&p), timeout)
                    .map_err(|err| route_failure(RouteLabel::Proxy, &err));
                vec![(RouteLabel::Proxy, proxied), (RouteLabel::Direct, direct)]
            }
            (false, Some(p)) => {
                let proxied = build_fetch_client(Some(&p), timeout)
                    .map_err(|err| route_failure(RouteLabel::Proxy, &err));
                vec![(RouteLabel::Direct, direct), (RouteLabel::Proxy, proxied)]
            }
            // 与 Python 一致：没有代理时两种顺序都退化成（可能重复的）直连尝试。
            (_, None) => vec![
                (RouteLabel::Direct, direct.clone()),
                (RouteLabel::Direct, direct),
            ],
        };
        let ms = cfg.get_i64("fetch.total_timeout_ms", 0);
        let total_timeout = (ms > 0).then(|| Duration::from_millis(ms as u64));
        Self {
            timeout,
            order,
            total_timeout,
        }
    }

    pub fn fetch_file_until(
        &self,
        url: &str,
        directory: &Path,
        limit: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(tempfile::NamedTempFile, u64)> {
        self.fetch_into_with(url, limit, true, cancelled, || {
            tempfile::NamedTempFile::new_in(directory)
        })
    }

    pub fn fetch_into<W: Write>(
        &self,
        url: &str,
        limit: u64,
        sink: impl FnMut() -> io::Result<W>,
    ) -> Result<(W, u64)> {
        self.fetch_into_with(url, limit, false, &|| false, sink)
    }

    fn fetch_into_with<W: Write>(
        &self,
        url: &str,
        limit: u64,
        accept_gzip: bool,
        cancelled: &dyn Fn() -> bool,
        mut sink: impl FnMut() -> io::Result<W>,
    ) -> Result<(W, u64)> {
        let mut errors: Vec<RouteFailure> = Vec::new();
        let start = Instant::now();
        for &(label, ref client_result) in &self.order {
            if cancelled() {
                bail!("已中断");
            }
            let client = match client_result {
                Ok(client) => client,
                Err(failure) => {
                    errors.push(failure.clone());
                    continue;
                }
            };
            let budget = self.total_timeout.map_or(self.timeout, |total| {
                total.saturating_sub(start.elapsed()).min(self.timeout)
            });
            if budget.is_zero() {
                errors.push(RouteFailure::new(
                    RouteLabel::Total,
                    FetchErrorKind::Timeout,
                    "超时",
                ));
                break;
            }
            let deadline = Instant::now() + budget;
            let mut response = match fetch_with_client(client, url, budget, accept_gzip) {
                Ok(response) => response,
                Err(error) => {
                    if cancelled() {
                        bail!("已中断");
                    }
                    let terminal_redirect = error.is_redirect();
                    let terminal_not_found = label == RouteLabel::Proxy
                        && matches!(
                            error.status(),
                            Some(reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE)
                        );
                    errors.push(route_failure(label, &error));
                    if terminal_redirect || terminal_not_found {
                        break;
                    }
                    continue;
                }
            };
            if response
                .content_length()
                .is_some_and(|length| length > limit)
            {
                return Err(FetchError::new(
                    FetchErrorKind::Limit,
                    format!("下载响应超过 {limit} 字节（Content-Length）"),
                )
                .into());
            }
            let mut output = sink().context("创建下载临时文件失败")?;
            match copy_limited_until_cancel(
                &mut response,
                &mut output,
                limit,
                Some(deadline),
                cancelled,
            ) {
                Ok(bytes) => return Ok((output, bytes)),
                Err(CopyError::Cancelled) => bail!("已中断"),
                Err(CopyError::Limit) => {
                    return Err(FetchError::new(
                        FetchErrorKind::Limit,
                        format!("下载响应超过 {limit} 字节"),
                    )
                    .into());
                }
                Err(CopyError::Write(err)) => return Err(err).context("写入下载临时文件失败"),
                Err(CopyError::Timeout) => {
                    errors.push(RouteFailure::new(label, FetchErrorKind::Timeout, "超时"))
                }
                Err(CopyError::Read(err)) => {
                    let failure = if err.kind() == io::ErrorKind::TimedOut {
                        RouteFailure::new(label, FetchErrorKind::Timeout, "超时")
                    } else {
                        err.get_ref()
                            .and_then(|source| source.downcast_ref::<reqwest::Error>())
                            .map(|source| route_failure(label, source))
                            .unwrap_or_else(|| {
                                RouteFailure::new(label, FetchErrorKind::Other, "读响应体失败")
                            })
                    };
                    errors.push(failure);
                }
            }
        }
        Err(aggregate_route_errors(errors).into())
    }
}

fn aggregate_route_errors(errors: Vec<RouteFailure>) -> FetchError {
    let has_proxy = errors.iter().any(|e| e.label == RouteLabel::Proxy);
    let has_direct = errors.iter().any(|e| e.label == RouteLabel::Direct);
    let both_unreachable =
        has_proxy && has_direct && errors.iter().all(|e| e.kind == FetchErrorKind::Connect);
    let kind = errors
        .iter()
        .map(|e| e.kind)
        .max_by_key(|k| k.priority())
        .unwrap_or(FetchErrorKind::Other);
    let message = errors
        .iter()
        .map(RouteFailure::format_message)
        .collect::<Vec<_>>()
        .join(" / ");
    FetchError {
        message,
        kind,
        both_unreachable,
    }
}

fn route_failure(label: RouteLabel, error: &reqwest::Error) -> RouteFailure {
    // URLs may include private tokens. Keep diagnostics limited to the error category.
    let (kind, reason) = if let Some(status) = error.status() {
        let kind = if status.is_client_error() || status.is_server_error() {
            FetchErrorKind::Http
        } else {
            FetchErrorKind::Other
        };
        (kind, format!("HTTP {}", status.as_u16()))
    } else if error.is_redirect() {
        (FetchErrorKind::Other, "不安全的重定向或次数过多".into())
    } else if error.is_timeout() {
        (FetchErrorKind::Timeout, "超时".into())
    } else if error.is_connect() {
        (FetchErrorKind::Connect, "连接失败".into())
    } else if error.is_builder() {
        (FetchErrorKind::Other, "请求或代理配置无效".into())
    } else {
        (FetchErrorKind::Other, "HTTP 传输失败".into())
    };
    RouteFailure::new(label, kind, reason)
}

fn is_non_global_ip(ip: std::net::IpAddr) -> bool {
    !cnodes_domain::parsing::public_endpoint(ip)
}

fn origin_is_loopback(origin: Option<&url::Url>) -> bool {
    origin.is_some_and(|o| match o.host() {
        Some(url::Host::Ipv4(v4)) => v4.is_loopback(),
        Some(url::Host::Ipv6(v6)) => v6.is_loopback(),
        Some(url::Host::Domain(d)) => d.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
        None => false,
    })
}

fn is_disallowed_resolved_ip(ip: std::net::IpAddr) -> bool {
    let normalized = ip.to_canonical();
    // 系统 DNS 可能为公网域名返回 TUN Fake-IP（198.18.0.0/15），仅对解析结果放行该网段；
    // 字面量 URL `http://198.18.x.x/` 仍由 is_disallowed_redirect_url 拒绝。
    if let std::net::IpAddr::V4(v4) = normalized {
        let [a, b, _, _] = v4.octets();
        if a == 198 && (b == 18 || b == 19) {
            return false;
        }
    }
    is_non_global_ip(normalized)
}

fn resolve_safe_direct_addrs_with<F>(
    host: &str,
    lookup: F,
) -> std::result::Result<Vec<SocketAddr>, String>
where
    F: FnOnce(&str) -> io::Result<Vec<SocketAddr>>,
{
    let trimmed = host.trim_end_matches('.');
    let addrs = lookup(trimmed).map_err(|err| format!("DNS 解析失败：{err}"))?;
    if addrs.is_empty() {
        return Err("DNS 解析结果为空".to_string());
    }
    // 公网来源跳转到 localhost 已在重定向策略层被拒绝；此处仅放行纯回环解析的 localhost（本地测试）。
    if trimmed.eq_ignore_ascii_case("localhost") {
        if addrs.iter().all(|addr| addr.ip().is_loopback()) {
            return Ok(addrs);
        }
        return Err("localhost 解析到非回环地址".to_string());
    }
    if addrs
        .iter()
        .any(|addr| is_disallowed_resolved_ip(addr.ip()))
    {
        return Err("拒绝解析到非公网地址的域名".to_string());
    }
    Ok(addrs)
}

type ResolveResult =
    std::result::Result<reqwest::dns::Addrs, Box<dyn std::error::Error + Send + Sync>>;
type ResolveSlot = std::sync::Mutex<(Option<ResolveResult>, Option<std::task::Waker>)>;

struct SafeDirectDnsResolver;

struct BlockingResolveFuture {
    slot: std::sync::Arc<ResolveSlot>,
}

impl std::future::Future for BlockingResolveFuture {
    type Output = ResolveResult;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(result) = guard.0.take() {
            std::task::Poll::Ready(result)
        } else {
            guard.1 = Some(cx.waker().clone());
            std::task::Poll::Pending
        }
    }
}

impl reqwest::dns::Resolve for SafeDirectDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        let slot: std::sync::Arc<ResolveSlot> =
            std::sync::Arc::new(std::sync::Mutex::new((None, None)));
        let bg = std::sync::Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("cnodes-fetch-dns".into())
            .spawn(move || {
                let outcome: ResolveResult = resolve_safe_direct_addrs_with(&host, |h| {
                    (h, 0).to_socket_addrs().map(Iterator::collect)
                })
                .map(|addrs| Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
                .map_err(|msg| -> Box<dyn std::error::Error + Send + Sync> {
                    Box::new(io::Error::new(io::ErrorKind::PermissionDenied, msg))
                });
                let waker = {
                    let mut guard = bg.lock().unwrap_or_else(|e| e.into_inner());
                    guard.0 = Some(outcome);
                    guard.1.take()
                };
                if let Some(waker) = waker {
                    waker.wake();
                }
            });
        if let Err(err) = spawned {
            return Box::pin(std::future::ready(Err(
                Box::new(err) as Box<dyn std::error::Error + Send + Sync>
            )));
        }
        Box::pin(BlockingResolveFuture { slot })
    }
}

fn is_disallowed_redirect_url(target: &url::Url, origin: Option<&url::Url>) -> bool {
    if !matches!(target.scheme(), "http" | "https") {
        return true;
    }
    let Some(host) = target.host_str() else {
        return true;
    };
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    let is_local_name =
        lower == "localhost" || lower.ends_with(".localhost") || lower.ends_with(".local");
    let target_ip = target.host().and_then(|h| match h {
        url::Host::Ipv4(v4) => Some(std::net::IpAddr::V4(v4)),
        url::Host::Ipv6(v6) => Some(std::net::IpAddr::V6(v6)),
        url::Host::Domain(_) => None,
    });
    if !is_local_name && target_ip.is_none_or(|ip| !is_non_global_ip(ip)) {
        return false;
    }
    // 仅允许本地回环测试场景下的同回环跳转，严禁公网源跳向内网/回环。
    let target_is_loopback = target_ip.is_some_and(|ip| ip.is_loopback()) || lower == "localhost";
    !(origin_is_loopback(origin) && target_is_loopback)
}

fn fetch_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("重定向次数过多");
        }
        let origin = attempt.previous().first();
        if is_disallowed_redirect_url(attempt.url(), origin) {
            return attempt.error("拒绝不安全的跨内网或非 HTTP(S) 重定向");
        }
        attempt.follow()
    })
}

fn build_fetch_client(proxy: Option<&str>, timeout: Duration) -> reqwest::Result<Client> {
    let builder = match proxy {
        // `.proxy()` 会自动关闭系统代理；显式代理优先且不叠加环境代理。
        // 代理模式下由代理端执行 DNS 解析，避免通过本机直连 DNS 泄漏或无超时阻塞。
        Some(proxy) => Client::builder().proxy(Proxy::all(proxy)?),
        // 直连模式挂接自定义 DNS 解析器：单次解析校验并钉住 IP，根除 DNS Rebinding（TOCTOU）。
        None => direct_builder().dns_resolver(std::sync::Arc::new(SafeDirectDnsResolver)),
    };
    // 关闭自动 gzip：Python 的 fetch 返回服务器原始字节，由 sources 判断 magic。
    builder
        .gzip(false)
        .redirect(fetch_redirect_policy())
        .connect_timeout(timeout.min(Duration::from_secs(8)))
        .timeout(timeout)
        .build()
}

fn fetch_with_client(
    client: &Client,
    url: &str,
    timeout: Duration,
    accept_gzip: bool,
) -> reqwest::Result<Response> {
    let mut request = client
        .get(url)
        .timeout(timeout)
        .header("User-Agent", UA)
        .header("Accept", "*/*");
    if accept_gzip {
        request = request.header(reqwest::header::ACCEPT_ENCODING, "gzip");
    }
    request.send()?.error_for_status()
}

pub enum CopyError {
    Read(io::Error),
    Write(io::Error),
    Limit,
    Timeout,
    Cancelled,
}

/// 带总截止时间与取消检查的流式限长拷贝，避免慢速滴流无限重置单次读超时，
/// 并多读一字节以区分恰好达限与超限。
pub fn copy_limited_until_cancel(
    reader: &mut impl Read,
    writer: &mut impl Write,
    limit: u64,
    deadline: Option<Instant>,
    cancelled: &dyn Fn() -> bool,
) -> std::result::Result<u64, CopyError> {
    let mut buffer = [0; 8192];
    let mut bytes = 0;
    loop {
        if cancelled() {
            return Err(CopyError::Cancelled);
        }
        if deadline.is_some_and(|limit_at| Instant::now() >= limit_at) {
            return Err(CopyError::Timeout);
        }
        let remaining = limit - bytes;
        let chunk = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
        let size = match reader.read(&mut buffer[..chunk]) {
            Ok(0) => return Ok(bytes),
            Ok(size) => size,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(CopyError::Read(err)),
        };
        if cancelled() {
            return Err(CopyError::Cancelled);
        }
        if deadline.is_some_and(|limit_at| Instant::now() >= limit_at) {
            return Err(CopyError::Timeout);
        }
        if size as u64 > remaining {
            return Err(CopyError::Limit);
        }
        writer
            .write_all(&buffer[..size])
            .map_err(CopyError::Write)?;
        bytes += size as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_twice_short_circuits_after_first_failure() {
        let mut calls = 0;
        let result = connect_twice_with(|| {
            calls += 1;
            None
        });
        assert_eq!(result, None);
        assert_eq!(calls, 1, "首次失败后不应发起第二次连接");

        let mut calls = 0;
        let result = connect_twice_with(|| {
            calls += 1;
            if calls == 1 {
                Some(42)
            } else {
                None
            }
        });
        assert_eq!(result, Some(42));
        assert_eq!(calls, 2);

        let mut calls = 0;
        let result = connect_twice_with(|| {
            calls += 1;
            Some(if calls == 1 { 50 } else { 18 })
        });
        assert_eq!(result, Some(18));
        assert_eq!(calls, 2);
    }

    #[test]
    fn public_check_applies_to_both_literals_and_cache_hits() {
        for host in ["::1", "ff02::1", "::ffff:224.0.0.1", "::ffff:127.0.0.1"] {
            assert!(!cnodes_domain::parsing::public_endpoint(
                host.parse().unwrap()
            ));
        }
        let dns = DnsCache::default();
        let mut node: Node =
            serde_json::from_value(json!({"server":"a.example","port":443})).unwrap();
        for (ip, allowed) in [
            ("127.0.0.1", false),
            ("10.0.0.1", false),
            ("169.254.1.2", false),
            ("198.19.1.2", false),
            ("224.0.0.1", false),
            ("8.8.4.4", true),
        ] {
            dns.lock()
                .unwrap()
                .insert("a.example".into(), Some(ip.parse().unwrap()));
            for host in [ip, "a.example"] {
                node.insert("server".into(), json!(host));
                assert_eq!(resolve_tcp_target(&node, &dns).is_some(), allowed);
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn tcp_poll_completes_before_slow_dns_finishes() {
        use std::sync::mpsc::channel;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = channel();
        let (done, progress) = channel();
        let resolver = std::thread::spawn(move || {
            let address = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port);
            tx.send((1, address)).unwrap();
            // Deliberately leave the resolver open until the first job is done.
            progress.recv_timeout(Duration::from_secs(3)).unwrap();
            tx.send((0, address)).unwrap();
            progress.recv_timeout(Duration::from_secs(3)).unwrap();
        });
        let results = connect_batch(
            2,
            rx,
            Duration::from_millis(500),
            2,
            None,
            &|| {
                done.send(()).unwrap();
            },
            &|| false,
        );
        resolver.join().unwrap();
        assert!(results.iter().all(|(result, _)| result.is_some()));
    }

    #[test]
    fn tcp_probe_batch_handles_live_and_closed_ports() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_port = listener.local_addr().unwrap().port();
        let accepted = std::sync::Arc::new(AtomicUsize::new(0));
        let accepted_bg = std::sync::Arc::clone(&accepted);
        let accept_thread = std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((stream, _)) = listener.accept() {
                    accepted_bg.fetch_add(1, Ordering::SeqCst);
                    drop(stream);
                }
            }
        });

        let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        socket.bind(&addr.into()).unwrap();
        let closed_port = socket.local_addr().unwrap().as_socket().unwrap().port();
        // 只在连接器层注入回环地址，不为生产地址策略设置例外。
        let endpoints = [
            Some(SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, live_port)),
            Some(SocketAddrV4::new(
                std::net::Ipv4Addr::LOCALHOST,
                closed_port,
            )),
        ];
        let done = AtomicUsize::new(0);
        let (tx, rx) = std::sync::mpsc::channel();
        // Resolve in reverse order and leave a gap for an unresolvable host.
        tx.send((2, endpoints[1].unwrap())).unwrap();
        tx.send((0, endpoints[0].unwrap())).unwrap();
        drop(tx);
        let results = connect_batch(
            3,
            rx,
            Duration::from_millis(250),
            8,
            None,
            &|| {
                done.fetch_add(1, Ordering::SeqCst);
            },
            &|| false,
        );
        assert_eq!(done.load(Ordering::SeqCst), 2);
        assert!(results[0].0.is_some());
        assert_eq!(results[1], (None, Duration::ZERO));
        assert!(results[2].0.is_none());
        accept_thread.join().unwrap();
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn tcp_probe_batch_dedups_domains_and_counts_every_item() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let make = |server: &str, port: i64| -> Node {
            serde_json::json!({"server": server, "port": port})
                .as_object()
                .unwrap()
                .clone()
        };
        let private_ip = make("127.0.0.1", 443);
        let zero_port = make("1.1.1.1", 0);
        let cached_a = make("cached.invalid", 443);
        let cached_b = make("cached.invalid", 8443);
        let cached_priv = make("priv.invalid", 443);
        let dup_a = make("nonexistent-a.invalid", 443);
        let dup_b = make("nonexistent-a.invalid", 8443);
        let empty = make("", 443);

        let todo: Vec<(&str, &Node)> = vec![
            ("k0", &private_ip),
            ("k1", &zero_port),
            ("k2", &cached_a),
            ("k3", &cached_b),
            ("k4", &cached_priv),
            ("k5", &dup_a),
            ("k6", &dup_b),
            ("k7", &empty),
        ];

        let dns = DnsCache::default();
        {
            let mut map = dns.lock().unwrap();
            map.insert("cached.invalid".into(), None);
            map.insert(
                "priv.invalid".into(),
                Some(std::net::Ipv4Addr::new(10, 0, 0, 1)),
            );
        }

        let done = AtomicUsize::new(0);
        let out = tcp_probe_batch(
            &todo,
            Duration::from_millis(50),
            &dns,
            4,
            &|| {
                done.fetch_add(1, Ordering::SeqCst);
            },
            &|| false,
        );
        assert_eq!(out.len(), todo.len());
        assert_eq!(done.load(Ordering::SeqCst), todo.len());
        for (i, (key, probe)) in out.iter().enumerate() {
            assert_eq!(*key, todo[i].0);
            assert!(probe.connected.is_none());
        }
        // 重复域名仅写入一次缓存，第二个端口不重复累计解析耗时。
        assert!(dns.lock().unwrap().contains_key("nonexistent-a.invalid"));
        assert_eq!(out[6].1.resolve_time, Duration::ZERO);
    }

    #[test]
    fn tcp_probe_batch_aborts_promptly_when_cancelled() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let node: Node = serde_json::json!({"server": "uncached.invalid", "port": 443})
            .as_object()
            .unwrap()
            .clone();
        let todo = vec![("k0", &node), ("k1", &node)];
        let dns = DnsCache::default();
        let done = AtomicUsize::new(0);
        let cancelled = AtomicBool::new(true);

        let out = tcp_probe_batch(
            &todo,
            Duration::from_millis(200),
            &dns,
            4,
            &|| {
                done.fetch_add(1, Ordering::SeqCst);
            },
            &|| cancelled.load(Ordering::SeqCst),
        );
        assert_eq!(out.len(), todo.len());
        assert_eq!(done.load(Ordering::SeqCst), 0);
        assert!(!dns.lock().unwrap().contains_key("uncached.invalid"));
        assert!(out.iter().all(|(_, probe)| probe.connected.is_none()));
    }

    #[test]
    fn connect_batch_stops_probing_remaining_targets_when_cancelled() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let accept_thread = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => drop(stream),
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let addr = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, live_port);
        let (tx, rx) = std::sync::mpsc::channel();
        for idx in 0..3 {
            tx.send((idx, addr)).unwrap();
        }
        drop(tx);

        let done = AtomicUsize::new(0);
        let cancelled = AtomicBool::new(false);
        let results = connect_batch(
            3,
            rx,
            Duration::from_millis(250),
            1,
            None,
            &|| {
                done.fetch_add(1, Ordering::SeqCst);
                cancelled.store(true, Ordering::SeqCst);
            },
            &|| cancelled.load(Ordering::SeqCst),
        );
        stop.store(true, Ordering::SeqCst);
        accept_thread.join().unwrap();

        assert_eq!(done.load(Ordering::SeqCst), 1);
        assert_eq!(results.iter().filter(|(r, _)| r.is_some()).count(), 1);
    }

    #[test]
    fn redirect_policy_blocks_private_loopback_and_non_http_targets() {
        let origin = url::Url::parse("https://public.example/sub").unwrap();
        for bad in [
            "http://127.0.0.1:9097/configs",
            "http://[::1]:9097/configs",
            "http://0.1.2.3/",
            "http://192.168.1.1/",
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://100.64.0.1/",
            "http://198.18.0.1/configs",
            "http://localhost:8080/",
            "http://localhost.:8080/",
            "http://printer.local/",
            "file:///etc/passwd",
        ] {
            let target = url::Url::parse(bad).unwrap();
            assert!(
                is_disallowed_redirect_url(&target, Some(&origin)),
                "should block redirect to {bad}"
            );
        }
        let ok = url::Url::parse("https://cdn.example.net/list.yaml").unwrap();
        assert!(!is_disallowed_redirect_url(&ok, Some(&origin)));
        // 本地回环来源之间允许跳转（便于本地单元测试），但仍拒绝跳转到非回环私网。
        let local_origin = url::Url::parse("http://127.0.0.1:18080/a").unwrap();
        let local_target = url::Url::parse("http://127.0.0.1:18080/b").unwrap();
        let lan_target = url::Url::parse("http://192.168.1.1/admin").unwrap();
        assert!(!is_disallowed_redirect_url(
            &local_target,
            Some(&local_origin)
        ));
        assert!(is_disallowed_redirect_url(&lan_target, Some(&local_origin)));
    }

    #[test]
    fn safe_direct_dns_resolver_blocks_internal_and_pins_public_or_fake_ip() {
        for bad in [
            "0.1.2.3",
            "127.0.0.1",
            "::1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "::ffff:127.0.0.1",
            "fc00::1",
            "fe80::1",
            "100::1",
            "2001:db8::1",
        ] {
            let ip: std::net::IpAddr = bad.parse().unwrap();
            assert!(
                is_disallowed_resolved_ip(ip),
                "resolved IP {bad} should be blocked"
            );
            let err = resolve_safe_direct_addrs_with("evil.example", |_| {
                Ok(vec![SocketAddr::new(ip, 0)])
            });
            assert!(err.is_err(), "resolver must reject {bad}");
        }
        for good in ["1.1.1.1", "8.8.8.8", "198.18.0.1"] {
            let ip: std::net::IpAddr = good.parse().unwrap();
            assert!(
                !is_disallowed_resolved_ip(ip),
                "resolved IP {good} should be allowed"
            );
            let pinned = resolve_safe_direct_addrs_with("public.example", |_| {
                Ok(vec![SocketAddr::new(ip, 0)])
            })
            .unwrap();
            assert_eq!(pinned, vec![SocketAddr::new(ip, 0)]);
        }
        // 混合返回公网与内网地址时必须拒绝（防止多记录绕过）。
        assert!(resolve_safe_direct_addrs_with("mixed.example", |_| {
            Ok(vec![
                "1.1.1.1:0".parse().unwrap(),
                "127.0.0.1:0".parse().unwrap(),
            ])
        })
        .is_err());
        // 空解析结果或 DNS 失败必须 fail-closed。
        assert!(resolve_safe_direct_addrs_with("empty.example", |_| Ok(Vec::new())).is_err());
        assert!(resolve_safe_direct_addrs_with("fail.example", |_| {
            Err(io::Error::other("nxdomain"))
        })
        .is_err());
        // localhost 仅允许全部解析为回环。
        assert!(resolve_safe_direct_addrs_with("localhost", |_| {
            Ok(vec!["127.0.0.1:0".parse().unwrap()])
        })
        .is_ok());
        assert!(resolve_safe_direct_addrs_with("localhost", |_| {
            Ok(vec!["192.168.1.1:0".parse().unwrap()])
        })
        .is_err());
    }

    #[test]
    fn copy_limited_until_cancel_aborts_mid_stream() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct ChunkedReader {
            chunks: usize,
            cancel: std::sync::Arc<AtomicBool>,
        }
        impl Read for ChunkedReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.chunks == 0 {
                    return Ok(0);
                }
                self.chunks -= 1;
                if self.chunks == 2 {
                    self.cancel.store(true, Ordering::SeqCst);
                }
                let n = buf.len().min(4);
                buf[..n].fill(b'a');
                Ok(n)
            }
        }

        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let mut reader = ChunkedReader {
            chunks: 4,
            cancel: std::sync::Arc::clone(&cancel),
        };
        let mut out = Vec::new();
        let res = copy_limited_until_cancel(&mut reader, &mut out, 1024, None, &|| {
            cancel.load(Ordering::SeqCst)
        });
        assert!(matches!(res, Err(CopyError::Cancelled)));
        assert_eq!(out.len(), 4);
    }

    #[test]
    fn fetch_error_kind_serde_matches_as_str_and_parse() {
        for &kind in FetchErrorKind::ALL {
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::json!(kind.as_str())
            );
            assert_eq!(FetchErrorKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(FetchErrorKind::parse("unknown"), None);
        assert_eq!(FetchErrorKind::parse(""), None);
    }

    #[test]
    fn aggregate_route_errors_computes_priority_and_both_unreachable() {
        let cases = [
            (
                vec![
                    RouteFailure::new(RouteLabel::Proxy, FetchErrorKind::Connect, "连接失败"),
                    RouteFailure::new(RouteLabel::Direct, FetchErrorKind::Connect, "连接失败"),
                ],
                FetchErrorKind::Connect,
                true,
                "proxy:连接失败 / direct:连接失败",
            ),
            (
                vec![
                    RouteFailure::new(RouteLabel::Direct, FetchErrorKind::Connect, "连接失败"),
                    RouteFailure::new(RouteLabel::Proxy, FetchErrorKind::Connect, "连接失败"),
                ],
                FetchErrorKind::Connect,
                true,
                "direct:连接失败 / proxy:连接失败",
            ),
            (
                vec![
                    RouteFailure::new(RouteLabel::Direct, FetchErrorKind::Connect, "连接失败"),
                    RouteFailure::new(RouteLabel::Direct, FetchErrorKind::Connect, "连接失败"),
                ],
                FetchErrorKind::Connect,
                false,
                "direct:连接失败 / direct:连接失败",
            ),
            (
                vec![
                    RouteFailure::new(RouteLabel::Proxy, FetchErrorKind::Connect, "连接失败"),
                    RouteFailure::new(RouteLabel::Total, FetchErrorKind::Timeout, "超时"),
                ],
                FetchErrorKind::Timeout,
                false,
                "proxy:连接失败 / total:超时",
            ),
            (
                vec![
                    RouteFailure::new(RouteLabel::Proxy, FetchErrorKind::Connect, "连接失败"),
                    RouteFailure::new(RouteLabel::Direct, FetchErrorKind::Timeout, "超时"),
                ],
                FetchErrorKind::Timeout,
                false,
                "proxy:连接失败 / direct:超时",
            ),
            (
                vec![
                    RouteFailure::new(RouteLabel::Proxy, FetchErrorKind::Http, "HTTP 503"),
                    RouteFailure::new(RouteLabel::Direct, FetchErrorKind::Timeout, "超时"),
                ],
                FetchErrorKind::Http,
                false,
                "proxy:HTTP 503 / direct:超时",
            ),
            (
                vec![
                    RouteFailure::new(RouteLabel::Proxy, FetchErrorKind::Other, "HTTP 传输失败"),
                    RouteFailure::new(RouteLabel::Direct, FetchErrorKind::Connect, "连接失败"),
                ],
                FetchErrorKind::Connect,
                false,
                "proxy:HTTP 传输失败 / direct:连接失败",
            ),
            (vec![], FetchErrorKind::Other, false, ""),
        ];
        for (errors, expected_kind, expected_both, expected_msg) in cases {
            let agg = aggregate_route_errors(errors);
            assert_eq!(agg.kind, expected_kind);
            assert_eq!(agg.both_unreachable, expected_both);
            assert_eq!(agg.message, expected_msg);
        }
    }

    #[test]
    fn tcp_probe_batch_with_fake_dns_aborts_and_reports_fake_ip() {
        let node: Node = serde_json::from_value(serde_json::json!({
            "server": "fake.example",
            "port": 443,
        }))
        .unwrap();
        let todo = vec![("fake.example:443", &node)];
        let dns = DnsCache::default();
        dns.lock().unwrap().insert(
            "fake.example".into(),
            Some(std::net::Ipv4Addr::new(198, 18, 0, 1)),
        );
        let (probes, fake_detected) = tcp_probe_batch_with_fake_dns(
            &todo,
            Duration::from_millis(200),
            &dns,
            4,
            true,
            &|| {},
            &|| false,
        );
        assert!(fake_detected);
        assert_eq!(probes.len(), 1);
        assert!(probes[0].1.connected.is_none());
    }
}
