//! 订阅 HTTP 服务：把手机端产物目录发布到局域网。
//!
//! 与 Python `cnodes/server.py` 对等：静态文件服务，目录请求回落 `index.html`。
//! 订阅路径固定为 `/shadowrocket-sub.txt`；默认端口来自 `phone.port`（59192），
//! 但测试与并行任务必须使用别的端口。

use std::path::{Path, PathBuf};

use anyhow::Result;
use tiny_http::{Header, Request, Response, Server, StatusCode};

use crate::build_phone::{lan_ip, sub_url};
use crate::interrupt;
use crate::types::{Config, ServeArgs};
use crate::util::log;

/// 启动静态服务并阻塞，直到进程被中断。
pub fn serve(cfg: &Config, args: &ServeArgs) -> Result<()> {
    let directory = match args.dir.as_deref() {
        Some(dir) => PathBuf::from(dir),
        None => cfg.path("paths.output", Some("output/shadowrocket"))?,
    };
    std::fs::create_dir_all(&directory)?;

    let port = args
        .port
        .map(i64::from)
        .unwrap_or_else(|| cfg.get_i64("phone.port", 59192));
    let bind = args.bind.as_deref().unwrap_or("0.0.0.0");
    let server = Server::http(format!("{bind}:{port}"))
        .map_err(|err| anyhow::anyhow!("无法监听 {bind}:{port}：{err}"))?;

    install_ctrlc_handler();

    let ip = lan_ip(cfg);
    log(format!("服务目录：{}", directory.display()));
    log(format!("订阅地址：{}", sub_url(cfg)));
    log(format!("二维码页：http://{ip}:{port}/index.html"));
    log("Ctrl-C 停止");

    let root = directory.canonicalize().unwrap_or(directory);
    for request in server.incoming_requests() {
        handle(request, &root);
    }
    Ok(())
}

/// Ctrl-C 时打印停止信息；退出码 130 由进程级分发器统一处理。
fn install_ctrlc_handler() {
    interrupt::set_handler(|| log("已停止"));
}

fn handle(request: Request, root: &Path) {
    let method = request.method().as_str().to_string();
    let url = request.url().to_string();
    let status = if method == "GET" || method == "HEAD" {
        serve_file(request, root, method == "HEAD")
    } else {
        let response =
            Response::from_string("501 Not Implemented").with_status_code(StatusCode(501));
        let _ = request.respond(response);
        501
    };
    log(format!("  {method} {url} -> {status}"));
}

/// 返回状态码，便于调用方记录访问日志。
fn serve_file(request: Request, root: &Path, head_only: bool) -> u16 {
    let raw_path = request.url().split('?').next().unwrap_or("/").to_string();
    let decoded = percent_encoding::percent_decode_str(&raw_path)
        .decode_utf8_lossy()
        .to_string();

    // 目录与路径规范化：拒绝 `..` 和跳出服务根目录的请求。
    if decoded
        .split(['/', '\\'])
        .any(|part| part == ".." || crate::phone_output::is_private(part))
    {
        return respond_text(request, 403, "403 Forbidden");
    }
    let active =
        match crate::phone_output::active_dir(root).and_then(|path| Ok(path.canonicalize()?)) {
            Ok(active) => active,
            Err(err) => {
                log(format!("手机发布目录不可用：{err:#}"));
                return respond_text(request, 503, "503 Service Unavailable");
            }
        };
    let mut path = match active.join(decoded.trim_start_matches('/')).canonicalize() {
        Ok(path) => path,
        Err(_) => return respond_text(request, 404, "404 Not Found"),
    };
    if !is_public(&path, &active) {
        return respond_text(request, 403, "403 Forbidden");
    }
    if path.is_dir() {
        if !decoded.ends_with('/') {
            let location = format!("{decoded}/");
            let response =
                Response::empty(StatusCode(301)).with_header(header("Location", &location));
            let _ = request.respond(response);
            return 301;
        }
        path = match path.join("index.html").canonicalize() {
            Ok(path) => path,
            Err(_) => return respond_text(request, 404, "404 Not Found"),
        };
        if !is_public(&path, &active) {
            return respond_text(request, 403, "403 Forbidden");
        }
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => return respond_text(request, 404, "404 Not Found"),
    };
    let content_type = content_type(&path);
    let length = bytes.len();
    let response = if head_only {
        Response::from_data(Vec::new())
            .with_header(header("Content-Type", content_type))
            .with_header(header("Content-Length", &length.to_string()))
    } else {
        Response::from_data(bytes).with_header(header("Content-Type", content_type))
    };
    let _ = request.respond(response);
    200
}

fn is_public(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        relative
            .components()
            .all(|part| !crate::phone_output::is_private(&part.as_os_str().to_string_lossy()))
    })
}

fn respond_text(request: Request, code: u16, text: &str) -> u16 {
    let response = Response::from_string(text.to_string()).with_status_code(StatusCode(code));
    let _ = request.respond(response);
    code
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("静态响应头必须是合法的 HTTP 头")
}

fn content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .as_deref()
    {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("txt") => "text/plain; charset=utf-8",
        Some("json") => "application/json",
        Some("png") => "image/png",
        Some("zip") => "application/zip",
        Some("yaml") | Some("yml") => "application/yaml",
        _ => "application/octet-stream",
    }
}
