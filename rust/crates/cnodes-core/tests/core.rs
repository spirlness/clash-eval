//! `cnodes_core::core` 的 E2E 测试：用真实 mihomo 校验 `-t` 剔除与临时内核生命周期。
//!
//! 只写 `tempfile` 临时目录；不触碰 `data/`、`output/`、`config/settings.yaml`。
//! 需要本机 `verge-mihomo.exe`；`Country.mmdb` 从主检出的 `coretest/` 只读复制。

use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cnodes_core::config;
use cnodes_core::core::{build_config, fix_subscription, run_config_test, TempCore};
use cnodes_core::types::{Config, Node};
use cnodes_core::util::{dump_yaml, load_yaml};
use serde_json::{json, Value};

const MIHOMO: &str = r"C:\Program Files\Clash Verge\verge-mihomo.exe";

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/core")
        .join(name)
}

fn prepare_coretest_dir(dir: &Path) {
    let source = std::env::var_os("CNODES_TEST_COUNTRY_MMDB")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../coretest/Country.mmdb")
        });
    std::fs::create_dir_all(dir).unwrap();
    std::fs::copy(source, dir.join("Country.mmdb")).expect("Full requires Country.mmdb");
}

/// 同时预留 `count` 个互不相同的本地端口，返回后即刻释放。
fn free_ports(count: usize) -> Vec<u16> {
    let mut listeners = Vec::with_capacity(count);
    let mut udps = Vec::with_capacity(count);
    for port in 20000..49152 {
        if listeners.len() == count {
            break;
        }
        let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else {
            continue;
        };
        if let Ok(udp) = UdpSocket::bind(("127.0.0.1", port)) {
            listeners.push(listener);
            udps.push(udp);
        }
    }
    assert_eq!(
        listeners.len(),
        count,
        "无法找到同时支持 TCP/UDP 的测试端口"
    );
    let ports = listeners
        .iter()
        .map(|listener| listener.local_addr().expect("读取临时端口").port())
        .collect();
    drop(listeners);
    drop(udps);
    ports
}

fn test_config(root: &Path, port: u16, mixed_port: u16) -> Config {
    let mut data = config::defaults();
    data["clash"]["exe"] =
        json!(std::env::var("CNODES_TEST_MIHOMO").unwrap_or_else(|_| MIHOMO.into()));
    data["paths"]["coretest"] = json!(root.join("coretest").to_string_lossy());
    data["temp_core"]["port"] = json!(port);
    data["temp_core"]["mixed_port"] = json!(mixed_port);
    Config {
        data,
        source: None,
        root: root.to_path_buf(),
        settings: cnodes_core::schema::Settings::default(),
    }
}

fn socks_node(name: &str, port: u16) -> Node {
    json!({"name": name, "type": "socks5", "server": "127.0.0.1", "port": port})
        .as_object()
        .cloned()
        .expect("节点必须是对象")
}

fn wait_port_open(port: u16, timeout: Duration) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + timeout;
    loop {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_port_closed(port: u16, timeout: Duration) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + timeout;
    loop {
        match TcpStream::connect_timeout(&addr, Duration::from_millis(200)) {
            Err(_) => return true,
            Ok(stream) => drop(stream),
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn temp_core_rejects_occupied_ports_without_starting_mihomo() {
    for occupied_controller in [true, false] {
        let tmp = tempfile::tempdir().expect("临时目录");
        let controller = TcpListener::bind("127.0.0.1:0").expect("占用控制器端口");
        let mixed = TcpListener::bind("127.0.0.1:0").expect("占用 mixed 端口");
        let (port, mixed_port) = if occupied_controller {
            (
                controller.local_addr().unwrap().port(),
                mixed.local_addr().unwrap().port(),
            )
        } else {
            let unused = free_ports(1)[0];
            (unused, mixed.local_addr().unwrap().port())
        };
        let mut cfg = test_config(tmp.path(), port, mixed_port);
        // 故意使用不存在的内核：占用预检必须在 spawn 前失败，不依赖本机安装。
        cfg.data["clash"]["exe"] = json!(tmp.path().join("missing-mihomo.exe"));
        let err = TempCore::new(
            &cfg,
            vec![socks_node("ok", 1080)],
            "occupied",
            tmp.path(),
            &tmp.path().join("core.log"),
            false,
        )
        .and_then(|mut core| core.start())
        .expect_err("任一端口被占用都必须拒绝启动");
        assert!(err.to_string().contains("端口"), "错误应定位端口：{err}");
        assert!(err.to_string().contains("占用") || err.to_string().contains("不可用"));
    }
}

#[test]
fn temp_core_rejects_zero_port_before_spawn() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let mut cfg = test_config(tmp.path(), 0, 9302);
    cfg.data["clash"]["exe"] = json!(tmp.path().join("missing-mihomo.exe"));
    let err = TempCore::new(
        &cfg,
        vec![socks_node("ok", 1080)],
        "zero",
        tmp.path(),
        &tmp.path().join("core.log"),
        false,
    )
    .and_then(|mut core| core.start())
    .expect_err("端口 0 必须在启动前被拒绝");
    assert!(err.to_string().contains("不能为 0"), "{err}");
}

#[test]
fn temp_core_api_rejects_closed_or_unstarted_instance() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let ports = free_ports(2);
    let cfg = test_config(tmp.path(), ports[0], ports[1]);
    let mut core = TempCore::new(
        &cfg,
        vec![socks_node("ok", 1080)],
        "identity",
        tmp.path(),
        &tmp.path().join("core.log"),
        false,
    )
    .expect("创建未启动实例");
    assert!(core.api("/version", "GET", None, None).is_err());
    core.close();
    assert!(core.api("/version", "GET", None, None).is_err());
}

#[test]
fn temp_core_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TempCore>();
}

