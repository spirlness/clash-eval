//! 统一解析：Clash YAML / base64 订阅 / 节点 URI → 统一节点。
//!
//! 支持协议：vless（reality/ws/grpc/tcp）、vmess、trojan、ss、hysteria2、tuic。
//! 输出字段与 mihomo 的 `proxies` 项一致，另加 `_src` 记录来源。
//!
//! 与 Python `cnodes/parsing.py` 逐行为对齐；`urllib.parse` 的细节（`urlsplit`、
//! `parse_qsl`、`unquote`、宽松 base64）在本模块内按其实现复刻，避免引入语义差异。

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{bail, Result};
use ipnet::{Ipv4Net, Ipv6Net};
use percent_encoding::percent_decode_str;
use serde_json::{Map, Value};

use crate::types::{Node, ParseStats};
use crate::util::{identity_key, nbool, truthy, value_i64, value_string};

/// Python `parsing.SS_CIPHERS`。
const SS_CIPHERS: &[&str] = &[
    "aes-128-gcm",
    "aes-192-gcm",
    "aes-256-gcm",
    "chacha20-ietf-poly1305",
    "2022-blake3-aes-128-gcm",
    "2022-blake3-aes-256-gcm",
    "2022-blake3-chacha20-poly1305",
];

/// Python `parsing.NETWORKS`。
const NETWORKS: &[&str] = &["tcp", "ws", "grpc", "http", "h2"];

/// Python `parsing.TYPES`。
const TYPES: &[&str] = &["vless", "vmess", "trojan", "ss", "hysteria2", "tuic"];

// ---------------------------------------------------------------------------
// 编码工具（复刻 Python 语义）
// ---------------------------------------------------------------------------

/// 宽松 base64 解码：去空白、`-_` 换 `+/`、补齐 `=`。
///
/// 与 Python `base64.b64decode(validate=False)` 一致：补齐按补齐前的字符数计算，
/// 字母表外的字符被忽略，`=` 从第一个完整填充处终止解码。
pub fn b64decode_any(text: &str) -> Result<Vec<u8>> {
    let mapped: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    let mut padded = mapped;
    padded.extend(std::iter::repeat_n(
        '=',
        (4 - padded.chars().count() % 4) % 4,
    ));
    b64decode_binascii(&padded)
}

/// 复刻 CPython 3.13 `binascii.a2b_base64(strict_mode=False)` 的解码循环。
///
/// 关键行为：非法字符跳过且不清零已累计的 padding；遇到 `=` 使
/// `quad_pos + pads >= 4` 时立即成功返回并忽略后续输入；结尾余 1 个数据字符或
/// 填充不足时报错。
pub(crate) fn b64decode_binascii(text: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut quad_pos = 0u8;
    let mut left = 0u8;
    let mut pads = 0u32;
    for ch in text.chars() {
        if !ch.is_ascii() {
            bail!("base64 输入必须是 ASCII");
        }
        if ch == '=' {
            pads += 1;
            if quad_pos >= 2 && u32::from(quad_pos) + pads >= 4 {
                return Ok(out);
            }
            continue;
        }
        let Some(value) = b64_value(ch) else {
            continue;
        };
        pads = 0;
        match quad_pos {
            0 => {
                quad_pos = 1;
                left = value;
            }
            1 => {
                quad_pos = 2;
                out.push((left << 2) | (value >> 4));
                left = value & 0x0f;
            }
            2 => {
                quad_pos = 3;
                out.push((left << 4) | (value >> 2));
                left = value & 0x03;
            }
            _ => {
                quad_pos = 0;
                out.push((left << 6) | value);
                left = 0;
            }
        }
    }
    match quad_pos {
        0 => Ok(out),
        1 => bail!("base64 数据字符数非法"),
        _ => bail!("base64 填充不完整"),
    }
}

fn b64_value(ch: char) -> Option<u8> {
    match ch {
        'A'..='Z' => Some(ch as u8 - b'A'),
        'a'..='z' => Some(ch as u8 - b'a' + 26),
        '0'..='9' => Some(ch as u8 - b'0' + 52),
        '+' => Some(62),
        '/' => Some(63),
        _ => None,
    }
}

/// Python `urllib.parse.unquote`：百分号解码 UTF-8，非法字节替换，`+` 原样保留。
fn unquote(text: &str) -> String {
    percent_decode_str(text).decode_utf8_lossy().into_owned()
}

/// Python `urllib.parse.unquote_plus`：先把 `+` 换成空格再百分号解码。
fn unquote_plus(text: &str) -> String {
    unquote(&text.replace('+', " "))
}

/// Python `int()` 的近似实现：bool→0/1，数字截断，字符串只接受十进制整数
/// （允许首尾空白、正负号与数字间的下划线；不接受浮点字符串）。
pub(crate) fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(_) => value_i64(value),
        Value::String(raw) => {
            let text = raw.trim();
            let (negative, digits) = match text.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, text.strip_prefix('+').unwrap_or(text)),
            };
            if digits.is_empty() {
                return None;
            }
            let mut cleaned = String::with_capacity(digits.len());
            let mut prev_digit = false;
            for ch in digits.chars() {
                if ch.is_ascii_digit() {
                    cleaned.push(ch);
                    prev_digit = true;
                } else if ch == '_' && prev_digit {
                    prev_digit = false;
                } else {
                    return None;
                }
            }
            if !prev_digit {
                return None;
            }
            let value = cleaned.parse::<i64>().ok()?;
            Some(if negative { -value } else { value })
        }
        _ => None,
    }
}

/// UTF-8 解码，`errors="ignore"`：跳过非法序列与末尾残缺字节。
pub(crate) fn decode_utf8_ignore(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if let Ok(text) = std::str::from_utf8(&rest[..valid]) {
                    out.push_str(text);
                }
                match err.error_len() {
                    Some(len) => rest = &rest[valid + len..],
                    None => break,
                }
            }
        }
    }
    out
}

