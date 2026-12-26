//! 订阅 HTTP 服务：把手机端产物目录发布到局域网。
//!
//! 静态文件服务，目录请求回落 `index.html`。
//! 默认端口来自 `phone.port`（59192）；启用 `phone.token` 或 `--token` 时，
//! 所有请求须携带 `/<token>/` 路径前缀并通过恒定时间校验。

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use anyhow::Result;
use subtle::ConstantTimeEq;
use tiny_http::{Header, Request, Response, Server, StatusCode};

use crate::build_phone::{clash_sub_url_with_token, format_host_port, lan_ip, sub_url_with_token};
use crate::interrupt;
use crate::types::{Config, ServeArgs};
use crate::util::log;

/// 并发工作线程数，防止单个慢连接阻塞整个静态服务。
const SERVE_WORKERS: usize = 8;

/// 后台运行的 HTTP 静态订阅服务句柄。
pub struct RunningServer {
    server: Arc<Server>,
    stopped: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
    pub listen_addr: String,
    pub directory: PathBuf,
    pub sub_url: String,
    pub clash_url: String,
    pub page_url: String,
}

impl RunningServer {
    /// 启动非阻塞后台 HTTP 订阅服务（启用 8 线程并发处理）。
    pub fn spawn(cfg: &Config, args: &ServeArgs) -> Result<Self> {
        Self::spawn_with_config(cfg, args).map(|(server, _)| server)
    }

    /// HTTP 和守护维护共用一次解析的发布参数，避免端口、目录或令牌不一致。
    pub(crate) fn spawn_with_config(cfg: &Config, args: &ServeArgs) -> Result<(Self, Config)> {
        let mut effective = cfg.clone();
        if let Some(dir) = &args.dir {
            let absolute = std::path::absolute(dir)?;
            effective.data["paths"]["output"] = serde_json::json!(absolute);
            anyhow::ensure!(
                effective.path("paths.output", None)? == absolute,
                "--dir 包含无法按原样解析的路径"
            );
        }
        if let Some(token) = &args.token {
            effective.data["phone"]["token"] = serde_json::json!(token);
        }
        let directory = effective.path("paths.output", Some("output/shadowrocket"))?;

        let configured_port = args
            .port
            .map(i64::from)
            .unwrap_or_else(|| cfg.get_i64("phone.port", 59192));
        let bind = args.bind.as_deref().unwrap_or("0.0.0.0");
        let listen_target = format_host_port(bind, &configured_port.to_string());
        let server = Arc::new(
            Server::http(&listen_target)
                .map_err(|err| anyhow::anyhow!("无法监听 {listen_target}：{err}"))?,
        );

        let actual_port = server
            .server_addr()
            .to_ip()
            .map(|addr| i64::from(addr.port()))
            .unwrap_or(configured_port);
        let listen_addr = server.server_addr().to_string();

        effective.data["phone"]["port"] = actual_port.into();
        let local = server
            .server_addr()
            .to_ip()
            .is_some_and(|addr| addr.ip().is_loopback());
        let migrate = !local && effective.get_str("phone.token", "").is_empty();
        if migrate {
            anyhow::ensure!(args.token.is_none(), "局域网服务不能使用空的 --token");
            effective.data["phone"]["token"] = "auto".into();
        }
        std::fs::create_dir_all(&directory)?;
        let token_dir = if migrate {
            cfg.path("paths.output", Some("output/shadowrocket"))?
        } else {
            directory.clone()
        };
        std::fs::create_dir_all(&token_dir)?;
        let token = crate::phone_output::resolve_phone_token_in(&effective, &token_dir, true)?;
        anyhow::ensure!(local || token.is_some(), "局域网服务必须启用令牌");
        effective.data["phone"]["token"] = serde_json::json!(token.as_deref().unwrap_or_default());
        if migrate {
            crate::phone_output::migrate_anonymous(
                cfg,
                &effective,
                &directory,
                args,
                token.as_deref().unwrap(),
            )?;
            log("手机订阅已启用令牌，请在本机查看新地址并重新导入。");
        }
        let ip = lan_ip(&effective);
        let host_port = format_host_port(&ip, &actual_port.to_string());
        let sub_url = sub_url_with_token(&effective, token.as_deref());
        let clash_url = clash_sub_url_with_token(&effective, token.as_deref());
        let page_url = match token.as_deref() {
            Some(tok) => format!("http://{host_port}/{tok}/index.html"),
            None => format!("http://{host_port}/index.html"),
        };

        log(format!("服务目录：{}", directory.display()));
        for (label, url) in [
            ("订阅地址", &sub_url),
            ("Clash 订阅", &clash_url),
            ("二维码页", &page_url),
        ] {
            println!("{label}：{}", crate::phone_output::display_url(url));
        }

        let root = Arc::new(
            directory
                .canonicalize()
                .unwrap_or_else(|_| directory.clone()),
        );
        let token_owned = token.map(Arc::<str>::from);
        let stopped = Arc::new(AtomicBool::new(false));
        let mut workers = Vec::with_capacity(SERVE_WORKERS);
        for _ in 0..SERVE_WORKERS {
            let server = Arc::clone(&server);
            let stopped = Arc::clone(&stopped);
            let root = Arc::clone(&root);
            let token_ref = token_owned.clone();
            let access_log = crate::util::log_target();
            workers.push(std::thread::spawn(move || {
                while !stopped.load(Ordering::Acquire) {
                    match server.recv() {
                        Ok(request) => {
                            handle(request, root.as_path(), token_ref.as_deref(), &access_log)
                        }
                        Err(_) => break,
                    }
                }
            }));
        }

        Ok((
            Self {
                server,
                stopped,
                workers,
                listen_addr,
                directory,
                sub_url,
                clash_url,
                page_url,
            },
            effective,
        ))
    }