/// `build_config` 的键顺序与取值必须与预期配置形状一致。
#[test]
fn build_config_matches_python_shape() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let mut cfg = test_config(tmp.path(), 9301, 9302);
    cfg.data["temp_core"]["secret"] = json!("x");
    let nodes = vec![socks_node("a", 1080), socks_node("b", 1081)];
    let value = build_config(&cfg, &nodes).expect("build_config 应成功");

    assert_eq!(value["mixed-port"], json!(9302));
    assert_eq!(value["allow-lan"], json!(false));
    assert_eq!(value["mode"], json!("global"));
    assert_eq!(value["log-level"], json!("warning"));
    assert_eq!(value["external-controller"], json!("127.0.0.1:9301"));
    assert_eq!(value["secret"], json!("x"));
    assert_eq!(
        value["proxies"],
        json!([nodes[0].clone(), nodes[1].clone()])
    );
    assert_eq!(
        value["proxy-groups"],
        json!([{"name": "GLOBAL", "type": "select", "proxies": ["a", "b"]}])
    );
    assert_eq!(value["rules"], json!(["MATCH,DIRECT"]));
    assert_eq!(
        value
            .as_object()
            .expect("配置必须是对象")
            .keys()
            .collect::<Vec<_>>(),
        vec![
            "mixed-port",
            "allow-lan",
            "mode",
            "log-level",
            "external-controller",
            "secret",
            "proxies",
            "proxy-groups",
            "rules",
        ]
    );
}

#[test]
fn temp_core_generates_distinct_random_secrets_by_default() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let ports = free_ports(4);
    let cfg_a = test_config(tmp.path(), ports[0], ports[1]);
    let cfg_b = test_config(tmp.path(), ports[2], ports[3]);
    let core_a = TempCore::new(
        &cfg_a,
        vec![socks_node("a", 1080)],
        "a",
        tmp.path(),
        &tmp.path().join("a.log"),
        false,
    )
    .expect("创建实例 A");
    let core_b = TempCore::new(
        &cfg_b,
        vec![socks_node("b", 1081)],
        "b",
        tmp.path(),
        &tmp.path().join("b.log"),
        false,
    )
    .expect("创建实例 B");
    assert_eq!(core_a.secret().len(), 32);
    assert_eq!(core_b.secret().len(), 32);
    assert_ne!(core_a.secret(), "x");
    assert_ne!(core_a.secret(), core_b.secret());
}

/// `max_rounds=0` 时不做任何剔除，直接报「超过上限」（与 Python 一致）。
#[test]
fn fix_subscription_round_limit_errors() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let ports = free_ports(2);
    let cfg = test_config(tmp.path(), ports[0], ports[1]);
    let mut data = json!({"proxies": [], "proxy-groups": []});

    let err = fix_subscription(&cfg, &mut data, tmp.path(), "limit", 0)
        .expect_err("max_rounds=0 必须报错");
    assert!(err.to_string().contains("剔除节点超过上限"));
}