/// Python `str.splitlines()`：`\n`、`\r\n`、`\r` 及若干 Unicode 行分隔符。
pub(crate) fn py_splitlines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut chars = text.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        let is_break = matches!(
            ch,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if is_break {
            out.push(&text[start..i]);
            if ch == '\r' && matches!(chars.peek(), Some((_, '\n'))) {
                chars.next();
                start = i + 2;
            } else {
                start = i + ch.len_utf8();
            }
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

// ---------------------------------------------------------------------------
// urlsplit / parse_qsl 的最小复刻
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct UrlParts {
    username: Option<String>,
    password: Option<String>,
    hostname: Option<String>,
    port: Option<u16>,
    query: String,
    fragment: String,
}

/// 复刻 `urllib.parse.urlsplit` 中与节点解析相关的部分。
///
/// 仅返回 `username/password/hostname/port/query/fragment`；无法切分（如非法 IPv6
/// 方括号）时返回 `None`，对应 Python 抛 `ValueError` 被上层吞掉。
fn urlsplit(raw: &str) -> Option<UrlParts> {
    // Python 只去掉开头的 C0 控制符/空格，并删除任意位置的 \t\r\n。
    let url: String = raw
        .trim_start_matches(|c: char| (c as u32) <= 0x20)
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();

    let rest = strip_scheme(&url).unwrap_or(&url);

    let (netloc, rest) = match rest.strip_prefix("//") {
        Some(after) => {
            let delim = after.find(['/', '?', '#']).unwrap_or(after.len());
            (&after[..delim], &after[delim..])
        }
        None => ("", rest),
    };

    let has_open = netloc.contains('[');
    let has_close = netloc.contains(']');
    if has_open != has_close {
        return None;
    }
    if has_open && !bracketed_netloc_ok(netloc) {
        return None;
    }

    let (before_fragment, fragment) = match rest.split_once('#') {
        Some((before, frag)) => (before, frag.to_string()),
        None => (rest, String::new()),
    };
    let (_, query) = match before_fragment.split_once('?') {
        Some((_, query)) => (before_fragment, query.to_string()),
        None => (before_fragment, String::new()),
    };

    let (userinfo, hostinfo) = match netloc.rfind('@') {
        Some(i) => (Some(&netloc[..i]), &netloc[i + 1..]),
        None => (None, netloc),
    };
    let (username, password) = match userinfo {
        Some(info) => match info.split_once(':') {
            Some((user, pass)) => (Some(user.to_string()), Some(pass.to_string())),
            None => (Some(info.to_string()), None),
        },
        None => (None, None),
    };

    let (host_raw, port_raw) = match hostinfo.split_once('[') {
        Some((before, bracketed)) => {
            if !before.is_empty() {
                return None;
            }
            let (host, after) = bracketed.split_once(']')?;
            let port = if after.is_empty() {
                None
            } else {
                Some(after.strip_prefix(':')?.to_string())
            };
            (host.to_string(), port)
        }
        None => match hostinfo.split_once(':') {
            Some((host, port)) => (host.to_string(), Some(port.to_string())),
            None => (hostinfo.to_string(), None),
        },
    };

    let hostname = if host_raw.is_empty() {
        None
    } else {
        Some(match host_raw.split_once('%') {
            Some((host, zone)) => format!("{}%{}", host.to_lowercase(), zone),
            None => host_raw.to_lowercase(),
        })
    };

    let port = match port_raw {
        None => None,
        Some(raw) if raw.is_empty() => None,
        Some(raw) => {
            if !raw.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let number = raw.parse::<u32>().ok()?;
            if number > 65535 {
                return None;
            }
            Some(number as u16)
        }
    };

    Some(UrlParts {
        username,
        password,
        hostname,
        port,
        query,
        fragment,
    })
}

/// 识别 `scheme:` 前缀，返回冒号之后的部分；不识别时返回 `None`。
fn strip_scheme(url: &str) -> Option<&str> {
    let colon = url.find(':')?;
    if colon == 0 {
        return None;
    }
    let mut chars = url.chars();
    if !chars.next()?.is_ascii_alphabetic() {
        return None;
    }
    let prefix = &url[..colon];
    if !prefix
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    Some(&url[colon + 1..])
}

/// 复刻 `_check_bracketed_netloc`：方括号内必须是合法 IPv6 或 IPvFuture。
fn bracketed_netloc_ok(netloc: &str) -> bool {
    let hostinfo = match netloc.rfind('@') {
        Some(i) => &netloc[i + 1..],
        None => netloc,
    };
    match hostinfo.split_once('[') {
        Some((before, bracketed)) => {
            if !before.is_empty() {
                return false;
            }
            let Some((host, after)) = bracketed.split_once(']') else {
                return false;
            };
            if !(after.is_empty() || after.starts_with(':')) {
                return false;
            }
            bracketed_host_ok(host)
        }
        // Python 的检查只看最后一个 '@' 之后的 hostinfo；即使方括号出现在 userinfo
        // 里，也会把 hostname 当作被括起来的地址校验。
        None => {
            let hostname = hostinfo
                .split_once(':')
                .map(|(host, _)| host)
                .unwrap_or(hostinfo);
            !hostname.is_empty() && bracketed_host_ok(hostname)
        }
    }
}

fn bracketed_host_ok(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix('v') {
        let Some((hex, tail)) = rest.split_once('.') else {
            return false;
        };
        return !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()) && !tail.is_empty();
    }
    let address = host.split_once('%').map(|(base, _)| base).unwrap_or(host);
    address.parse::<Ipv6Addr>().is_ok()
}

/// 复刻 `urllib.parse.parse_qsl(qs)` + `dict(...)`：`+`→空格、百分号解码、
/// 丢弃原始值为空的字段、重复键后值覆盖前值。
fn parse_query(query: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (name, value) = match pair.split_once('=') {
            Some((name, value)) => (name, value),
            None => (pair, ""),
        };
        if value.is_empty() {
            continue;
        }
        out.insert(unquote_plus(name), unquote_plus(value));
    }
    out
}

// ---------------------------------------------------------------------------
// 协议解析
// ---------------------------------------------------------------------------

