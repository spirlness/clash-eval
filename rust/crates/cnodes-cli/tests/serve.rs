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
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("服务在 10 秒内没有开始监听 {port}");
}

#[test]
#[ignore = "需要 U8 的 build_phone::lan_ip/sub_url；合并后由 F4 去掉 ignore"]
fn serve_static_files_and_reject_traversal() {
    let dir = tempfile::tempdir().expect("创建服务目录");
    std::fs::write(dir.path().join("shadowrocket-sub.txt"), "hello-sub\n").expect("写订阅");
    std::fs::write(dir.path().join("index.html"), "<html>ok</html>").expect("写首页");

    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_cnodes"))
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
}
