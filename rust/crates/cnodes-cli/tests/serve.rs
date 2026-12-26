//! `serve` 的黑盒 e2e：启动真实二进制，用 HTTP 请求验证静态服务。
//!
//! 使用 `127.0.0.1` 的临时端口（不是 59192），测试结束即杀掉子进程。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("分配临时端口");
    listener.local_addr().expect("读取临时端口").port()
}

fn http_get(port: u16, path: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("连接服务");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("设置读超时");
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).expect("发送请求");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("读取响应");
    String::from_utf8_lossy(&raw).to_string()
}

fn wait_until_listening(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        // A single blocking Windows connect can exceed the entire startup deadline.
        let addr = ([127, 0, 0, 1], port).into();
        if TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("服务在 10 秒内没有开始监听 {port}");
}

#[test]
fn serve_static_files_and_reject_traversal() {
    let dir = tempfile::tempdir().expect("创建服务目录");
    std::fs::write(dir.path().join("shadowrocket-sub.txt"), "hello-sub\n").expect("写订阅");
    std::fs::write(dir.path().join("index.html"), "<html>ok</html>").expect("写首页");

    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_cnodes"))
        .env("CNODES_ROOT", dir.path())
        .env_remove("CNODES_CONFIG")
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--bind",
            "127.0.0.1",
            "--token",
            "",
            "--dir",
            dir.path().to_str().expect("临时目录路径"),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动 cnodes serve");
    let _guard = ChildGuard(child);
    wait_until_listening(port);

    let sub = http_get(port, "/shadowrocket-sub.txt");
    assert!(sub.contains("200"), "订阅应返回 200：{sub}");
    assert!(sub.contains("hello-sub"), "订阅内容应原样返回：{sub}");

    let index = http_get(port, "/");
    assert!(index.contains("200"), "首页应返回 200：{index}");
    assert!(index.contains("ok"), "首页内容应原样返回：{index}");

    let traversal = http_get(port, "/../Cargo.toml");
    assert!(
        !traversal.contains("200"),
        "目录遍历必须被拒绝：{traversal}"
    );

    let run = tempfile::tempdir().unwrap();
    let verified = run.path().join("verified.json");
    let node = |password: &str, port: u16, delay: u16| {
        format!(
            r#"{{"name":"test","type":"trojan","server":"example.com","port":{port},"password":"{password}","_https_ok":true,"_best":{delay},"_exit":"HK"}}"#
        )
    };
    let publish = || {
        Command::new(env!("CARGO_BIN_EXE_cnodes"))
            .env("CNODES_ROOT", run.path())
            .arg("build-phone")
            .arg("--run")
            .arg(run.path())
            .arg("--out")
            .arg(dir.path())
            .output()
            .unwrap()
    };
    let first = node("first", 443, 100);
    std::fs::write(&verified, format!("[{first}]")).unwrap();
    let built = publish();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stdout)
    );
    let current = cnodes_core::phone_output::active_dir(dir.path()).unwrap();
    assert_ne!(current, dir.path());
    let first_sub = std::fs::read_to_string(current.join("shadowrocket-sub.txt")).unwrap();
    let first_qr = std::fs::read(current.join("01-trojan.png")).unwrap();
    assert!(http_get(port, "/shadowrocket-sub.txt").contains(first_sub.trim()));
    assert!(http_get(port, "/.cnodes-current").starts_with("HTTP/1.1 403"));
    assert!(http_get(port, "/.cnodes-generations/").starts_with("HTTP/1.1 403"));

    let second = node("second", 443, 100);
    let oversized = node(&"p".repeat(10_000), 8443, 200);
    std::fs::write(&verified, format!("[{second},{oversized}]")).unwrap();
    assert!(!publish().status.success());
    assert_eq!(
        cnodes_core::phone_output::active_dir(dir.path()).unwrap(),
        current
    );
    assert_eq!(
        std::fs::read(current.join("01-trojan.png")).unwrap(),
        first_qr
    );
    assert!(http_get(port, "/shadowrocket-sub.txt").contains(first_sub.trim()));

    std::fs::write(&verified, format!("[{second}]")).unwrap();
    assert!(publish().status.success());
    let next = cnodes_core::phone_output::active_dir(dir.path()).unwrap();
    assert_ne!(next, current);
    let next_sub = std::fs::read_to_string(next.join("shadowrocket-sub.txt")).unwrap();
    assert_ne!(first_sub, next_sub);
    assert!(http_get(port, "/shadowrocket-sub.txt").contains(next_sub.trim()));
}