fn p_vmess(uri: &str) -> Option<Node> {
    let body: String = uri.chars().skip(8).collect();
    let bytes = b64decode_any(&body).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let Value::Object(j) = serde_json::from_str::<Value>(&text).ok()? else {
        return None;
    };

    let port = py_int(j.get("port")?)?;
    let alter_id = match j.get("aid") {
        Some(value) if truthy(value) => py_int(value)?,
        _ => 0,
    };
    let mut node = Node::new();
    node.insert("type".into(), Value::String("vmess".into()));
    node.insert("server".into(), j.get("add")?.clone());
    node.insert("port".into(), Value::from(port));
    node.insert("uuid".into(), j.get("id")?.clone());
    node.insert("alterId".into(), Value::from(alter_id));
    node.insert(
        "cipher".into(),
        j.get("scy")
            .filter(|v| truthy(v))
            .cloned()
            .unwrap_or_else(|| Value::String("auto".into())),
    );
    node.insert(
        "name".into(),
        j.get("ps")
            .filter(|v| truthy(v))
            .cloned()
            .unwrap_or_else(|| Value::String(String::new())),
    );

    let network = j
        .get("net")
        .filter(|v| truthy(v))
        .cloned()
        .unwrap_or_else(|| Value::String("tcp".into()));
    node.insert("network".into(), network.clone());

    let tls = j
        .get("tls")
        .map(value_string)
        .unwrap_or_default()
        .to_lowercase();
    if tls == "tls" || tls == "reality" {
        node.insert("tls".into(), Value::Bool(true));
        if let Some(servername) = j.get("sni").filter(|v| truthy(v)) {
            node.insert("servername".into(), servername.clone());
        }
    }
    if let Some(fingerprint) = j.get("fp").filter(|v| truthy(v)) {
        node.insert("client-fingerprint".into(), fingerprint.clone());
    }
    if network.as_str() == Some("ws") {
        let mut opts = Map::new();
        opts.insert(
            "path".into(),
            j.get("path")
                .filter(|v| truthy(v))
                .cloned()
                .unwrap_or_else(|| Value::String("/".into())),
        );
        let mut headers = Map::new();
        headers.insert(
            "Host".into(),
            j.get("host")
                .filter(|v| truthy(v))
                .cloned()
                .or_else(|| j.get("add").cloned())
                .unwrap_or(Value::Null),
        );
        opts.insert("headers".into(), Value::Object(headers));
        node.insert("ws-opts".into(), Value::Object(opts));
    }
    if network.as_str() == Some("grpc") {
        let mut opts = Map::new();
        opts.insert(
            "grpc-service-name".into(),
            j.get("path")
                .filter(|v| truthy(v))
                .cloned()
                .unwrap_or_else(|| Value::String(String::new())),
        );
        node.insert("grpc-opts".into(), Value::Object(opts));
    }
    Some(node)
}

