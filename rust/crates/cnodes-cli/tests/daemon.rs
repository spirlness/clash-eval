//! `cnodes daemon` 黑盒 e2e：验证并发 HTTP 订阅服务、维护闭环、状态快照与优雅退出。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// 轮询状态文件直到包含指定片段（pretty JSON 格式：`"key": value`），超时则返回最后一次内容。
fn wait_status_contains(path: &std::path::Path, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.contains(needle) || Instant::now() >= deadline {
            return text;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("分配临时端口");
    listener.local_addr().expect("读取临时端口").port()
}

fn http_get(port: u16, path: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("连接 daemon HTTP 服务");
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

#[test]
fn daemon_rejects_invalid_cli_tokens_before_listening() {
    let tmp = tempfile::tempdir().unwrap();
    for token in ["bad?query", "bad#fragment", ".", "bad%2fpath", " token "] {
        let output = Command::new(env!("CARGO_BIN_EXE_cnodes"))
            .env("CNODES_ROOT", tmp.path())
            .env_remove("CNODES_CONFIG")
            .args([
                "daemon",
                "--bind",
                "127.0.0.1",
                "--port",
                "0",
                "--max-runs",
                "0",
                "--token",
                token,
            ])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("phone.token"));
        assert!(!tmp.path().join("data/ops/daemon-status.json").exists());
    }
}

#[test]
fn daemon_serves_http_and_exits_cleanly_after_max_runs() {
    let tmp = tempfile::tempdir().expect("创建临时根目录");
    let serve_dir = tmp.path().join("output/shadowrocket");
    std::fs::create_dir_all(&serve_dir).unwrap();
    std::fs::write(serve_dir.join("shadowrocket-sub.txt"), "daemon-sub\n").unwrap();
    std::fs::write(
        serve_dir.join("clash.yaml"),
        "mixed-port: 7890\nproxies: []\n",
    )
    .unwrap();

    // 使用本地未监听的 source（或不可达本地端口快速失败），确保离线可重复且首轮维护快速完成
    let sources_file = tmp.path().join("config/sources.txt");
    std::fs::create_dir_all(sources_file.parent().unwrap()).unwrap();
    let dead_port = free_port();
    std::fs::write(
        &sources_file,
        format!("local-empty http://127.0.0.1:{dead_port}/sub\n"),
    )
    .unwrap();

    let port = free_port();
    let token = "daemon_tok_0123456789";
    let child = Command::new(env!("CARGO_BIN_EXE_cnodes"))
        .env("CNODES_ROOT", tmp.path())
        .env_remove("CNODES_CONFIG")
        .args([
            "daemon",
            "--bind",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--dir",
            serve_dir.to_str().unwrap(),
            "--token",
            token,
            "--interval-hours",
            "1",
            "--no-initial-run",
            "--max-runs",
            "1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("启动 cnodes daemon");
    let mut guard = ChildGuard(Some(child));

    // 等待 HTTP 服务开始监听（间隔 1 小时会先睡一段时间再做 HTTP，实际上在睡眠窗口里我们可以测 HTTP！）
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_ok(),
        "daemon HTTP 服务应在 10 秒内就绪"
    );

    assert!(http_get(port, "/clash.yaml").starts_with("HTTP/1.1 401"));
    let ok = http_get(port, &format!("/{token}/clash.yaml"));
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    assert!(ok.contains("mixed-port: 7890"), "{ok}");
    assert!(ok.contains("profile-update-interval: 24"), "{ok}");

    // 确认状态文件已落盘（此时应处于 sleeping 状态）
    let status_file = tmp.path().join("data/ops/daemon-status.json");
    assert!(status_file.is_file(), "应创建 daemon-status.json");
    let sleeping = wait_status_contains(&status_file, "\"state\": \"sleeping\"");
    assert!(sleeping.contains("\"state\": \"sleeping\""), "{sleeping}");
    assert!(
        sleeping.contains("\"schedule\": \"every 1h\""),
        "{sleeping}"
    );
    if let Some(mut child) = guard.0.take() {
        let _ = child.kill();
        let _ = child.wait();
    }

    // 第二阶段：验证 `--run-on-start --max-runs 1` 能完整跑完 1 轮调度并写入 `state == "stopped"` 后以退出码 0 退出
    let port2 = free_port();
    let missing_sources = tmp.path().join("config/nonexistent-sources.txt");
    let output = Command::new(env!("CARGO_BIN_EXE_cnodes"))
        .env("CNODES_ROOT", tmp.path())
        .env_remove("CNODES_CONFIG")
        .args([
            "daemon",
            "--bind",
            "127.0.0.1",
            "--port",
            &port2.to_string(),
            "--dir",
            serve_dir.to_str().unwrap(),
            "--token",
            token,
            "--run-on-start",
            "--sources",
            missing_sources.to_str().unwrap(),
            "--max-runs",
            "1",
        ])
        .output()
        .expect("运行 --run-on-start --max-runs 1");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "daemon 在 max-runs=1 结束时应以退出码 0 退出：\nstdout={stdout}\nstderr={stderr}"
    );

    let stopped = std::fs::read_to_string(&status_file).unwrap();
    let log = std::fs::read_to_string(tmp.path().join("data/ops/daemon.log")).unwrap();
    for text in [&sleeping[..], &stopped, &log, &stdout, &stderr] {
        assert!(!text.contains(token), "不得在状态或日志中泄露订阅令牌");
    }
    assert!(stopped.contains("/<token>/clash.yaml"));
    assert!(stopped.contains("\"state\": \"stopped\""), "{stopped}");
    assert!(stopped.contains("\"runs_failed\": 1"), "{stopped}");
    assert!(
        tmp.path().join("data/ops/daemon.log").is_file(),
        "应生成 daemon.log"
    );
}

#[cfg(unix)]
#[test]
fn daemon_shuts_down_gracefully_on_sigterm() {
    let tmp = tempfile::tempdir().expect("创建临时根目录");
    let serve_dir = tmp.path().join("output/shadowrocket");
    std::fs::create_dir_all(&serve_dir).unwrap();
    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_cnodes"))
        .env("CNODES_ROOT", tmp.path())
        .env_remove("CNODES_CONFIG")
        .args([
            "daemon",
            "--bind",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--dir",
            serve_dir.to_str().unwrap(),
            "--interval-hours",
            "1",
            "--no-initial-run",
            "--max-runs",
            "1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("启动 cnodes daemon");
    let mut guard = ChildGuard(Some(child));

    let status_file = tmp.path().join("data/ops/daemon-status.json");
    let sleeping = wait_status_contains(&status_file, "\"state\": \"sleeping\"");
    assert!(sleeping.contains("\"state\": \"sleeping\""), "{sleeping}");

    let mut child = guard.0.take().expect("子进程句柄应存在");
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(rc, 0, "发送 SIGTERM 应成功");

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("轮询子进程状态") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("daemon 收到 SIGTERM 后 10 秒内未退出");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(130), "SIGTERM 优雅退出码应为 130");
    let stopped = wait_status_contains(&status_file, "\"state\": \"stopped\"");
    assert!(stopped.contains("\"state\": \"stopped\""), "{stopped}");
}