    /// 阻塞等待所有 HTTP 工作线程退出。
    pub fn join(mut self) {
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }

    /// 唤醒并停止所有 HTTP 工作线程。
    pub fn stop(&mut self) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            for _ in 0..SERVE_WORKERS {
                self.server.unblock();
            }
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 启动静态服务并阻塞，直到进程被中断。
pub fn serve(cfg: &Config, args: &ServeArgs) -> Result<()> {
    let running = RunningServer::spawn(cfg, args)?;
    let _clear = interrupt::ClearGuard;
    install_ctrlc_handler(&running.server, &running.stopped);
    log("Ctrl-C 停止");
    running.join();
    Ok(())
}

/// Ctrl-C 时打印停止信息并唤醒阻塞的 `server.recv()`；退出码 130 由进程级分发器处理。
fn install_ctrlc_handler(server: &Arc<Server>, stopped: &Arc<AtomicBool>) {
    let weak = Arc::downgrade(server);
    let flag = Arc::downgrade(stopped);
    interrupt::set_handler(move || {
        if let Some(f) = flag.upgrade() {
            f.store(true, Ordering::Release);
        }
        if let Some(srv) = weak.upgrade() {
            for _ in 0..SERVE_WORKERS {
                srv.unblock();
            }
        }
        log("已停止");
    });
}

fn handle(request: Request, root: &Path, token: Option<&str>, access_log: &crate::util::LogTarget) {
    let method = request.method().as_str().to_string();
    let logged_url = redact_url(request.url(), token);
    let status = if method == "GET" || method == "HEAD" {
        serve_file(request, root, token)
    } else {
        let response = apply_security_headers(
            Response::from_string("501 Not Implemented").with_status_code(StatusCode(501)),
        );
        let _ = request.respond(response);
        501
    };
    access_log.log(format!("  {method} {logged_url} -> {status}"));
}

fn redact_url(url: &str, token: Option<&str>) -> String {
    let path = url.split('?').next().unwrap_or_default();
    match token {
        // 认证失败的请求也可能包含历史令牌，不能记录原始路径。
        Some(tok) => match authorize_and_strip(path, Some(tok)) {
            Ok((tail, _)) => format!("/<token>{}", tail.replace(tok, "<token>")),
            Err(_) => "/<redacted>".to_string(),
        },
        None => match path {
            "/" | "/index.html" | "/clash.yaml" | "/clash-meta.yaml" | "/shadowrocket-sub.txt" => {
                path.to_owned()
            }
            _ => "/<redacted>".to_owned(),
        },
    }
}

/// 恒定时间验证 `/<token>/...` 前缀并返回（剥离令牌后的内部路径，重定向前缀）。
fn authorize_and_strip<'a>(
    raw_path: &'a str,
    token: Option<&str>,
) -> std::result::Result<(&'a str, String), Option<String>> {
    let Some(expected) = token else {
        return Ok((raw_path, String::new()));
    };
    let after_slash = raw_path.strip_prefix('/').unwrap_or(raw_path);
    let (head, tail) = match after_slash.find('/') {
        Some(idx) => (&after_slash[..idx], Some(&after_slash[idx..])),
        None => (after_slash, None),
    };
    // `subtle` 对不等长切片直接返回不相等，等长时与内容无关地比较。
    let authorized: bool = head.as_bytes().ct_eq(expected.as_bytes()).into();
    if !authorized {
        return Err(None);
    }
    match tail {
        Some(rest) => Ok((rest, format!("/{expected}"))),
        None => Err(Some(format!("/{expected}/"))),
    }
}