fn p_vless(uri: &str) -> Option<Node> {
    let parts = urlsplit(uri)?;
    let q = parse_query(&parts.query);
    let port = parts.port?;

    let mut node = Node::new();
    node.insert("type".into(), Value::String("vless".into()));
    node.insert(
        "server".into(),
        parts
            .hostname
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    node.insert("port".into(), Value::from(port));
    node.insert(
        "uuid".into(),
        parts
            .username
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    node.insert("name".into(), Value::String(unquote(&parts.fragment)));

    let security = q
        .get("security")
        .map(String::as_str)
        .unwrap_or("none")
        .to_lowercase();
    node.insert(
        "network".into(),
        Value::String(q.get("type").cloned().unwrap_or_else(|| "tcp".into())),
    );
    if security == "tls" || security == "reality" {
        node.insert("tls".into(), Value::Bool(true));
        for (source, target) in [
            ("sni", "servername"),
            ("fp", "client-fingerprint"),
            ("flow", "flow"),
        ] {
            if let Some(value) = q.get(source) {
                node.insert(target.into(), Value::String(value.clone()));
            }
        }
    }
    if security == "reality" {
        let mut opts = Map::new();
        opts.insert(
            "public-key".into(),
            Value::String(q.get("pbk").cloned().unwrap_or_default()),
        );
        opts.insert(
            "short-id".into(),
            Value::String(q.get("sid").cloned().unwrap_or_default()),
        );
        node.insert("reality-opts".into(), Value::Object(opts));
    }
    add_transport_opts(&mut node, &q, &parts);
    if insecure_query(&q, "allowInsecure", "insecure") {
        node.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    Some(node)
}

fn p_trojan(uri: &str) -> Option<Node> {
    let parts = urlsplit(uri)?;
    let q = parse_query(&parts.query);
    let port = parts.port?;

    let mut node = Node::new();
    node.insert("type".into(), Value::String("trojan".into()));
    node.insert(
        "server".into(),
        parts
            .hostname
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    node.insert("port".into(), Value::from(port));
    node.insert(
        "password".into(),
        Value::String(unquote(parts.username.as_deref().unwrap_or(""))),
    );
    node.insert("name".into(), Value::String(unquote(&parts.fragment)));
    if let Some(sni) = q.get("sni") {
        node.insert("sni".into(), Value::String(sni.clone()));
    }
    node.insert(
        "network".into(),
        Value::String(q.get("type").cloned().unwrap_or_else(|| "tcp".into())),
    );
    if insecure_query(&q, "allowInsecure", "insecure") {
        node.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    add_transport_opts(&mut node, &q, &parts);
    Some(node)
}

/// 为 trojan/vless 补 ws/grpc 传输参数（两协议字段完全一致）。
fn add_transport_opts(node: &mut Node, q: &HashMap<String, String>, parts: &UrlParts) {
    let network = node
        .get("network")
        .and_then(Value::as_str)
        .unwrap_or("tcp")
        .to_string();
    if network == "ws" {
        let mut opts = Map::new();
        opts.insert(
            "path".into(),
            Value::String(q.get("path").cloned().unwrap_or_else(|| "/".into())),
        );
        let mut headers = Map::new();
        headers.insert(
            "Host".into(),
            match q.get("host") {
                Some(host) => Value::String(host.clone()),
                None => parts
                    .hostname
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            },
        );
        opts.insert("headers".into(), Value::Object(headers));
        node.insert("ws-opts".into(), Value::Object(opts));
    }
    if network == "grpc" {
        let mut opts = Map::new();
        opts.insert(
            "grpc-service-name".into(),
            Value::String(q.get("serviceName").cloned().unwrap_or_default()),
        );
        node.insert("grpc-opts".into(), Value::Object(opts));
    }
}

/// `(q.get(first) or q.get(second)) in ("1", "true")`。
fn insecure_query(q: &HashMap<String, String>, first: &str, second: &str) -> bool {
    let value = q.get(first).or_else(|| q.get(second));
    matches!(value.map(String::as_str), Some("1") | Some("true"))
}

fn p_ss(uri: &str) -> Option<Node> {
    let mut body: String = uri.chars().skip(5).collect();
    let mut name = String::new();
    if let Some((before, fragment)) = body.split_once('#') {
        name = unquote(fragment);
        body = before.to_string();
    }
    let body = body
        .split_once('?')
        .map(|(before, _)| before)
        .unwrap_or(body.as_str())
        .trim_end_matches('/')
        .to_string();

    let body = if body.contains('@') {
        body
    } else {
        let bytes = b64decode_any(&body).ok()?;
        decode_utf8_ignore(&bytes)
    };
    let (credential, host) = body.rsplit_once('@')?;
    let (method, password) = match credential.split_once(':') {
        Some((method, password)) => (method.to_string(), password.to_string()),
        None => {
            let decoded = decode_utf8_ignore(&b64decode_any(credential).ok()?);
            let (method, password) = decoded.split_once(':')?;
            (method.to_string(), password.to_string())
        }
    };
    let (host, port) = host.rsplit_once(':')?;
    let port = py_int(&Value::String(port.to_string()))?;

    let mut node = Node::new();
    node.insert("type".into(), Value::String("ss".into()));
    node.insert(
        "server".into(),
        Value::String(host.trim_matches(|c| c == '[' || c == ']').to_string()),
    );
    node.insert("port".into(), Value::from(port));
    node.insert("cipher".into(), Value::String(method.to_lowercase()));
    node.insert("password".into(), Value::String(unquote(&password)));
    node.insert("name".into(), Value::String(name));
    node.insert("udp".into(), Value::Bool(true));
    Some(node)
}

fn p_hy2(uri: &str) -> Option<Node> {
    let parts = urlsplit(uri)?;
    let q = parse_query(&parts.query);
    let port = match parts.port {
        Some(0) | None => 443,
        Some(port) => port,
    };

    let mut node = Node::new();
    node.insert("type".into(), Value::String("hysteria2".into()));
    node.insert(
        "server".into(),
        parts
            .hostname
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    node.insert("port".into(), Value::from(port));
    node.insert(
        "password".into(),
        Value::String(unquote(parts.username.as_deref().unwrap_or(""))),
    );
    node.insert("name".into(), Value::String(unquote(&parts.fragment)));
    if let Some(sni) = q.get("sni") {
        node.insert("sni".into(), Value::String(sni.clone()));
    }
    if let Some(obfs) = q.get("obfs") {
        node.insert("obfs".into(), Value::String(obfs.clone()));
        node.insert(
            "obfs-password".into(),
            Value::String(q.get("obfs-password").cloned().unwrap_or_default()),
        );
    }
    if insecure_query(&q, "insecure", "allowInsecure") {
        node.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    Some(node)
}

fn p_tuic(uri: &str) -> Option<Node> {
    let parts = urlsplit(uri)?;
    let q = parse_query(&parts.query);
    let port = parts.port?;

    let mut user = unquote(parts.username.as_deref().unwrap_or(""));
    let mut password = unquote(parts.password.as_deref().unwrap_or(""));
    if password.is_empty() {
        if let Some((user_part, pass_part)) = user.split_once(':') {
            let (new_user, new_password) = (user_part.to_string(), pass_part.to_string());
            user = new_user;
            password = new_password;
        }
    }

    let mut node = Node::new();
    node.insert("type".into(), Value::String("tuic".into()));
    node.insert(
        "server".into(),
        parts
            .hostname
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    node.insert("port".into(), Value::from(port));
    node.insert("uuid".into(), Value::String(user));
    node.insert("password".into(), Value::String(password));
    node.insert("name".into(), Value::String(unquote(&parts.fragment)));
    if let Some(sni) = q.get("sni") {
        node.insert("sni".into(), Value::String(sni.clone()));
    }
    if let Some(alpn) = q.get("alpn") {
        let items: Vec<Value> = alpn
            .split(',')
            .filter(|item| !item.is_empty())
            .map(|item| Value::String(item.to_string()))
            .collect();
        node.insert("alpn".into(), Value::Array(items));
    }
    if insecure_query(&q, "allow_insecure", "insecure") {
        node.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    Some(node)
}

/// 解析单条 URI；不支持的 scheme 或非法内容返回 `None`。
pub fn parse_uri(uri: &str) -> Option<Node> {
    let raw_scheme = uri.split_once("://").map_or(uri, |(scheme, _)| scheme);
    let parser: fn(&str) -> Option<Node> = if raw_scheme.eq_ignore_ascii_case("vmess") {
        p_vmess
    } else if raw_scheme.eq_ignore_ascii_case("vless") {
        p_vless
    } else if raw_scheme.eq_ignore_ascii_case("trojan") {
        p_trojan
    } else if raw_scheme.eq_ignore_ascii_case("ss") {
        p_ss
    } else if raw_scheme.eq_ignore_ascii_case("hysteria2") || raw_scheme.eq_ignore_ascii_case("hy2")
    {
        p_hy2
    } else if raw_scheme.eq_ignore_ascii_case("tuic") {
        p_tuic
    } else {
        return None;
    };
    parser(uri.trim())
}

// ---------------------------------------------------------------------------
// 合法性过滤
// ---------------------------------------------------------------------------

/// 基础合法性过滤：公网主机、端口、协议必填项。
///
/// `allow_insecure` 为真时放行 `skip-cert-verify`（扫描已有订阅节点用）。
pub fn is_valid(node: &Node, allow_insecure: bool) -> bool {
    let Some(kind) = node.get("type").and_then(Value::as_str) else {
        return false;
    };
    if !TYPES.contains(&kind) {
        return false;
    }
    let Some(server) = node.get("server").and_then(Value::as_str) else {
        return false;
    };
    if server.is_empty() || !host_is_global(server) {
        return false;
    }
    if !allow_insecure && insecure_flag(node) {
        return false;
    }
    if kind == "ss" {
        let cipher = node.get("cipher").and_then(Value::as_str);
        if !matches!(cipher, Some(cipher) if SS_CIPHERS.contains(&cipher)) {
            return false;
        }
    }
    if kind == "vless" && !(nbool(node, "tls") || nbool(node, "reality-opts")) {
        return false;
    }
    if kind == "hysteria2" && nbool(node, "obfs") && !nbool(node, "obfs-password") {
        return false;
    }
    if !network_ok(node) {
        return false;
    }
    match node.get("port") {
        Some(port) => matches!(py_int(port), Some(port) if (1..=65535).contains(&port)),
        None => false,
    }
}

/// Python `node.get("skip-cert-verify") in (True, "true")`（字符串忽略大小写）。
fn insecure_flag(node: &Node) -> bool {
    match node.get("skip-cert-verify") {
        Some(Value::Bool(true)) => true,
        Some(Value::Number(number)) => number.as_f64() == Some(1.0),
        Some(Value::String(text)) => text.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// Python `node.get("network", "tcp") not in NETWORKS` 的取反。
pub(crate) fn network_ok(node: &Node) -> bool {
    match node.get("network") {
        None => true,
        Some(Value::String(network)) => NETWORKS.contains(&network.as_str()),
        Some(_) => false,
    }
}

/// Python `ip_address(host).is_global`；不是 IP 时退回 `DOMAIN_RE.fullmatch`。
fn host_is_global(host: &str) -> bool {
    if let Ok(address) = host.parse::<IpAddr>() {
        return ip_is_global(address);
    }
    domain_ok(host)
}

/// Python `DOMAIN_RE.fullmatch`：`[A-Za-z0-9._-]+\.[A-Za-z]{2,}`。
fn domain_ok(host: &str) -> bool {
    let Some(dot) = host.rfind('.') else {
        return false;
    };
    if dot == 0 {
        return false;
    }
    let suffix = &host[dot + 1..];
    if suffix.len() < 2 || !suffix.chars().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    host.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

// 保持解析器原有的 Python 分类语义，连接目标另外要求单播。
pub(crate) fn public_endpoint(address: IpAddr) -> bool {
    let address = address.to_canonical();
    !address.is_multicast() && ip_is_global(address)
}

fn ip_is_global(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => ipv4_global(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(mapped) => ipv4_global(mapped),
            None => !ipv6_private(v6),
        },
    }
}

/// Python 3.13 `IPv4Address.is_global`。
fn ipv4_global(address: Ipv4Addr) -> bool {
    !v4_shared_space().iter().any(|net| net.contains(&address)) && !ipv4_private(address)
}

/// Python 3.13 `IPv4Address.is_private`（含 192.0.0.9/10 例外）。
fn ipv4_private(address: Ipv4Addr) -> bool {
    v4_private_nets().iter().any(|net| net.contains(&address))
        && !v4_private_exceptions()
            .iter()
            .any(|net| net.contains(&address))
}

/// Python 3.13 `IPv6Address.is_private`（IPv4-mapped 已在外层处理）。
fn ipv6_private(address: Ipv6Addr) -> bool {
    if v6_private_exceptions()
        .iter()
        .any(|net| net.contains(&address))
    {
        return false;
    }
    v6_private_nets().iter().any(|net| net.contains(&address))
}

fn parse_v4(nets: &[&str]) -> Vec<Ipv4Net> {
    nets.iter()
        .map(|raw| raw.parse().expect("内置 IPv4 网段"))
        .collect()
}

fn parse_v6(nets: &[&str]) -> Vec<Ipv6Net> {
    nets.iter()
        .map(|raw| raw.parse().expect("内置 IPv6 网段"))
        .collect()
}

fn v4_shared_space() -> &'static Vec<Ipv4Net> {
    static NETS: OnceLock<Vec<Ipv4Net>> = OnceLock::new();
    NETS.get_or_init(|| parse_v4(&["100.64.0.0/10"]))
}

fn v4_private_nets() -> &'static Vec<Ipv4Net> {
    static NETS: OnceLock<Vec<Ipv4Net>> = OnceLock::new();
    NETS.get_or_init(|| {
        parse_v4(&[
            "0.0.0.0/8",
            "10.0.0.0/8",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "172.16.0.0/12",
            "192.0.0.0/24",
            "192.0.0.170/31",
            "192.0.2.0/24",
            "192.168.0.0/16",
            "198.18.0.0/15",
            "198.51.100.0/24",
            "203.0.113.0/24",
            "240.0.0.0/4",
            "255.255.255.255/32",
        ])
    })
}

fn v4_private_exceptions() -> &'static Vec<Ipv4Net> {
    static NETS: OnceLock<Vec<Ipv4Net>> = OnceLock::new();
    NETS.get_or_init(|| parse_v4(&["192.0.0.9/32", "192.0.0.10/32"]))
}

fn v6_private_nets() -> &'static Vec<Ipv6Net> {
    static NETS: OnceLock<Vec<Ipv6Net>> = OnceLock::new();
    NETS.get_or_init(|| {
        parse_v6(&[
            "::1/128",
            "::/128",
            "::ffff:0:0/96",
            "64:ff9b:1::/48",
            "100::/64",
            "2001::/23",
            "2001:db8::/32",
            "2002::/16",
            "3fff::/20",
            "fc00::/7",
            "fe80::/10",
        ])
    })
}

fn v6_private_exceptions() -> &'static Vec<Ipv6Net> {
    static NETS: OnceLock<Vec<Ipv6Net>> = OnceLock::new();
    NETS.get_or_init(|| {
        parse_v6(&[
            "2001:1::1/128",
            "2001:1::2/128",
            "2001:3::/32",
            "2001:4:112::/48",
            "2001:20::/28",
            "2001:30::/28",
        ])
    })
}

// ---------------------------------------------------------------------------
// 文本 / 文件 / 目录
// ---------------------------------------------------------------------------

/// 解析一段订阅文本（自动识别 YAML / base64 / URI 列表）。
pub fn parse_text(text: &str, src: &str) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::new();
    if text.chars().nth(9).is_none() {
        return out;
    }

    let head = match text.char_indices().nth(5000) {
        Some((i, _)) => &text[..i],
        None => text,
    };
    let stripped = text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    if head.contains("proxies:") || stripped.starts_with("proxies") {
        if let Some(nodes) = yaml_nodes(text, src) {
            return nodes;
        }
    }

    let decoded;
    let head300 = match text.char_indices().nth(300) {
        Some((i, _)) => &text[..i],
        None => text,
    };
    let body = if head300.contains("://") {
        text
    } else {
        let Ok(bytes) = b64decode_any(text) else {
            return out;
        };
        decoded = decode_utf8_owned(bytes);
        &decoded
    };

    for raw_line in py_splitlines(body) {
        let mut line = raw_line.trim().trim_matches(|c| c == '\'' || c == '"');
        if let Some(rest) = line.strip_prefix("- ") {
            line = rest.trim();
        }
        if !line.contains("://") {
            continue;
        }
        if let Some(mut node) = parse_uri(line) {
            node.insert("_src".into(), Value::String(src.to_string()));
            out.push(node);
        }
    }
    out
}

/// YAML 分支：解析成功且顶层是 mapping 时返回 `Some(节点列表)`（可能为空）。
///
/// 仅将顶层 `"proxies"` 转换为 `Vec<Node>`，避免将上万条无关 `rules:` 等配置转为 JSON 再丢弃。
fn yaml_nodes(text: &str, src: &str) -> Option<Vec<Node>> {
    if !check_yaml_budget(text) {
        return None;
    }
    match serde_yaml_ng::from_str::<serde_yaml_ng::Value>(text) {
        Ok(mut value) => {
            let _ = value.apply_merge();
            let mut budget = YamlBudget::default();
            if !check_merged_yaml_budget(&value, &mut budget) {
                return None;
            }
            let serde_yaml_ng::Value::Mapping(mut map) = unwrap_yaml_tagged(value) else {
                return None;
            };
            let mut nodes = Vec::new();
            if let Some(proxies_raw) = map.remove(serde_yaml_ng::Value::String("proxies".into())) {
                if let serde_yaml_ng::Value::Sequence(items) = unwrap_yaml_tagged(proxies_raw) {
                    nodes.reserve(items.len());
                    let mut proxy_budget = YamlBudget::default();
                    for item in items {
                        if let Value::Object(mut node) =
                            yaml_to_json_bounded(item, &mut proxy_budget)?
                        {
                            node.insert("_src".into(), Value::String(src.to_string()));
                            nodes.push(node);
                        }
                    }
                }
            }
            Some(nodes)
        }
        Err(err) if err.to_string().contains("duplicate entry") => {
            let proxies = extract_proxies_only_json(text)?;
            let mut nodes = Vec::new();
            if let Some(Value::Array(items)) = proxies {
                nodes.reserve(items.len());
                for item in items {
                    if let Value::Object(mut node) = item {
                        node.insert("_src".into(), Value::String(src.to_string()));
                        nodes.push(node);
                    }
                }
            }
            Some(nodes)
        }
        Err(_) => None,
    }
}

fn unwrap_yaml_tagged(mut value: serde_yaml_ng::Value) -> serde_yaml_ng::Value {
    while let serde_yaml_ng::Value::Tagged(tagged) = value {
        value = tagged.value;
    }
    value
}

/// 重复键回退路径：仅反序列化顶层 `"proxies"`，其余顶层键（如 `rules:`）直接跳过。
/// 顶层非 mapping 时返回 `None`；存在重复顶层 `"proxies"` 键时保留后值。
fn extract_proxies_only_json(text: &str) -> Option<Option<Value>> {
    struct TopLevelVisitor;

    impl<'de> serde::de::Visitor<'de> for TopLevelVisitor {
        type Value = Option<Value>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a YAML mapping at top level")
        }

        fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut proxies: Option<Value> = None;
            while let Some(key) = map.next_key::<serde_yaml_ng::Value>()? {
                if key.as_str() == Some("proxies") {
                    proxies = Some(map.next_value::<Value>()?);
                } else {
                    let _ = map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            Ok(proxies)
        }
    }

    let deserializer = serde_yaml_ng::Deserializer::from_str(text);
    serde::Deserializer::deserialize_map(deserializer, TopLevelVisitor).ok()
}

/// 零分配预算复核：校验 `apply_merge()` 后的完整 YAML 树仍在节点数与字符串字节数预算内。
fn check_merged_yaml_budget(value: &serde_yaml_ng::Value, budget: &mut YamlBudget) -> bool {
    use serde_yaml_ng::Value as Yaml;
    match value {
        Yaml::Null | Yaml::Bool(_) | Yaml::Number(_) => budget.charge_node(),
        Yaml::String(text) => budget.charge_str(text.len()),
        Yaml::Sequence(items) => {
            budget.charge_node()
                && items
                    .iter()
                    .all(|item| check_merged_yaml_budget(item, budget))
        }
        Yaml::Mapping(mapping) => {
            budget.charge_node()
                && mapping.iter().all(|(key, item)| {
                    budget.charge_str(yaml_key_len(key)) && check_merged_yaml_budget(item, budget)
                })
        }
        Yaml::Tagged(tagged) => check_merged_yaml_budget(&tagged.value, budget),
    }
}

fn yaml_key_len(key: &serde_yaml_ng::Value) -> usize {
    use serde_yaml_ng::Value as Yaml;
    use std::fmt::{self, Write};

    struct Count(usize);
    impl Write for Count {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            self.0 = self.0.saturating_add(s.len());
            Ok(())
        }
    }

    match key {
        Yaml::String(text) => text.len(),
        Yaml::Bool(true) => 4,
        Yaml::Bool(false) => 5,
        Yaml::Null => 4,
        Yaml::Number(number) => {
            let mut count = Count(0);
            let _ = write!(&mut count, "{number}");
            count.0
        }
        other => {
            let mut count = Count(0);
            let _ = write!(&mut count, "{other:?}");
            count.0
        }
    }
}

const YAML_MAX_NODES: usize = 200_000;
const YAML_MAX_STRING_BYTES: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct YamlBudget {
    nodes: usize,
    string_bytes: usize,
}

impl YamlBudget {
    fn charge_node(&mut self) -> bool {
        self.nodes = self.nodes.saturating_add(1);
        self.nodes <= YAML_MAX_NODES
    }

    fn charge_str(&mut self, len: usize) -> bool {
        self.string_bytes = self.string_bytes.saturating_add(len);
        self.string_bytes <= YAML_MAX_STRING_BYTES && self.charge_node()
    }
}

/// 零大对象分配的 YAML 展开预算预扫描种子，兼容全部 YAML 语法（含 alias/tag）。
struct BudgetCheckSeed<'a> {
    budget: &'a mut YamlBudget,
}

impl<'de> serde::de::DeserializeSeed<'de> for BudgetCheckSeed<'_> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> std::result::Result<(), D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(BudgetCheckVisitor {
            budget: self.budget,
        })
    }
}

