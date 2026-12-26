//! `cnodes_core::net` 的集成测试。
//!
//! 全部使用 127.0.0.1 的临时端口与内存中的临时 `Config`，不触碰线上
//! 9097/7897、真实 TUN、`config/settings.yaml` 或 `data/`。

use std::ffi::OsString;
use std::io::Cursor;
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cnodes_core::config;
use cnodes_core::net;
use cnodes_core::types::Config;
use serde_json::{json, Value};
use tiny_http::{Header, Response, Server};

// ---------------------------------------------------------------------------
// mock HTTP 服务器
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SeenRequest {
    method: String,
    url: String,
    authorization: Option<String>,
    content_type: Option<String>,
    body: Vec<u8>,
}

struct MockServer {
    base_url: String,
    seen: Arc<Mutex<Vec<SeenRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    fn start<F>(respond: F) -> Self
    where
        F: Fn(&SeenRequest) -> (u16, String) + Send + 'static,
    {
        let server = Server::http("127.0.0.1:0").expect("mock server should bind");
        let address = server
            .server_addr()
            .to_ip()
            .expect("mock server should listen on IP");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_seen = Arc::clone(&seen);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match server.recv_timeout(Duration::from_millis(20)) {
                    Ok(Some(mut request)) => {
                        let mut body = Vec::new();
                        let _ = request.as_reader().read_to_end(&mut body);
                        let recorded = SeenRequest {
                            method: request.method().as_str().to_string(),
                            url: request.url().to_string(),
                            authorization: header(&request, "Authorization"),
                            content_type: header(&request, "Content-Type"),
                            body,
                        };
                        let (status, payload) = respond(&recorded);
                        thread_seen.lock().unwrap().push(recorded);
                        let response = Response::from_string(payload)
                            .with_status_code(status)
                            .with_header(
                                Header::from_bytes("Content-Type", "application/json").unwrap(),
                            );
                        let _ = request.respond(response);
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        });
        Self {
            base_url: format!("http://{address}"),
            seen,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> Vec<SeenRequest> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn header(request: &tiny_http::Request, name: &'static str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|header| header.field.equiv(name))
        .map(|header| header.value.as_str().to_string())
}

// ---------------------------------------------------------------------------
// 工具
// ---------------------------------------------------------------------------

fn test_config(controller: &str, proxy: &str, proxy_first: bool) -> Config {
    let mut data = config::defaults();
    data["clash"]["controller"] = json!(controller);
    data["clash"]["secret"] = json!("test-secret");
    data["network"]["proxy"] = json!(proxy);
    data["network"]["fetch_proxy_first"] = json!(proxy_first);
    Config {
        data,
        source: None,
        root: std::env::temp_dir(),
        settings: cnodes_core::schema::Settings::default(),
    }
}

/// 绑定后立即释放的端口：用于模拟「代理不可达」。
fn closed_port_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let address = listener.local_addr().expect("ephemeral address");
    drop(listener);
    address
}

fn closed_port_url() -> String {
    format!("http://{}", closed_port_addr())
}

/// 临时设置进程环境变量，Drop 时恢复原值（含「原本不存在」的情况）。
///
/// 被测代码的客户端要么显式代理、要么 `no_proxy()`，因此本测试短暂设置
/// `HTTP_PROXY` 不会影响并行运行的其他用例。
struct EnvGuard {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvGuard {
    fn set(vars: &[(&'static str, &str)]) -> Self {
        let saved = vars
            .iter()
            .map(|(key, _)| (*key, std::env::var_os(key)))
            .collect();
        for (key, value) in vars {
            std::env::set_var(key, value);
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// 一个本地 TCP 监听器，后台接受并立刻关闭连接，同时统计连接数。
struct LocalListener {
    address: SocketAddr,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LocalListener {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        listener
            .set_nonblocking(true)
            .expect("listener should become nonblocking");
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_connections = Arc::clone(&connections);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        thread_connections.fetch_add(1, Ordering::SeqCst);
                        drop(stream);
                    }
                    Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            connections,
            stop,
            handle: Some(handle),
        }
    }

    fn connection_count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for LocalListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------
// 控制器 API / TUN
// ---------------------------------------------------------------------------

#[test]
fn tun_state_reads_and_set_tun_patches() {
    let server = MockServer::start(|request| match request.method.as_str() {
        "PATCH" => (200, "{\"message\":\"ok\"}".to_string()),
        _ => (200, "{\"tun\":{\"enable\":true}}".to_string()),
    });
    // 尾随斜杠必须被 rstrip，否则请求路径会变成 `//configs`。
    let cfg = test_config(&format!("{}/", server.base_url), "", true);

    assert_eq!(net::tun_state(&cfg), Some(true));
    assert!(!net::set_tun(&cfg, false).expect("PATCH should succeed"));

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "expected GET + PATCH, got {requests:?}");

    let get = requests.iter().find(|r| r.method == "GET").expect("GET");
    assert_eq!(get.url, "/configs");
    assert_eq!(get.authorization.as_deref(), Some("Bearer test-secret"));

    let patch = requests
        .iter()
        .find(|r| r.method == "PATCH")
        .expect("PATCH");
    assert_eq!(patch.url, "/configs");
    assert_eq!(patch.authorization.as_deref(), Some("Bearer test-secret"));
    assert_eq!(patch.content_type.as_deref(), Some("application/json"));
    let body: Value = serde_json::from_slice(&patch.body).expect("PATCH body should be JSON");
    assert_eq!(body, json!({"tun": {"enable": false}}));
}

#[test]
fn tun_state_is_none_on_any_error() {
    let bad_json = MockServer::start(|_| (200, "not-json".to_string()));
    let cfg = test_config(&bad_json.base_url, "", true);
    assert_eq!(net::tun_state(&cfg), None);

    let cfg = test_config(&closed_port_url(), "", true);
    assert_eq!(net::tun_state(&cfg), None);

    // truthy 非 dict：Python 调用 `.get` 抛异常 -> None。
    let truthy = MockServer::start(|_| (200, "{\"tun\": true}".to_string()));
    let cfg = test_config(&truthy.base_url, "", true);
    assert_eq!(net::tun_state(&cfg), None);

    // falsy 非 dict：Python `(tun or {})` 得到空 dict -> False。
    for body in ["{\"tun\": false}", "{\"tun\": 0}", "{\"tun\": \"\"}"] {
        let falsy = MockServer::start(move |_| (200, body.to_string()));
        let cfg = test_config(&falsy.base_url, "", true);
        assert_eq!(net::tun_state(&cfg), Some(false), "body: {body}");
    }

    // tun 是对象但 enable 为 false 时返回 Some(false)。
    let disabled = MockServer::start(|_| (200, "{\"tun\":{\"enable\":false}}".to_string()));
    let cfg = test_config(&disabled.base_url, "", true);
    assert_eq!(net::tun_state(&cfg), Some(false));
}

#[test]
fn restore_tun_skips_none_and_logs_failure() {
    let server = MockServer::start(|_| (200, "{}".to_string()));
    let cfg = test_config(&server.base_url, "", true);

    // state 为 None 时不能触碰控制器。
    net::restore_tun(&cfg, None);
    assert!(server.requests().is_empty());

    // 成功路径下发一次 PATCH。
    net::restore_tun(&cfg, Some(true));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PATCH");

    // 控制器不可达时只记日志，不能 panic。
    let cfg = test_config(&closed_port_url(), "", true);
    net::restore_tun(&cfg, Some(false));
}

#[test]
fn api_bypasses_system_proxy() {
    let controller = MockServer::start(|_| (200, "{\"tun\":{\"enable\":true}}".to_string()));
    let proxy = MockServer::start(|_| (200, "proxy-intercepted".to_string()));
    let cfg = test_config(&controller.base_url, &proxy.base_url, true);

    let _env = EnvGuard::set(&[
        ("HTTP_PROXY", proxy.base_url.as_str()),
        ("http_proxy", proxy.base_url.as_str()),
        ("ALL_PROXY", proxy.base_url.as_str()),
        ("all_proxy", proxy.base_url.as_str()),
        ("NO_PROXY", "no-proxy.invalid"),
        ("no_proxy", "no-proxy.invalid"),
    ]);

    // 先证明环境代理确实会劫持普通 reqwest 客户端，避免下面的断言是空转。
    let raw = reqwest::blocking::Client::new()
        .get(format!("{}/configs", controller.base_url))
        .send()
        .expect("plain client should reach the environment proxy");
    assert_eq!(raw.status().as_u16(), 200);
    assert_eq!(raw.text().expect("proxy body"), "proxy-intercepted");
    let proxy_hits = proxy.requests().len();
    assert_eq!(
        proxy_hits, 1,
        "environment proxy should intercept a plain client"
    );

    // api 必须直连控制器：控制器被访问，环境代理不再增加请求。
    let text = net::api(&cfg, "/configs", "GET", None, Some(Duration::from_secs(5)))
        .expect("controller api should succeed");
    assert!(text.contains("\"enable\":true"), "unexpected body: {text}");
    assert_eq!(controller.requests().len(), 1);
    assert_eq!(
        proxy.requests().len(),
        proxy_hits,
        "api must bypass the environment proxy"
    );
}

// ---------------------------------------------------------------------------
// fetch
// ---------------------------------------------------------------------------

#[test]
fn fetch_uses_proxy_first_and_returns_body() {
    let proxy = MockServer::start(|_| (200, "payload-via-proxy".to_string()));
    let cfg = test_config(&closed_port_url(), &proxy.base_url, true);

    let body = net::fetch(
        "http://source.invalid/feed",
        &cfg,
        Some(Duration::from_secs(5)),
    )
    .expect("fetch through proxy should succeed");
    assert_eq!(body, b"payload-via-proxy");

    let requests = proxy.requests();
    assert_eq!(requests.len(), 1, "proxy should see exactly one request");
    assert!(
        requests[0].url.contains("source.invalid"),
        "proxy saw {}",
        requests[0].url
    );
}

#[test]
fn fetch_tries_proxy_before_direct_after_proxy_error() {
    // 代理应答 503：请求确实先到过代理，随后必须回退直连。
    let proxy = MockServer::start(|_| (503, "proxy-failed".to_string()));
    let target = MockServer::start(|_| (200, "payload-direct".to_string()));
    let cfg = test_config(&closed_port_url(), &proxy.base_url, true);

    let url = format!("{}/feed", target.base_url);
    let body = net::fetch(&url, &cfg, Some(Duration::from_secs(5)))
        .expect("fetch should fall back to direct after a proxy error");
    assert_eq!(body, b"payload-direct");
    assert_eq!(proxy.requests().len(), 1, "proxy must be tried first");
    assert_eq!(
        target.requests().len(),
        1,
        "direct request should reach the target"
    );
}

#[test]
fn fetch_falls_back_to_direct_when_proxy_is_down() {
    let target = MockServer::start(|_| (200, "payload-direct".to_string()));
    let cfg = test_config(&closed_port_url(), &closed_port_url(), true);

    let url = format!("{}/feed", target.base_url);
    let body = net::fetch(&url, &cfg, Some(Duration::from_secs(5)))
        .expect("fetch should fall back to direct");
    assert_eq!(body, b"payload-direct");

    let requests = target.requests();
    assert_eq!(requests.len(), 1, "direct target should see one request");
    assert_eq!(requests[0].url, "/feed");
}

#[test]
fn oversized_content_length_is_terminal_and_does_not_log_url_tokens() {
    let proxy = MockServer::start(|_| (200, "123456789".to_string()));
    let target = MockServer::start(|_| (200, "short".to_string()));
    let mut cfg = test_config(&closed_port_url(), &proxy.base_url, true);
    cfg.data["fetch"]["max_download_bytes"] = json!(8);
    let url = format!("{}/feed?token=private-fake-token", target.base_url);
    let error = net::fetch(&url, &cfg, Some(Duration::from_secs(5)))
        .unwrap_err()
        .to_string();
    assert!(error.contains("超过 8 字节"));
    assert!(!error.contains("private-fake-token"));
    assert_eq!(proxy.requests().len(), 1);
    assert!(target.requests().is_empty());
}

#[test]
fn download_cap_checks_chunked_stream_and_accepts_exact_limit() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    let handle = thread::spawn(move || {
        for bytes in [b"12345678".as_slice(), b"123456789".as_slice()] {
            let request = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            let response = Response::new(
                tiny_http::StatusCode(200),
                Vec::new(),
                Cursor::new(bytes),
                None,
                None,
            );
            let _ = request.respond(response);
        }
    });
    let mut cfg = test_config(&closed_port_url(), "", true);
    cfg.data["fetch"]["max_download_bytes"] = json!(8);
    let exact = net::fetch(&endpoint, &cfg, Some(Duration::from_secs(5))).unwrap();
    assert_eq!(exact, b"12345678");
    let error = net::fetch(&endpoint, &cfg, Some(Duration::from_secs(5)))
        .unwrap_err()
        .to_string();
    assert!(error.contains("下载响应超过 8 字节"));
    assert!(
        !error.contains("Content-Length"),
        "the limit must also work without a length header"
    );
    handle.join().unwrap();
}

// ---------------------------------------------------------------------------
// 探测
// ---------------------------------------------------------------------------

#[test]
fn control_probe_reports_fast_for_local_listener() {
    let listener = LocalListener::start();
    let elapsed = net::control_probe(&listener.address.to_string(), Duration::from_millis(500));
    assert!(
        elapsed < 500.0,
        "local probe should be fast, got {elapsed}ms"
    );
    assert!(elapsed >= 0.0);
}

#[test]
fn control_probe_does_not_panic_on_closed_port() {
    let elapsed = net::control_probe(&closed_port_addr().to_string(), Duration::from_millis(300));
    assert!(elapsed.is_finite());
    assert!(elapsed >= 0.0);

    // 非法 target 也不能 panic。
    let elapsed = net::control_probe("no-port", Duration::from_millis(50));
    assert!(elapsed.is_finite());
}

#[test]
fn tcp_probe_rejects_non_public_listener() {
    let listener = LocalListener::start();
    let node = json!({"server": "127.0.0.1", "port": listener.address.port()})
        .as_object()
        .expect("node should be an object")
        .clone();
    assert!(net::tcp_probe(&node, Duration::from_secs(1)).is_none());
    assert_eq!(listener.connection_count(), 0);
}

#[test]
fn fetch_all_reuses_clients_across_sources_and_fallbacks() {
    let origin = MockServer::start(|req| match req.url.as_str() {
        "/a.txt" => (200, "vmess://a\n".into()),
        "/b.txt" => (200, "trojan://b\n".into()),
        _ => (404, "missing".into()),
    });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config(&closed_port_url(), &closed_port_url(), true);
    cfg.root = dir.path().to_path_buf();
    let sources = vec![
        ("a".into(), format!("{}/a.txt", origin.base_url)),
        ("b".into(), format!("{}/b.txt", origin.base_url)),
        ("missing".into(), format!("{}/missing.txt", origin.base_url)),
    ];
    let outdir = dir.path().join("sources");
    let stats = cnodes_core::sources::fetch_all(&cfg, &sources, &outdir, Some(4)).unwrap();
    assert_eq!(stats.ok, 2);
    assert_eq!(stats.fail, 1);
    assert_eq!(
        std::fs::read_to_string(outdir.join("a")).unwrap(),
        "vmess://a\n"
    );
    assert_eq!(
        std::fs::read_to_string(outdir.join("b")).unwrap(),
        "trojan://b\n"
    );
}

#[test]
fn fetch_all_requests_gzip_and_decompresses_within_limits() {
    use std::io::Write;

    let payload = "vmess://demo-node-line\n".repeat(200);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(payload.as_bytes()).unwrap();
    let compressed = encoder.finish().unwrap();
    assert!(compressed.len() < payload.len());

    let server = Server::http("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", server.server_addr());
    let saw_gzip = Arc::new(AtomicBool::new(false));
    let saw_gzip_thread = Arc::clone(&saw_gzip);
    let body_for_server = compressed.clone();
    let handle = thread::spawn(move || {
        let request = server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let accepted = header(&request, "Accept-Encoding")
            .is_some_and(|v| v.to_ascii_lowercase().contains("gzip"));
        saw_gzip_thread.store(accepted, Ordering::SeqCst);
        let response = Response::from_data(body_for_server)
            .with_status_code(200)
            .with_header(Header::from_bytes("Content-Encoding", "gzip").unwrap());
        let _ = request.respond(response);
    });

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config(&closed_port_url(), "", false);
    cfg.root = dir.path().to_path_buf();
    let sources = vec![("gz".to_string(), format!("{base_url}/sub.txt"))];
    let outdir = dir.path().join("sources");
    let stats = cnodes_core::sources::fetch_all(&cfg, &sources, &outdir, Some(1)).unwrap();
    handle.join().unwrap();

    assert!(
        saw_gzip.load(Ordering::SeqCst),
        "fetch_file must send Accept-Encoding: gzip"
    );
    assert_eq!(stats.ok, 1);
    assert_eq!(std::fs::read_to_string(outdir.join("gz")).unwrap(), payload);
    let index: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("sources.index.json")).unwrap())
            .unwrap();
    let downloaded = index[0]["downloaded_bytes"].as_u64().unwrap();
    let written = index[0]["written_bytes"].as_u64().unwrap();
    assert_eq!(downloaded, compressed.len() as u64);
    assert_eq!(written, payload.len() as u64);
    assert!(downloaded < written);
}

#[test]
fn total_deadline_is_shared_across_fetch_routes() {
    let slow = |_: &SeenRequest| {
        thread::sleep(Duration::from_millis(200));
        (503, String::new())
    };
    let proxy = MockServer::start(slow);
    let origin = MockServer::start(|_| {
        thread::sleep(Duration::from_millis(300));
        (200, "late".into())
    });
    let mut cfg = test_config(&origin.base_url, &proxy.base_url, true);
    cfg.data["fetch"]["total_timeout_ms"] = json!(350);
    let err = net::fetch(&origin.base_url, &cfg, Some(Duration::from_secs(2))).unwrap_err();
    assert!(err.to_string().contains("超时"), "{err}");
    cfg.data["fetch"]["total_timeout_ms"] = json!(0);
    assert_eq!(
        net::fetch(&origin.base_url, &cfg, Some(Duration::from_secs(2))).unwrap(),
        b"late"
    );
}

#[test]
fn fetch_enforces_total_timeout_on_slow_drip_response() {
    use std::io::{Read, Write};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0u8; 1024];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.read(&mut req_buf);
            let head = b"HTTP/1.1 200 OK\r\nContent-Length: 320\r\nConnection: close\r\n\r\n";
            if stream.write_all(head).is_ok() {
                for _ in 0..40 {
                    if stop_thread.load(Ordering::SeqCst) {
                        break;
                    }
                    if stream.write_all(b"12345678").is_err() || stream.flush().is_err() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    });

    // 直连优先指向慢速滴流服务器，代理指向关闭端口快速失败，验证总时长硬 deadline 生效。
    let cfg = test_config(&closed_port_url(), &closed_port_url(), false);
    let started = std::time::Instant::now();
    let err = net::fetch(
        &format!("http://{addr}/drip"),
        &cfg,
        Some(Duration::from_millis(250)),
    )
    .unwrap_err()
    .to_string();
    let elapsed = started.elapsed();
    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();

    assert!(err.contains("超时"), "expected timeout error, got: {err}");
    assert!(
        elapsed < Duration::from_millis(1200),
        "slow drip should abort near 250ms total timeout, elapsed={elapsed:?}"
    );
}

#[test]
fn fetch_short_circuits_direct_fallback_on_proxy_404_and_410() {
    for code in [404u16, 410u16] {
        let proxy = MockServer::start(move |_| (code, "gone".to_string()));
        let target = MockServer::start(|_| (200, "should-not-hit".to_string()));
        let cfg = test_config(&closed_port_url(), &proxy.base_url, true);
        let url = format!("{}/feed", target.base_url);
        let err = net::fetch(&url, &cfg, Some(Duration::from_secs(5)))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&format!("proxy:HTTP {code}")),
            "unexpected error for {code}: {err}"
        );
        assert_eq!(proxy.requests().len(), 1);
        assert!(
            target.requests().is_empty(),
            "proxy HTTP {code} must not fall back to direct"
        );
    }