/// 严格校验并拆解解码后的请求路径，只允许普通相对路径组件。
///
/// 拒绝反斜杠、空字节、ASCII 控制字符、`.`、`..`、私有发布元数据名以及
/// 任意 Windows 盘符/UNC/根路径前缀，避免 `Path::join` 丢弃服务根目录。
fn resolve_safe_rel_path(decoded: &str) -> Option<Vec<String>> {
    if decoded.bytes().any(|b| b == b'\\' || b < 0x20 || b == 0x7f) {
        return None;
    }
    let mut segments = Vec::new();
    for seg in decoded.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." || crate::phone_output::is_private(seg) {
            return None;
        }
        let mut comps = Path::new(seg).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(_)), None) => segments.push(seg.to_string()),
            _ => return None,
        }
    }
    Some(segments)
}

fn normalized_dir_location(redirect_prefix: &str, segments: &[String]) -> String {
    if segments.is_empty() {
        format!("{redirect_prefix}/")
    } else {
        format!("{redirect_prefix}/{}/", segments.join("/"))
    }
}

fn respond_redirect(request: Request, location: &str) -> u16 {
    let Some(loc_header) = try_header("Location", location) else {
        return respond_text(request, 400, "400 Bad Request");
    };
    let response = apply_security_headers(Response::empty(StatusCode(301)).with_header(loc_header));
    let _ = request.respond(response);
    301
}