struct BudgetCheckVisitor<'a> {
    budget: &'a mut YamlBudget,
}

impl<'de> serde::de::Visitor<'de> for BudgetCheckVisitor<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("any valid YAML value within expansion budget")
    }

    fn visit_bool<E>(self, _v: bool) -> std::result::Result<(), E>
    where
        E: serde::de::Error,
    {
        if !self.budget.charge_node() {
            return Err(E::custom("yaml expansion budget exceeded"));
        }
        Ok(())
    }

    fn visit_i64<E>(self, _v: i64) -> std::result::Result<(), E>
    where
        E: serde::de::Error,
    {
        self.visit_bool(false)
    }

    fn visit_u64<E>(self, _v: u64) -> std::result::Result<(), E>
    where
        E: serde::de::Error,
    {
        self.visit_bool(false)
    }

    fn visit_f64<E>(self, _v: f64) -> std::result::Result<(), E>
    where
        E: serde::de::Error,
    {
        self.visit_bool(false)
    }

    fn visit_str<E>(self, v: &str) -> std::result::Result<(), E>
    where
        E: serde::de::Error,
    {
        if !self.budget.charge_str(v.len()) {
            return Err(E::custom("yaml expansion budget exceeded"));
        }
        Ok(())
    }

    fn visit_string<E>(self, v: String) -> std::result::Result<(), E>
    where
        E: serde::de::Error,
    {
        self.visit_str(&v)
    }

    fn visit_bytes<E>(self, v: &[u8]) -> std::result::Result<(), E>
    where
        E: serde::de::Error,
    {
        if !self.budget.charge_str(v.len()) {
            return Err(E::custom("yaml expansion budget exceeded"));
        }
        Ok(())
    }

    fn visit_none<E>(self) -> std::result::Result<(), E>
    where
        E: serde::de::Error,
    {
        self.visit_bool(false)
    }

    fn visit_unit<E>(self) -> std::result::Result<(), E>
    where
        E: serde::de::Error,
    {
        self.visit_bool(false)
    }

    fn visit_some<D>(self, deserializer: D) -> std::result::Result<(), D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }

    fn visit_seq<A>(self, mut seq: A) -> std::result::Result<(), A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        if !self.budget.charge_node() {
            return Err(serde::de::Error::custom("yaml expansion budget exceeded"));
        }
        while seq
            .next_element_seed(BudgetCheckSeed {
                budget: self.budget,
            })?
            .is_some()
        {}
        Ok(())
    }

    fn visit_map<A>(self, mut map: A) -> std::result::Result<(), A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        if !self.budget.charge_node() {
            return Err(serde::de::Error::custom("yaml expansion budget exceeded"));
        }
        while map
            .next_key_seed(BudgetCheckSeed {
                budget: self.budget,
            })?
            .is_some()
        {
            map.next_value_seed(BudgetCheckSeed {
                budget: self.budget,
            })?;
        }
        Ok(())
    }

    fn visit_enum<A>(self, data: A) -> std::result::Result<(), A::Error>
    where
        A: serde::de::EnumAccess<'de>,
    {
        use serde::de::VariantAccess;
        let ((), variant) = data.variant_seed(BudgetCheckSeed {
            budget: self.budget,
        })?;
        variant.newtype_variant_seed(BudgetCheckSeed {
            budget: self.budget,
        })
    }
}