    // 代理返回 403 / 503 时仍必须回退直连。
    for code in [403u16, 503u16] {
        let proxy = MockServer::start(move |_| (code, "blocked".to_string()));
        let target = MockServer::start(|_| (200, "ok-direct".to_string()));
        let cfg = test_config(&closed_port_url(), &proxy.base_url, true);
        let url = format!("{}/feed", target.base_url);
        let body = net::fetch(&url, &cfg, Some(Duration::from_secs(5)))
            .expect("proxy 403/503 should fall back to direct");
        assert_eq!(body, b"ok-direct");
        assert_eq!(proxy.requests().len(), 1);
        assert_eq!(target.requests().len(), 1);
    }
}

#[test]
fn fetch_blocks_unsafe_redirects_end_to_end_and_stops_fallback() {
    let secret = MockServer::start(|_| (200, "secret-controller".to_string()));
    let secret_port = secret
        .base_url
        .rsplit(':')
        .next()
        .unwrap()
        .parse::<u16>()
        .unwrap();

    for location in [
        format!("http://127.0.0.1:{secret_port}/configs"),
        format!("http://localhost:{secret_port}/configs"),
        "http://0.1.2.3/internal".to_string(),
        "http://192.168.1.1/admin".to_string(),
    ] {
        let server = Server::http("127.0.0.1:0").unwrap();
        let proxy_url = format!("http://{}", server.server_addr());
        let loc_bg = location.clone();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let handle = thread::spawn(move || {
            if let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(5)) {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let resp = Response::empty(302)
                    .with_header(Header::from_bytes("Location", loc_bg.as_str()).unwrap());
                let _ = req.respond(resp);
            }
        });
        let cfg = test_config(&closed_port_url(), &proxy_url, true);
        let err = net::fetch(
            "http://public.invalid/sub",
            &cfg,
            Some(Duration::from_secs(5)),
        )
        .unwrap_err()
        .to_string();
        handle.join().unwrap();
        assert!(
            err.contains("不安全的重定向"),
            "redirect to {location} should fail as unsafe redirect, got: {err}"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(
            !err.contains("direct:"),
            "unsafe redirect on proxy must be terminal without falling back to direct: {err}"
        );
    }
    assert!(
        secret.requests().is_empty(),
        "internal target must never receive redirected traffic"
    );

    // 直连回环来源重定向到非回环私网仍必须拦截，但同回环跳转到 localhost 允许通过。
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let port = addr.port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(20)) else {
                continue;
            };
            let resp = match req.url() {
                "/to-lan" => Response::from_string("")
                    .with_status_code(302)
                    .with_header(Header::from_bytes("Location", "http://192.168.1.1/").unwrap()),
                "/to-localhost" => Response::from_string("").with_status_code(302).with_header(
                    Header::from_bytes("Location", format!("http://localhost:{port}/final"))
                        .unwrap(),
                ),
                "/final" => Response::from_string("loopback-ok").with_status_code(200),
                _ => Response::from_string("").with_status_code(404),
            };
            let _ = req.respond(resp);
        }
    });
    let cfg = test_config(&closed_port_url(), "", false);
    let lan_err = net::fetch(
        &format!("http://{addr}/to-lan"),
        &cfg,
        Some(Duration::from_secs(5)),
    )
    .unwrap_err()
    .to_string();
    assert!(lan_err.contains("不安全的重定向"), "{lan_err}");

    let body = net::fetch(
        &format!("http://{addr}/to-localhost"),
        &cfg,
        Some(Duration::from_secs(5)),
    )
    .expect("loopback -> localhost redirect should work via SafeDirectDnsResolver");
    assert_eq!(body, b"loopback-ok");

    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap();
}