/// 返回状态码，便于调用方记录访问日志。
fn serve_file(request: Request, root: &Path, token: Option<&str>) -> u16 {
    let raw_path = request.url().split('?').next().unwrap_or("/");
    let (internal_path, redirect_prefix) = match authorize_and_strip(raw_path, token) {
        Ok(parts) => parts,
        Err(Some(location)) => return respond_redirect(request, &location),
        Err(None) => return respond_text(request, 401, "401 Unauthorized"),
    };

    let decoded = percent_encoding::percent_decode_str(internal_path)
        .decode_utf8_lossy()
        .to_string();

    // 在触碰文件系统或 canonicalize 之前完成严格路径组件白名单校验。
    let Some(segments) = resolve_safe_rel_path(&decoded) else {
        return respond_text(request, 403, "403 Forbidden");
    };
    let active =
        match crate::phone_output::active_dir(root).and_then(|path| Ok(path.canonicalize()?)) {
            Ok(active) => active,
            Err(err) => {
                log(format!("手机发布目录不可用：{err:#}"));
                return respond_text(request, 503, "503 Service Unavailable");
            }
        };
    let is_clash_meta_alias = segments.len() == 1 && segments[0] == "clash-meta.yaml";
    let mut candidate = active.clone();
    if is_clash_meta_alias && !active.join("clash-meta.yaml").exists() {
        candidate.push("clash.yaml");
    } else {
        for seg in &segments {
            candidate.push(seg);
        }
    }
    let mut path = match candidate.canonicalize() {
        Ok(path) => path,
        Err(_) => return respond_text(request, 404, "404 Not Found"),
    };
    if !is_public(&path, &active) {
        return respond_text(request, 403, "403 Forbidden");
    }
    if path.is_dir() {
        if !decoded.ends_with('/') {
            let location = normalized_dir_location(&redirect_prefix, &segments);
            return respond_redirect(request, &location);
        }
        path = match path.join("index.html").canonicalize() {
            Ok(path) => path,
            Err(_) => return respond_text(request, 404, "404 Not Found"),
        };
        if !is_public(&path, &active) {
            return respond_text(request, 403, "403 Forbidden");
        }
    }
    let file = match std::fs::File::open(&path) {
        Ok(file) if file.metadata().is_ok_and(|m| m.is_file()) => file,
        _ => return respond_text(request, 404, "404 Not Found"),
    };
    // tiny_http 自动省略 HEAD 的响应体，保留文件长度。
    let mut response = Response::from_file(file)
        .with_chunked_threshold(usize::MAX)
        .with_header(header("Content-Type", content_type(&path)));
    let is_clash_sub = is_clash_meta_alias || path.file_name() == Some(OsStr::new("clash.yaml"));
    if is_clash_sub {
        response = response
            .with_header(header("profile-update-interval", "24"))
            .with_header(header(
                "Content-Disposition",
                "inline; filename=\"clash-eval.yaml\"",
            ));
    }
    let _ = request.respond(apply_security_headers(response));
    200
}

fn apply_security_headers<R: std::io::Read>(response: Response<R>) -> Response<R> {
    response
        .with_header(header("Cache-Control", "no-store"))
        .with_header(header("X-Content-Type-Options", "nosniff"))
}

fn is_public(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        relative
            .components()
            .all(|part| !crate::phone_output::is_private(&part.as_os_str().to_string_lossy()))
    })
}

fn respond_text(request: Request, code: u16, text: &str) -> u16 {
    let response = apply_security_headers(
        Response::from_string(text.to_string()).with_status_code(StatusCode(code)),
    );
    let _ = request.respond(response);
    code
}

fn try_header(name: &str, value: &str) -> Option<Header> {
    if name.bytes().any(|b| b < 0x20 || b == 0x7f) || value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    Header::from_bytes(name.as_bytes(), value.as_bytes()).ok()
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("静态响应头必须是合法的 HTTP 头")
}