fn check_yaml_budget(text: &str) -> bool {
    let mut budget = YamlBudget::default();
    let deserializer = serde_yaml_ng::Deserializer::from_str(text);
    serde::de::DeserializeSeed::deserialize(
        BudgetCheckSeed {
            budget: &mut budget,
        },
        deserializer,
    )
    .is_ok()
}

/// 解析 YAML 为 JSON 值。
///
/// 先用零大对象分配的预算预扫描拦截 alias 乘数放大 DoS，再用
/// `serde_yaml_ng::Value`（支持 tagged/merge 键）；仅当报错原因明确为重复键时
/// 才回退到同样受预算约束的 `serde_json::Value` 宽松反序列化。
#[cfg(test)]
fn load_yaml_json(text: &str) -> Option<Value> {
    if !check_yaml_budget(text) {
        return None;
    }
    match serde_yaml_ng::from_str::<serde_yaml_ng::Value>(text) {
        Ok(mut value) => {
            let _ = value.apply_merge();
            let mut budget = YamlBudget::default();
            yaml_to_json_bounded(value, &mut budget)
        }
        Err(err) if err.to_string().contains("duplicate entry") => {
            serde_yaml_ng::from_str::<Value>(text).ok()
        }
        Err(_) => None,
    }
}

/// `serde_yaml_ng::Value` → `serde_json::Value`（保留 mapping 插入顺序并复查展开预算）。
fn yaml_to_json_bounded(value: serde_yaml_ng::Value, budget: &mut YamlBudget) -> Option<Value> {
    use serde_yaml_ng::Value as Yaml;
    match value {
        Yaml::Null => budget.charge_node().then_some(Value::Null),
        Yaml::Bool(flag) => budget.charge_node().then_some(Value::Bool(flag)),
        Yaml::Number(number) => {
            if !budget.charge_node() {
                return None;
            }
            if let Some(value) = number.as_i64() {
                Some(Value::from(value))
            } else if let Some(value) = number.as_u64() {
                Some(Value::from(value))
            } else if let Some(value) = number.as_f64() {
                Some(Value::from(value))
            } else {
                Some(Value::Null)
            }
        }
        Yaml::String(text) => budget.charge_str(text.len()).then_some(Value::String(text)),
        Yaml::Sequence(items) => {
            if !budget.charge_node() {
                return None;
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(yaml_to_json_bounded(item, budget)?);
            }
            Some(Value::Array(out))
        }
        Yaml::Mapping(mapping) => {
            if !budget.charge_node() {
                return None;
            }
            let mut object = Map::with_capacity(mapping.len());
            for (key, item) in mapping {
                let k = yaml_key(key);
                if !budget.charge_str(k.len()) {
                    return None;
                }
                object.insert(k, yaml_to_json_bounded(item, budget)?);
            }
            Some(Value::Object(object))
        }
        Yaml::Tagged(tagged) => yaml_to_json_bounded(tagged.value, budget),
    }
}