#[test]
fn serve_enforces_token_and_handles_concurrent_requests() {
    let dir = tempfile::tempdir().expect("创建服务目录");
    std::fs::write(dir.path().join("shadowrocket-sub.txt"), "secret-sub-body\n").expect("写订阅");
    std::fs::write(dir.path().join("index.html"), "<html>secret-ok</html>").expect("写首页");
    std::fs::write(dir.path().join(".cnodes-token"), "tok_12345678").expect("写令牌文件");

    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_cnodes"))
        .env("CNODES_ROOT", dir.path())
        .env_remove("CNODES_CONFIG")
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--bind",
            "127.0.0.1",
            "--dir",
            dir.path().to_str().expect("临时目录路径"),
            "--token",
            "tok_12345678",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动带令牌的 cnodes serve");
    let _guard = ChildGuard(child);
    wait_until_listening(port);

    for unauth in [
        "/shadowrocket-sub.txt",
        "/",
        "/wrong_tok/shadowrocket-sub.txt",
    ] {
        let resp = http_get(port, unauth);
        assert!(
            resp.starts_with("HTTP/1.1 401"),
            "{unauth} 未授权必须返回 401：{resp}"
        );
    }

    let priv_file = http_get(port, "/tok_12345678/.cnodes-token");
    assert!(
        priv_file.starts_with("HTTP/1.1 403"),
        "私有文件必须返回 403：{priv_file}"
    );

    let redir = http_get(port, "/tok_12345678");
    assert!(
        redir.starts_with("HTTP/1.1 301") && redir.contains("Location: /tok_12345678/"),
        "令牌根目录无斜杠应 301 重定向：{redir}"
    );

    let sub = http_get(port, "/tok_12345678/shadowrocket-sub.txt");
    assert!(sub.starts_with("HTTP/1.1 200"), "{sub}");
    assert!(sub.contains("secret-sub-body"), "{sub}");
    assert!(sub.contains("Cache-Control: no-store"), "{sub}");
    assert!(sub.contains("X-Content-Type-Options: nosniff"), "{sub}");

    let index = http_get(port, "/tok_12345678/");
    assert!(index.starts_with("HTTP/1.1 200"), "{index}");
    assert!(index.contains("secret-ok"), "{index}");

    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let resp = http_get(port, "/tok_12345678/shadowrocket-sub.txt");
                    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
                    assert!(resp.contains("secret-sub-body"), "{resp}");
                })
            })
            .collect();
        for h in handles {
            h.join().expect("并发请求线程不应 panic");
        }
    });
}