fn content_type(path: &Path) -> &'static str {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return "application/octet-stream";
    };
    if ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm") {
        "text/html; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("txt") {
        "text/plain; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("json") {
        "application/json"
    } else if ext.eq_ignore_ascii_case("png") {
        "image/png"
    } else if ext.eq_ignore_ascii_case("zip") {
        "application/zip"
    } else if ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml") {
        "application/yaml"
    } else {
        "application/octet-stream"
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn logs_hide_current_and_previous_tokens() {
        use super::redact_url;
        assert_eq!(redact_url("/old/clash.yaml", None), "/<redacted>");
        assert_eq!(
            redact_url("/current/clash.yaml?token=old", Some("current")),
            "/<token>/clash.yaml"
        );
        assert_eq!(
            redact_url("/old/clash.yaml", Some("current")),
            "/<redacted>"
        );
    }

    #[test]
    fn authorize_requires_exact_token_segment() {
        use super::authorize_and_strip;
        assert_eq!(
            authorize_and_strip("/secret/clash.yaml", Some("secret")),
            Ok(("/clash.yaml", "/secret".to_string()))
        );
        // 等长但内容不同、前缀相同但更长、更短都拒绝。
        assert_eq!(
            authorize_and_strip("/secrex/clash.yaml", Some("secret")),
            Err(None)
        );
        assert_eq!(
            authorize_and_strip("/secrets/clash.yaml", Some("secret")),
            Err(None)
        );
        assert_eq!(
            authorize_and_strip("/secre/clash.yaml", Some("secret")),
            Err(None)
        );
        assert_eq!(
            authorize_and_strip("/clash.yaml", Some("secret")),
            Err(None)
        );
        // 令牌正确但缺少尾斜杠时给出重定向。
        assert_eq!(
            authorize_and_strip("/secret", Some("secret")),
            Err(Some("/secret/".to_string()))
        );
        // 未启用令牌时原样放行。
        assert_eq!(
            authorize_and_strip("/clash.yaml", None),
            Ok(("/clash.yaml", String::new()))
        );
    }

    #[test]
    fn resolve_safe_rel_path_blocks_traversal_unc_and_controls() {
        use super::{normalized_dir_location, resolve_safe_rel_path, try_header};
        assert_eq!(resolve_safe_rel_path("/"), Some(vec![]));
        assert_eq!(
            resolve_safe_rel_path("/clash.yaml"),
            Some(vec!["clash.yaml".to_string()])
        );
        assert_eq!(
            resolve_safe_rel_path("/sub/dir"),
            Some(vec!["sub".to_string(), "dir".to_string()])
        );
        assert_eq!(
            normalized_dir_location("", &["sub".to_string()]),
            "/sub/".to_string()
        );
        assert_eq!(
            normalized_dir_location("/tok", &["sub".to_string()]),
            "/tok/sub/".to_string()
        );
        assert_eq!(normalized_dir_location("", &[]), "/".to_string());

        for bad in [
            "/..",
            "/a/../b",
            "/.",
            "//.",
            "/\\windows\\win.ini",
            "/\\\\127.0.0.1\\share",
            "/.cnodes-token",
            "/.cnodes-current",
            "/.cnodes-generations/x",
            "/a\0b",
            "/a\rb",
            "/a\nb",
        ] {
            assert_eq!(resolve_safe_rel_path(bad), None, "should reject {bad:?}");
        }
        if cfg!(windows) {
            for win_bad in ["/C:/Windows/win.ini", "/C:", "/C:foo"] {
                assert_eq!(
                    resolve_safe_rel_path(win_bad),
                    None,
                    "should reject Windows prefix {win_bad:?}"
                );
            }
        }
        assert!(try_header("Location", "/ok/").is_some());
        assert!(try_header("Location", "/bad\r\nX-Inject: 1").is_none());
    }

    #[test]
    fn content_type_matches_ascii_case_insensitively() {
        use super::content_type;
        use std::path::Path;

        for (file, expected) in [
            ("index.html", "text/html; charset=utf-8"),
            ("INDEX.HTML", "text/html; charset=utf-8"),
            ("page.HtM", "text/html; charset=utf-8"),
            ("sub.txt", "text/plain; charset=utf-8"),
            ("SUB.TXT", "text/plain; charset=utf-8"),
            ("meta.Json", "application/json"),
            ("qr.PNG", "image/png"),
            ("bundle.ZiP", "application/zip"),
            ("clash.yaml", "application/yaml"),
            ("clash.YML", "application/yaml"),
            ("clash.YaMl", "application/yaml"),
            ("archive.bin", "application/octet-stream"),
            ("noext", "application/octet-stream"),
        ] {
            assert_eq!(content_type(Path::new(file)), expected, "{file}");
        }
    }
}