fn yaml_key(key: serde_yaml_ng::Value) -> String {
    use serde_yaml_ng::Value as Yaml;
    match key {
        Yaml::String(text) => text,
        Yaml::Number(number) => number.to_string(),
        Yaml::Bool(flag) => flag.to_string(),
        Yaml::Null => "null".to_string(),
        other => format!("{other:?}"),
    }
}

fn decode_utf8_owned(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|err| decode_utf8_ignore(err.as_bytes()))
}

/// 解析单个文件；读取失败返回空列表。
pub fn parse_file(path: &Path, src: Option<&str>) -> Vec<Node> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let text = decode_utf8_owned(bytes);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let source = match src {
        Some(source) if !source.is_empty() => source.to_string(),
        _ => file_name,
    };
    parse_text(&text, &source)
}

/// 解析目录下所有文本文件，返回（节点列表，统计）。
pub fn parse_dir(directory: &Path, recursive: bool) -> (Vec<Node>, ParseStats) {
    let mut nodes = Vec::new();
    let stats = visit_sources(directory, recursive, |batch| nodes.extend(batch));
    (nodes, stats)
}

/// 按源文件顺序交付解析结果，允许调用方及时释放无效和重复的节点。
pub(crate) fn visit_sources(
    directory: &Path,
    recursive: bool,
    mut visit: impl FnMut(Vec<Node>),
) -> ParseStats {
    let mut stats = ParseStats::default();
    if !directory.exists() {
        return stats;
    }

    let mut files = Vec::new();
    collect_files(directory, recursive, &mut files);
    // Python `sorted(Path)` 在 Windows 上按大小写不敏感的字符串排序。
    files.sort_by_key(|path| path.to_string_lossy().to_lowercase());

    files.retain(|file| {
        let Ok(metadata) = file.metadata() else {
            return false;
        };
        if !metadata.is_file() {
            return false;
        }
        stats.files += 1;
        if metadata.len() < 20 {
            stats.empty += 1;
            return false;
        }
        true
    });
    let parse = |file: &PathBuf| {
        let relative = file.strip_prefix(directory).unwrap_or(file);
        let posix = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        parse_file(file, Some(&format!("src:{posix}")))
    };
    // 限制同批展开的 YAML 文件数。按排序后的下标收集，去重仍保留最早的来源。
    use rayon::prelude::*;
    for batch in files.chunks(4) {
        let parsed: Vec<_> = batch.par_iter().map(parse).collect();
        for nodes in parsed {
            stats.nodes += nodes.len();
            visit(nodes);
        }
    }
    stats
}