/// E2E：`fix_subscription` 用 `mihomo -t` 删除非法节点、同步分组，最终配置通过校验。
#[test]
#[ignore = "需要本机 mihomo 与 Country.mmdb"]
fn fix_subscription_drops_invalid_proxy_and_groups() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let ports = free_ports(2);
    let cfg = test_config(tmp.path(), ports[0], ports[1]);
    prepare_coretest_dir(&tmp.path().join("coretest"));

    let mut data = load_yaml(&fixture_path("subscription-invalid.yaml")).expect("读取 fixture");
    let workdir = tmp.path().join("work");
    let dropped =
        fix_subscription(&cfg, &mut data, &workdir, "test", 60).expect("剔除非法节点后应通过 -t");

    assert_eq!(dropped, vec!["e2e-bad".to_string()]);
    let proxies = data["proxies"].as_array().expect("proxies 数组");
    assert_eq!(proxies.len(), 1);
    assert_eq!(proxies[0]["name"], json!("e2e-good"));

    let groups = data["proxy-groups"].as_array().expect("proxy-groups 数组");
    assert_eq!(groups.len(), 1, "只含非法节点的空分组应被删除");
    assert_eq!(groups[0]["name"], json!("GLOBAL"));
    assert_eq!(groups[0]["proxies"], json!(["e2e-good"]));

    let check_path = workdir.join("check-test.yaml");
    assert!(check_path.exists(), "应写出 -t 用的临时配置");

    let final_path = tmp.path().join("final.yaml");
    dump_yaml(&final_path, &data).expect("写最终配置");
    let (ok, msg) = run_config_test(
        &cfg,
        &final_path,
        Some(&tmp.path().join("coretest")),
        Duration::from_secs(60),
    );
    assert!(ok, "最终配置应通过 mihomo -t：{msg}");
}

/// E2E：临时内核 prepare 剔除非法节点 → 启动 → `/version` → delay → close 后进程退出。
#[test]
#[ignore = "需要本机 mihomo 与 Country.mmdb"]
fn temp_core_prepares_starts_serves_api_and_closes() {
    let tmp = tempfile::tempdir().expect("临时目录");
    prepare_coretest_dir(&tmp.path().join("coretest"));
    let ports = free_ports(4);
    let (port, mixed_port, unused, bad_server) = (ports[0], ports[1], ports[2], ports[3]);
    let cfg = test_config(tmp.path(), port, mixed_port);

    let mut bad = socks_node("bad", bad_server);
    bad.insert("type".to_string(), json!("nope"));
    let nodes = vec![socks_node("ok", unused), bad];

    let log_path = tmp.path().join("logs").join("temp-core.log");
    let mut core =
        TempCore::ready(&cfg, nodes, "e2e", tmp.path(), &log_path).expect("临时内核应能启动");

    assert_eq!(core.dropped(), &["bad".to_string()]);
    assert_eq!(core.nodes().len(), 1);
    assert_eq!(core.nodes()[0]["name"], json!("ok"));

    assert!(core.pid().is_some(), "启动后应保留本次子进程 PID");
    let version = core
        .api("/version", "GET", None, Some(Duration::from_secs(5)))
        .expect("启动后 /version 应可达");
    let parsed: Value = serde_json::from_str(&version).expect("/version 返回 JSON");
    assert!(
        parsed.get("version").is_some(),
        "/version 响应缺少 version：{version}"
    );

    core.api("/proxies/GLOBAL", "PUT", Some(&json!({"name":"ok"})), None)
        .unwrap();
    let current: Value =
        serde_json::from_str(&core.api("/proxies/GLOBAL", "GET", None, None).unwrap()).unwrap();
    assert_eq!(current["now"], "ok");
    assert!(
        wait_port_open(mixed_port, Duration::from_secs(5)),
        "启动后混合端口 {mixed_port} 未就绪"
    );
    let (delays, best) = core.delay("ok", 1, 1000).expect("delay 请求失败");
    assert_eq!(delays.len(), 1);
    assert_eq!(best, -1, "不可达节点的延迟应为 -1：{delays:?}");

    core.close();
    assert!(
        core.api("/version", "GET", None, Some(Duration::from_secs(1)))
            .is_err(),
        "close 后控制器 API 不应可达"
    );
    assert!(
        wait_port_closed(port, Duration::from_secs(5)),
        "close 后控制器端口仍可连接"
    );
    assert!(
        wait_port_closed(mixed_port, Duration::from_secs(5)),
        "close 后混合端口仍可连接"
    );
    let log_len = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
    assert!(log_len > 0, "内核日志应写入 {log_path:?}");
}

fn spawn_fake_upstream_proxy(
    tag: &'static str,
) -> (
    u16,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    std::thread::JoinHandle<()>,
) {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定模拟上游代理");
    listener.set_nonblocking(true).expect("设置非阻塞");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            std::thread::spawn(move || {
                // Accepted sockets inherit nonblocking mode on Windows.
                stream.set_nonblocking(false).unwrap();
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).is_err() || req_line.is_empty() {
                    return;
                }
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                        break;
                    }
                }
                if req_line.starts_with("CONNECT ") {
                    let _ = stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
                    let _ = stream.flush();
                    // Mihomo tunnels plain HTTP through CONNECT as well. Respond to
                    // the inner GET, while keeping TLS delay probes local.
                    let mut method = [0u8; 4];
                    if std::io::Read::read_exact(&mut reader, &mut method).is_err()
                        || &method != b"GET "
                    {
                        return;
                    }
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                            break;
                        }
                    }
                }
                let body = tag.as_bytes();
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            });
        }
    });
    (port, stop, handle)
}