#[test]
fn serve_enforces_token_auth_and_handles_concurrent_requests() {
    let dir = tempfile::tempdir().expect("创建服务目录");
    std::fs::write(dir.path().join("shadowrocket-sub.txt"), "secret-sub\n").expect("写订阅");
    std::fs::write(
        dir.path().join("clash.yaml"),
        "mixed-port: 7890\nproxies: []\n",
    )
    .expect("写 clash.yaml");
    std::fs::write(dir.path().join("index.html"), "<html>secret</html>").expect("写首页");
    let config_dir = dir.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let port = free_port();
    std::fs::write(
        config_dir.join("settings.yaml"),
        format!("schema_version: 2\nphone:\n  port: {port}\n  host: 127.0.0.1\n  token: auto\n"),
    )
    .unwrap();

    let child = Command::new(env!("CARGO_BIN_EXE_cnodes"))
        .env("CNODES_ROOT", dir.path())
        .env_remove("CNODES_CONFIG")
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--bind",
            "127.0.0.1",
            "--dir",
            dir.path().to_str().expect("临时目录路径"),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动带令牌的 cnodes serve");
    let _guard = ChildGuard(child);
    wait_until_listening(port);

    let token_path = dir.path().join(".cnodes-token");
    for _ in 0..50 {
        if token_path.is_file() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let token = std::fs::read_to_string(&token_path)
        .expect("phone.token=auto 应落盘 .cnodes-token")
        .trim()
        .to_string();
    assert_eq!(token.len(), 32);

    assert!(http_get(port, "/shadowrocket-sub.txt").starts_with("HTTP/1.1 401"));
    assert!(http_get(port, "/clash.yaml").starts_with("HTTP/1.1 401"));
    assert!(http_get(port, "/wrong-token/shadowrocket-sub.txt").starts_with("HTTP/1.1 401"));
    assert!(http_get(port, &format!("/{token}/.cnodes-token")).starts_with("HTTP/1.1 403"));
    assert!(http_get(port, &format!("/{token}")).starts_with("HTTP/1.1 301"));

    let ok = http_get(port, &format!("/{token}/shadowrocket-sub.txt"));
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    assert!(ok.contains("secret-sub"), "{ok}");
    assert!(ok.contains("Cache-Control: no-store"), "{ok}");
    assert!(ok.contains("X-Content-Type-Options: nosniff"), "{ok}");

    let clash = http_get(port, &format!("/{token}/clash.yaml"));
    assert!(clash.starts_with("HTTP/1.1 200"), "{clash}");
    assert!(clash.contains("mixed-port: 7890"), "{clash}");
    assert!(clash.contains("profile-update-interval: 24"), "{clash}");
    assert!(
        clash.contains("Content-Disposition: inline; filename=\"clash-eval.yaml\""),
        "{clash}"
    );

    let clash_alias = http_get(port, &format!("/{token}/clash-meta.yaml"));
    assert!(clash_alias.starts_with("HTTP/1.1 200"), "{clash_alias}");
    assert!(clash_alias.contains("mixed-port: 7890"), "{clash_alias}");
    assert!(
        clash_alias.contains("profile-update-interval: 24"),
        "{clash_alias}"
    );

    let index = http_get(port, &format!("/{token}/"));
    assert!(index.starts_with("HTTP/1.1 200"), "{index}");
    assert!(index.contains("secret"), "{index}");

    // 多线程并发拉取验证无死锁与完整响应。
    let handles: Vec<_> = (0..12)
        .map(|_| {
            let path = format!("/{token}/shadowrocket-sub.txt");
            std::thread::spawn(move || http_get(port, &path))
        })
        .collect();
    for handle in handles {
        let resp = handle.join().unwrap();
        assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
        assert!(resp.contains("secret-sub"));
    }

    let status_out = Command::new(env!("CARGO_BIN_EXE_cnodes"))
        .env("CNODES_ROOT", dir.path())
        .env_remove("CNODES_CONFIG")
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
}

#[test]
fn lan_serve_migrates_empty_token_once_and_rejects_old_urls() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("output/shadowrocket");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(
        output.join("shadowrocket-sub.txt"),
        "c3M6Ly9maXh0dXJlLmV4YW1wbGU=\n",
    )
    .unwrap();
    std::fs::write(
        output.join("clash.yaml"),
        "proxies: []
",
    )
    .unwrap();
    let config_dir = dir.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config = config_dir.join("settings.yaml");
    let port = free_port();
    std::fs::write(
        &config,
        format!(
            "schema_version: 2\nphone:
  port: {port}
  host: 127.0.0.1
  token: ''
paths:
  output: {}
",
            dir.path().join("different").display()
        ),
    )
    .unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_cnodes"))
        .env("CNODES_ROOT", dir.path())
        .env_remove("CNODES_CONFIG")
        .args([
            "--config",
            config.to_str().unwrap(),
            "serve",
            "--dir",
            output.to_str().unwrap(),
            "--port",
            &port.to_string(),
            "--bind",
            "0.0.0.0",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut guard = ChildGuard(child);
    wait_until_listening(port);
    assert!(http_get(port, "/shadowrocket-sub.txt").starts_with("HTTP/1.1 401"));
    let token = std::fs::read_to_string(output.join(".cnodes-token")).unwrap();
    assert!(http_get(port, &format!("/{token}/shadowrocket-sub.txt")).starts_with("HTTP/1.1 200"));
    assert!(std::fs::read_to_string(&config)
        .unwrap()
        .contains("token: auto"));
    assert!(config_dir.join("settings.yaml.pre-token.bak").is_file());
    guard.0.kill().ok();
    let _ = guard.0.wait();
    let child2 = Command::new(env!("CARGO_BIN_EXE_cnodes"))
        .env("CNODES_ROOT", dir.path())
        .env_remove("CNODES_CONFIG")
        .args([
            "--config",
            config.to_str().unwrap(),
            "serve",
            "--dir",
            output.to_str().unwrap(),
            "--port",
            &port.to_string(),
            "--bind",
            "127.0.0.1",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _guard2 = ChildGuard(child2);
    wait_until_listening(port);
    assert_eq!(
        std::fs::read_to_string(output.join(".cnodes-token")).unwrap(),
        token
    );
    assert!(http_get(port, &format!("/{token}/shadowrocket-sub.txt")).starts_with("HTTP/1.1 200"));
    let active = cnodes_core::phone_output::active_dir(&output).unwrap();
    assert!(std::fs::read_to_string(active.join("index.html"))
        .unwrap()
        .contains(&token));
}