fn collect_files(directory: &Path, recursive: bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if recursive {
                collect_files(&path, recursive, out);
            }
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// 按凭据维度去重，返回（去重结果，重复数）。
pub fn merge_unique(nodes: Vec<Node>) -> (Vec<Node>, usize) {
    let total = nodes.len();
    let mut seen = HashSet::with_capacity(total);
    let mut out = Vec::with_capacity(total);
    for node in nodes {
        if seen.insert(identity_key(&node)) {
            out.push(node);
        }
    }
    let duplicates = total - out.len();
    (out, duplicates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn py_splitlines_handles_crlf_cr_and_lf() {
        assert_eq!(py_splitlines("a\r\nb\r\n"), vec!["a", "b"]);
        assert_eq!(py_splitlines("a\r\nb\rc\nd"), vec!["a", "b", "c", "d"]);
        assert_eq!(py_splitlines("a\r\n\r\nb"), vec!["a", "", "b"]);
    }

    #[test]
    fn insecure_flag_matches_case_insensitively() {
        let make = |v: Value| -> Node {
            serde_json::json!({ "skip-cert-verify": v })
                .as_object()
                .unwrap()
                .clone()
        };
        assert!(insecure_flag(&make(Value::Bool(true))));
        assert!(insecure_flag(&make(Value::String("true".into()))));
        assert!(insecure_flag(&make(Value::String("TRUE".into()))));
        assert!(insecure_flag(&make(Value::String("True".into()))));
        assert!(!insecure_flag(&make(Value::String("false".into()))));
    }

    #[test]
    fn load_yaml_json_rejects_alias_amplification_and_keeps_valid_duplicate_keys() {
        // 合法含重复键的 YAML 仍正常解析。
        let dup = "proxies:\n  - name: a\n    name: b\n    type: ss\n";
        let parsed = load_yaml_json(dup).expect("duplicate key yaml should still parse");
        assert_eq!(parsed["proxies"][0]["name"], "b");

        // 合法含 merge 键的 YAML 仍正常解析。
        let merged = "base: &b\n  port: 443\nproxies:\n  - <<: *b\n    name: n1\n";
        let parsed_merge = load_yaml_json(merged).expect("merge yaml should still parse");
        assert_eq!(parsed_merge["proxies"][0]["port"], 443);

        // 锚点放大超过字节预算（~40 KiB * 1000 ≈ 40 MiB > 32 MiB）必须被预扫描拦截。
        let big = "a".repeat(40 * 1024);
        let mut bomb = format!("anchor: &x \"{big}\"\nitems:\n");
        for _ in 0..1000 {
            bomb.push_str("  - *x\n");
        }
        assert!(
            load_yaml_json(&bomb).is_none(),
            "oversized alias expansion must be rejected"
        );
    }

    #[test]
    fn yaml_nodes_handles_many_rules_merge_anchor_and_duplicate_keys() {
        let mut yaml = String::from(
            "base: &base\n  type: trojan\n  port: 443\n  password: pw\nproxies:\n  - <<: *base\n    name: n1\n    server: example.com\nrules:\n",
        );
        for i in 0..5000 {
            yaml.push_str(&format!("  - DOMAIN-SUFFIX,r{i}.example.com,DIRECT\n"));
        }
        let nodes = yaml_nodes(&yaml, "src:clash").expect("clash yaml should parse");
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["name"], "n1");
        assert_eq!(nodes[0]["port"], 443);
        assert_eq!(nodes[0]["_src"], "src:clash");

        // 重复键回退分支同样只提取 proxies 并忽略 rules。
        let dup_yaml = "proxies:\n  - name: a\n    name: b\n    type: ss\n    server: s.example.com\n    port: 8388\nrules:\n  - MATCH,DIRECT\n";
        let dup_nodes = yaml_nodes(dup_yaml, "src:dup").expect("duplicate key yaml should parse");
        assert_eq!(dup_nodes.len(), 1);
        assert_eq!(dup_nodes[0]["name"], "b");
        assert_eq!(dup_nodes[0]["_src"], "src:dup");

        // 顶层非 mapping 必须返回 None（包括重复键回退外）。
        assert!(yaml_nodes("- just\n- a\n- list\n", "src:list").is_none());
    }

    #[test]
    fn check_merged_yaml_budget_rejects_oversized_tree() {
        let mut budget = YamlBudget {
            nodes: YAML_MAX_NODES,
            string_bytes: 0,
        };
        let node = serde_yaml_ng::Value::String("a".into());
        assert!(!check_merged_yaml_budget(&node, &mut budget));

        let mut str_budget = YamlBudget {
            nodes: 0,
            string_bytes: YAML_MAX_STRING_BYTES - 2,
        };
        let long = serde_yaml_ng::Value::String("abc".into());
        assert!(!check_merged_yaml_budget(&long, &mut str_budget));

        let mut ok_budget = YamlBudget::default();
        let small: serde_yaml_ng::Value =
            serde_yaml_ng::from_str("base: &b\n  k: v\nitems:\n  - <<: *b\n").unwrap();
        assert!(check_merged_yaml_budget(&small, &mut ok_budget));
    }

    #[test]
    fn parse_uri_and_parse_text_handle_uppercase_scheme_and_utf8_boundaries() {
        let uri = "TROJAN://secret@example.com:443#node";
        let node = parse_uri(uri).expect("uppercase scheme should parse");
        assert_eq!(node["type"], "trojan");
        assert_eq!(node["server"], "example.com");
        assert_eq!(node["port"], 443);

        // 含多字节 UTF-8 字符跨越 300/5000 字符边界不 panic。
        let mut text = "中".repeat(320);
        text.push_str("\ntrojan://secret@example.com:443#node\n");
        let parsed = parse_text(&text, "src:utf8");
        assert!(
            parsed.is_empty(),
            "300 字符后才出现 :// 应走 base64 分支并返回空"
        );
    }
}