/// E2E：真实 mihomo 在 `mode: rule` + `listeners` + `IN-USER` 下并发隔离路由（含剔除非法节点后映射重建、407/403 拒绝与 delay 兼容）。
#[test]
#[ignore = "需要本机 mihomo 与 Country.mmdb"]
fn temp_core_direct_in_user_routes_concurrently_without_crosstalk() {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    let tmp = tempfile::tempdir().expect("临时目录");
    prepare_coretest_dir(&tmp.path().join("coretest"));
    let ports = free_ports(2);
    let (port, mixed_port) = (ports[0], ports[1]);
    let mut cfg = test_config(tmp.path(), port, mixed_port);
    cfg.data["temp_core"]["routing_mode"] = json!("direct");

    let (up_a, stop_a, th_a) = spawn_fake_upstream_proxy("upstream-A");
    let (up_b, stop_b, th_b) = spawn_fake_upstream_proxy("upstream-B");

    let http_node = |name: &str, p: u16| -> Node {
        json!({"name": name, "type": "http", "server": "127.0.0.1", "port": p})
            .as_object()
            .cloned()
            .unwrap()
    };
    let mut bad = socks_node("bad", up_a);
    bad.insert("type".to_string(), json!("nope"));
    // 故意把 bad 放在中间，验证剔除后 route_users 索引重建无偏移。
    let nodes = vec![
        http_node("a0", up_a),
        bad,
        http_node("b0", up_b),
        http_node("a1", up_a),
        http_node("b1", up_b),
    ];

    let log_path = tmp.path().join("logs").join("temp-core-direct.log");
    let mut core = TempCore::for_probe(&cfg, nodes, "direct-e2e", tmp.path(), &log_path, true)
        .expect("直连路由临时内核应能准备成功");
    assert!(core.direct_routing());
    assert_eq!(core.dropped(), &["bad".to_string()]);
    core.start().expect("直连路由临时内核应能启动");

    let expected = Arc::new(vec![
        ("a0", "upstream-A", core.route_auth("a0").unwrap()),
        ("b0", "upstream-B", core.route_auth("b0").unwrap()),
        ("a1", "upstream-A", core.route_auth("a1").unwrap()),
        ("b1", "upstream-B", core.route_auth("b1").unwrap()),
    ]);

    // 8 线程并发交替访问 4 个节点，共 320 次请求，零跨节点串用。
    let mut handles = Vec::new();
    for worker in 0..8usize {
        let targets = Arc::clone(&expected);
        handles.push(std::thread::spawn(move || {
            for step in 0..40usize {
                let (name, want, (user, pass)) = &targets[(worker + step) % targets.len()];
                let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{mixed_port}"))
                    .unwrap()
                    .basic_auth(user, pass);
                let client = reqwest::blocking::Client::builder()
                    .no_proxy()
                    .proxy(proxy)
                    .timeout(Duration::from_secs(5))
                    .pool_max_idle_per_host(0)
                    .build()
                    .unwrap();
                let resp = client
                    .get(format!("http://example.invalid/{name}/{worker}-{step}"))
                    .send()
                    .expect("直连路由请求应成功");
                assert_eq!(resp.status().as_u16(), 200);
                let body = resp.text().unwrap();
                assert_eq!(body, *want, "节点 {name} 发生跨节点串用");
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    // 无认证应返回 407，未知用户名应返回 403。
    let no_auth = reqwest::blocking::Client::builder()
        .no_proxy()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{mixed_port}")).unwrap())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    assert_eq!(
        no_auth
            .get("http://example.invalid/noauth")
            .send()
            .unwrap()
            .status()
            .as_u16(),
        407
    );
    let bad_auth = reqwest::blocking::Client::builder()
        .no_proxy()
        .proxy(
            reqwest::Proxy::all(format!("http://127.0.0.1:{mixed_port}"))
                .unwrap()
                .basic_auth("u9999", core.secret()),
        )
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    assert_eq!(
        bad_auth
            .get("http://example.invalid/badauth")
            .send()
            .unwrap()
            .status()
            .as_u16(),
        403
    );

    // mode: rule 下控制器 /proxies/<name>/delay 应正常可用。
    let (delays, _best) = core.delay("a0", 1, 1000).expect("delay 请求不应失败");
    assert_eq!(delays.len(), 1);

    core.close();
    stop_a.store(true, Ordering::Relaxed);
    stop_b.store(true, Ordering::Relaxed);
    let _ = th_a.join();
    let _ = th_b.join();
    assert!(wait_port_closed(port, Duration::from_secs(5)));
    assert!(wait_port_closed(mixed_port, Duration::from_secs(5)));
}
