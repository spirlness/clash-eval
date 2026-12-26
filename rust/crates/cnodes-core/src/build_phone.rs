//! 手机端产物：Shadowrocket 节点 URI、二维码、订阅页、zip 与通用 `clash.yaml` 订阅。
//!
//! 输出目录就是 HTTP 服务的根目录，订阅地址形如
//! `http://<局域网IP>:59192/shadowrocket-sub.txt` 与 `/clash.yaml`（可选令牌鉴权）。
//!
//! 5 种协议的 URI 编码与参数顺序保持确定性稳定输出
//! （由 `rust/fixtures/build-phone/expected.json` 回归黄金样本锁定）。

use std::collections::BTreeSet;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use qrcode::render::Renderer;
use qrcode::{EcLevel, QrCode};
use serde_json::{Map, Value};

use crate::select::{compose_pc, pick_phone};
use crate::types::{BuildPhoneArgs, Config, Node, PhoneItem, PhonePick, Run};
use crate::util::{self, https_verified, value_string};

/// 二维码每模块像素数（对应 segno `scale=7`）。
const QR_SCALE: u32 = 7;
/// 二维码静区宽度（对应 segno `border=3`，单位：模块）。
const QR_BORDER: u32 = 3;
/// 二维码深色（对应 segno `dark="#111111"`）。
const QR_DARK: [u8; 3] = [0x11, 0x11, 0x11];
/// 二维码浅色（对应 segno `light="#ffffff"`）。
const QR_LIGHT: [u8; 3] = [0xff, 0xff, 0xff];

type UriBuilder = fn(&Node, &str) -> String;

/// 生成手机端全部产物，返回条目列表。
pub fn build(cfg: &Config, run: &Run, args: &BuildPhoneArgs) -> Result<Vec<PhoneItem>> {
    let verified = util::read_json(&run.file("verified.json"), Value::Null)?;
    if verified.is_null() {
        bail!(
            "{} 缺少 verified.json，请先运行 `cnodes.cmd verify`",
            run.name()
        );
    }
    let nodes = parse_verified(verified)?;
    let batch =
        cnodes_domain::node::VerifiedBatch::from_records(nodes, &cfg.data["verify"]["require"]);
    build_checked(cfg, run, args, &batch, &|| Ok(()))
}

pub(crate) fn build_checked(
    cfg: &Config,
    run: &Run,
    args: &BuildPhoneArgs,
    batch: &cnodes_domain::node::VerifiedBatch,
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<PhoneItem>> {
    let nodes = batch.nodes();
    check()?;
    let out = match args.out.as_deref() {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => cfg.path("paths.output", None)?,
    };
    std::fs::create_dir_all(&out)?;

    let picks = pick_phone(cfg, nodes);
    let mut items = items_from_picks(&picks)?;
    if items.is_empty() {
        bail!("没有通过真实流量验证的手机节点，未生成产物");
    }

    util::log(format!("手机节点 {}：", items.len()));
    for item in &items {
        util::log(format!("  {} -> {}", item.label, item.desc));
    }

    let staging = crate::phone_output::stage(&out)?;
    let directory = staging.path();

    let mut item_pngs: Vec<Vec<u8>> = Vec::with_capacity(items.len());
    for (index, item) in items.iter_mut().enumerate() {
        let path = directory.join(format!("{:02}-{}.png", index + 1, item.kind));
        item_pngs.push(render_qr_png(&item.uri, &path)?);
        item.png = Some(path);
    }

    let uris: Vec<String> = items.iter().map(|item| item.uri.clone()).collect();
    write_subscription_files(directory, &uris)?;
    let clash_val = build_clash_yaml(cfg, nodes)?;
    let clash_yaml = util::yaml_text(&clash_val)?;
    util::write_text(&directory.join("clash.yaml"), &clash_yaml)?;

    let token = crate::phone_output::resolve_phone_token_in(cfg, &out, true)?;
    let url = sub_url_with_token(cfg, token.as_deref());
    let clash_url = clash_sub_url_with_token(cfg, token.as_deref());
    let sub_png = render_qr_png(&url, &directory.join("00-subscription.png"))?;

    let html = index_html(cfg, run, &url, &clash_url, &items, &sub_png, &item_pngs)?;
    util::write_text(&directory.join("index.html"), &html)?;

    write_zip(directory, &items, &sub_png, &item_pngs)?;
    let encoded = std::fs::read_to_string(directory.join("shadowrocket-sub.txt"))?;
    if STANDARD.decode(encoded.trim())? != uris.join("\n").as_bytes() {
        bail!("手机订阅回读校验失败")
    }
    check()?;
    let published = crate::phone_output::publish(&out, staging)?;
    for item in &mut items {
        item.png = item
            .png
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| published.join(name));
    }

    util::log(format!("已发布 {}", published.display()));
    println!(
        "订阅地址 {} · Clash 订阅 {}",
        crate::phone_output::display_url(&url),
        crate::phone_output::display_url(&clash_url)
    );
    Ok(items)
}

/// `urllib.parse.quote(s, safe="")` 的逐字节复刻。
///
/// 只保留 `A-Za-z0-9_.-~`，其余按 UTF-8 字节编码为大写十六进制；空格是 `%20`。
pub fn q(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &byte in s.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

/// 统一格式化 `host:port`，自动为裸 IPv6 地址补上 `[...]`。
pub(crate) fn format_host_port(host: &str, port: &str) -> String {
    if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// 局域网 IP（`phone.host=auto` 时探测）。
pub fn lan_ip(cfg: &Config) -> String {
    let host = match cfg.get_value("phone.host") {
        Some(value) => value_string(&value),
        None => "auto".to_string(),
    };
    if !host.is_empty() && host != "auto" {
        return host;
    }

    let mut ips: BTreeSet<String> = BTreeSet::new();
    if let Some(name) = hostname() {
        if let Ok(addresses) = (name.as_str(), 0u16).to_socket_addrs() {
            for address in addresses {
                if let SocketAddr::V4(v4) = address {
                    if v4.ip().is_private() {
                        ips.insert(v4.ip().to_string());
                    }
                }
            }
        }
    }
    if ips.is_empty() {
        // 无发包路由表回退探测，解决 Linux/macOS hostname 解析为 127.0.0.1 的问题。
        if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
            if sock.connect("1.1.1.1:80").is_ok() {
                if let Ok(SocketAddr::V4(local)) = sock.local_addr() {
                    if local.ip().is_private() {
                        ips.insert(local.ip().to_string());
                    }
                }
            }
        }
    }
    for prefix in ["192.168.", "10.", "172."] {
        if let Some(ip) = ips.iter().find(|ip| ip.starts_with(prefix)) {
            return ip.clone();
        }
    }
    ips.iter()
        .next()
        .cloned()
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

/// 订阅 URL（自动从配置解析可选访问令牌）。
pub fn sub_url(cfg: &Config) -> String {
    let token = crate::phone_output::resolve_phone_token(cfg, false)
        .ok()
        .flatten();
    sub_url_with_token(cfg, token.as_deref())
}

/// 按显式令牌组装订阅 URL。
pub fn sub_url_with_token(cfg: &Config, token: Option<&str>) -> String {
    let ip = lan_ip(cfg);
    let port = cfg.get_i64("phone.port", 59192);
    let host_port = format_host_port(&ip, &port.to_string());
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(tok) => format!("http://{host_port}/{tok}/shadowrocket-sub.txt"),
        None => format!("http://{host_port}/shadowrocket-sub.txt"),
    }
}

/// 通用 Clash Meta 订阅 URL（自动从配置解析可选访问令牌）。
pub fn clash_sub_url(cfg: &Config) -> String {
    let token = crate::phone_output::resolve_phone_token(cfg, false)
        .ok()
        .flatten();
    clash_sub_url_with_token(cfg, token.as_deref())
}

/// 按显式令牌组装通用 Clash Meta 订阅 URL。
pub fn clash_sub_url_with_token(cfg: &Config, token: Option<&str>) -> String {
    let ip = lan_ip(cfg);
    let port = cfg.get_i64("phone.port", 59192);
    let host_port = format_host_port(&ip, &port.to_string());
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(tok) => format!("http://{host_port}/{tok}/clash.yaml"),
        None => format!("http://{host_port}/clash.yaml"),
    }
}

/// 基于已验证节点构造通用 Clash Meta (`mihomo`) 订阅配置对象。
pub fn build_clash_yaml(cfg: &Config, verified: &[Node]) -> Result<Value> {
    let group_main = cfg.get_str("pc.group_main", "🚀 精选节点");
    let template = serde_json::json!({
        "mixed-port": 7890,
        "allow-lan": false,
        "mode": "rule",
        "log-level": "warning",
        "ipv6": false,
        "unified-delay": true,
        "tcp-concurrent": true,
        "find-process-mode": "strict",
        "dns": {
            "enable": true,
            "enhanced-mode": "fake-ip",
            "fake-ip-range": "198.18.0.1/16",
            "nameserver": [
                "223.5.5.5",
                "119.29.29.29"
            ],
            "fallback": [
                "https://dns.cloudflare.com/dns-query",
                "https://dns.google/dns-query"
            ]
        },
        "proxies": [],
        "proxy-groups": [],
        "rules": [
            "GEOIP,LAN,DIRECT,no-resolve",
            "GEOIP,CN,DIRECT,no-resolve",
            format!("MATCH,{group_main}")
        ]
    });

    let mut merged_regions = Vec::new();
    for key in ["pc.regions", "phone.regions", "phone.extra_regions"] {
        for region in cfg.get_string_list(key) {
            if !region.is_empty() && !merged_regions.contains(&region) {
                merged_regions.push(region);
            }
        }
    }

    let mut merged_cfg = cfg.clone();
    if let Some(pc) = merged_cfg.data.as_object_mut().and_then(|root| {
        root.entry("pc")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
    }) {
        if !merged_regions.is_empty() {
            pc.insert(
                "regions".to_string(),
                Value::Array(merged_regions.into_iter().map(Value::String).collect()),
            );
        }
    }

    match compose_pc(&merged_cfg, verified, &template) {
        Ok((val, _)) => Ok(val),
        Err(err) => {
            if !verified.iter().any(https_verified) {
                return Err(err);
            }
            if let Some(pc) = merged_cfg.data.get_mut("pc").and_then(Value::as_object_mut) {
                pc.insert("base_max_ms".to_string(), serde_json::json!(60_000));
                pc.insert("direct_max_ms".to_string(), serde_json::json!(60_000));
            }
            let (val, _) = compose_pc(&merged_cfg, verified, &template)?;
            Ok(val)
        }
    }
}

/// VLESS URI（参数顺序：type, encryption, security[, pbk, sid, sni, fp, flow]
/// [, host, path | serviceName]）。
pub fn vless_uri(node: &Node, label: &str) -> String {
    let network = network_of(node);
    let mut params: Vec<(&str, String)> =
        vec![("type", network), ("encryption", "none".to_string())];

    if truthy_value(node.get("tls")) {
        if let Some(reality) = truthy_object(node.get("reality-opts")) {
            params.push(("security", "reality".to_string()));
            let empty = Value::String(String::new());
            let public_key = reality.get("public-key").unwrap_or(&empty);
            params.push(("pbk", qv(public_key)));
            if let Some(short_id) = reality.get("short-id").filter(|v| util::truthy(v)) {
                params.push(("sid", qv(short_id)));
            }
        } else {
            params.push(("security", "tls".to_string()));
        }
        for (key, name) in [
            ("servername", "sni"),
            ("client-fingerprint", "fp"),
            ("flow", "flow"),
        ] {
            if let Some(value) = node.get(key).filter(|v| util::truthy(v)) {
                params.push((name, qv(value)));
            }
        }
    } else {
        params.push(("security", "none".to_string()));
    }

    if network_is(node, "ws") {
        let ws = truthy_object(node.get("ws-opts"));
        params.push(("host", qv(&ws_host(node, ws))));
        params.push(("path", qv(&ws_path(ws))));
    } else if network_is(node, "grpc") {
        params.push(("serviceName", qv(&grpc_name(node))));
    }

    let host_port = format_host_port(&required_text(node, "server"), &required_text(node, "port"));
    format!(
        "vless://{}@{}?{}#{}",
        required_text(node, "uuid"),
        host_port,
        join_params(&params),
        q(label)
    )
}

/// VMess URI。
///
/// 复刻 Python `json.dumps(..., ensure_ascii=False)`：键顺序固定、分隔符
/// `", "` / `": "`、非 ASCII 原样 UTF-8；随后标准 base64（带 padding）。
pub fn vmess_uri(node: &Node, label: &str) -> String {
    let network = network_of(node);
    let auto = Value::String("auto".to_string());
    let blank = Value::String(String::new());

    let alter_id = match node.get("alterId") {
        Some(value) => Value::String(value_string(value)),
        None => Value::String("0".to_string()),
    };
    let cipher = node.get("cipher").cloned().unwrap_or_else(|| auto.clone());
    let sni = node
        .get("servername")
        .cloned()
        .unwrap_or_else(|| blank.clone());
    let tls = if truthy_value(node.get("tls")) {
        Value::String("tls".to_string())
    } else {
        blank.clone()
    };

    let mut host = blank.clone();
    let mut path = blank.clone();
    if network == "ws" {
        let ws = truthy_object(node.get("ws-opts"));
        host = ws_host(node, ws);
        path = ws_path(ws);
    }
    if network == "grpc" {
        path = grpc_name(node);
    }

    let fields: Vec<(&str, String)> = vec![
        ("v", json_string("2")),
        ("ps", json_string(label)),
        ("add", json_string(&required_text(node, "server"))),
        ("port", json_string(&required_text(node, "port"))),
        ("id", json_string(&required_text(node, "uuid"))),
        ("aid", json_string(&value_string(&alter_id))),
        ("scy", json_value(&cipher)),
        ("net", json_string(&network)),
        ("type", json_string("none")),
        ("host", json_value(&host)),
        ("path", json_value(&path)),
        ("tls", json_value(&tls)),
        ("sni", json_value(&sni)),
    ];
    let json = format!(
        "{{{}}}",
        fields
            .iter()
            .map(|(key, value)| format!("{}: {}", json_string(key), value))
            .collect::<Vec<_>>()
            .join(", ")
    );
    format!("vmess://{}", STANDARD.encode(json.as_bytes()))
}

/// Trojan URI。
pub fn trojan_uri(node: &Node, label: &str) -> String {
    let mut params: Vec<(&str, String)> = Vec::new();
    if let Some(sni) = node.get("sni").filter(|v| util::truthy(v)) {
        params.push(("sni", qv(sni)));
    }
    if network_is(node, "ws") {
        let ws = truthy_object(node.get("ws-opts"));
        params.push(("type", "ws".to_string()));
        params.push(("host", qv(&ws_host(node, ws))));
        params.push(("path", qv(&ws_path(ws))));
    }
    if network_is(node, "grpc") {
        params.push(("type", "grpc".to_string()));
        params.push(("serviceName", qv(&grpc_name(node))));
    }
    let query = if params.is_empty() {
        String::new()
    } else {
        format!("?{}", join_params(&params))
    };
    let host_port = format_host_port(&required_text(node, "server"), &required_text(node, "port"));
    format!(
        "trojan://{}@{}{}#{}",
        q(&required_text(node, "password")),
        host_port,
        query,
        q(label)
    )
}

/// Shadowsocks URI：`urlsafe_b64encode("cipher:password")` 去 padding。
pub fn ss_uri(node: &Node, label: &str) -> String {
    let credential = format!(
        "{}:{}",
        required_text(node, "cipher"),
        required_text(node, "password")
    );
    let encoded = URL_SAFE_NO_PAD.encode(credential.as_bytes());
    let host_port = format_host_port(&required_text(node, "server"), &required_text(node, "port"));
    format!("ss://{}@{}#{}", encoded, host_port, q(label))
}

/// Hysteria2 URI。
pub fn hy2_uri(node: &Node, label: &str) -> String {
    let sni = match node.get("sni") {
        Some(value) if util::truthy(value) => value.clone(),
        _ => node.get("server").cloned().unwrap_or(Value::Null),
    };
    let mut extra = String::new();
    if let Some(obfs) = node.get("obfs").filter(|v| util::truthy(v)) {
        let obfs_password = node
            .get("obfs-password")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new()));
        extra = format!("&obfs={}&obfs-password={}", qv(obfs), qv(&obfs_password));
    }
    let host_port = format_host_port(&required_text(node, "server"), &required_text(node, "port"));
    format!(
        "hysteria2://{}@{}?sni={}&insecure=0{}#{}",
        q(&required_text(node, "password")),
        host_port,
        qv(&sni),
        extra,
        q(label)
    )
}

/// 生成二维码 PNG 字节（error=m、scale=7、border=3、#111111/#ffffff）。
///
/// 公开给集成测试解码校验；线上只经由 [`build`] 使用。
pub fn qr_png(text: &str) -> Result<Vec<u8>> {
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M)
        .map_err(|err| anyhow!("二维码生成失败：{err}"))?;
    let colors = code.to_colors();
    let image = Renderer::<image::Rgb<u8>>::new(&colors, code.width(), QR_BORDER)
        .module_dimensions(QR_SCALE, QR_SCALE)
        .dark_color(image::Rgb(QR_DARK))
        .light_color(image::Rgb(QR_LIGHT))
        .build();
    let mut cursor = std::io::Cursor::new(Vec::new());
    image.write_to(&mut cursor, image::ImageFormat::Png)?;
    Ok(cursor.into_inner())
}

// ---------------------------------------------------------------------------
// 内部辅助
// ---------------------------------------------------------------------------

fn builder_for(kind: &str) -> Option<UriBuilder> {
    let spec = crate::protocols::find(kind)?;
    if !spec.phone_supported {
        return None;
    }
    match spec.kind {
        crate::protocols::ProtocolKind::Vless => Some(vless_uri),
        crate::protocols::ProtocolKind::Vmess => Some(vmess_uri),
        crate::protocols::ProtocolKind::Trojan => Some(trojan_uri),
        crate::protocols::ProtocolKind::Ss => Some(ss_uri),
        crate::protocols::ProtocolKind::Hysteria2 => Some(hy2_uri),
        crate::protocols::ProtocolKind::Tuic => None,
    }
}

fn items_from_picks(picks: &[PhonePick]) -> Result<Vec<PhoneItem>> {
    let mut items = Vec::new();
    for pick in picks {
        let node = &pick.node;
        let kind = required_text(node, "type");
        let Some(builder) = builder_for(&kind) else {
            continue;
        };
        // Python 在 URI 构建时对缺失必填字段抛 KeyError；这里提前报错，
        // 避免静默下发畸形 URI。
        if let Some(missing) = missing_required(node, &kind) {
            bail!("节点缺少必填字段 {missing}：{}", pick.label);
        }
        let uri = builder(node, &pick.label);
        let desc = format!(
            "{} · {}:{}",
            kind,
            required_text(node, "server"),
            required_text(node, "port")
        );
        items.push(PhoneItem {
            label: pick.label.clone(),
            kind,
            uri,
            desc,
            png: None,
        });
    }
    Ok(items)
}

/// 各协议在 Python 里通过 `p["key"]` 读取的必填字段。
fn missing_required(node: &Node, kind: &str) -> Option<&'static str> {
    let fields: &[&str] = match kind {
        "vless" | "vmess" => &["uuid", "server", "port"],
        "trojan" | "hysteria2" => &["password", "server", "port"],
        "ss" => &["cipher", "password", "server", "port"],
        _ => &[],
    };
    fields.iter().copied().find(|key| !node.contains_key(*key))
}

fn parse_verified(value: Value) -> Result<Vec<Node>> {
    let Value::Array(items) = value else {
        bail!("verified.json 格式错误：应为节点数组");
    };
    let mut nodes = Vec::with_capacity(items.len());
    for item in items {
        let Value::Object(node) = item else {
            bail!("verified.json 格式错误：节点应为对象");
        };
        nodes.push(node);
    }
    Ok(nodes)
}

/// Python `p[key]` 的取值。键缺失时 Python 抛 `KeyError`；公开 URI 函数没有
/// 错误通道，这里返回空串，调用方 [`items_from_picks`] 会先做必填校验。
fn required_text(node: &Node, key: &str) -> String {
    node.get(key).map(value_string).unwrap_or_default()
}

fn qv(value: &Value) -> String {
    q(&value_string(value))
}

fn truthy_value(value: Option<&Value>) -> bool {
    value.map(util::truthy).unwrap_or(false)
}

/// Python `x or {}` 后按 dict 使用的语义：只有非空对象才算有值。
fn truthy_object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    match value {
        Some(Value::Object(map)) if !map.is_empty() => Some(map),
        _ => None,
    }
}

fn network_of(node: &Node) -> String {
    match node.get("network") {
        Some(value) if util::truthy(value) => value_string(value),
        _ => "tcp".to_string(),
    }
}

fn network_is(node: &Node, name: &str) -> bool {
    matches!(node.get("network"), Some(Value::String(s)) if s == name)
}

/// `(ws-opts.get("headers") or {}).get("Host", p["server"])`。
fn ws_host(node: &Node, ws: Option<&Map<String, Value>>) -> Value {
    if let Some(headers) = truthy_object(ws.and_then(|opts| opts.get("headers"))) {
        if let Some(host) = headers.get("Host") {
            return host.clone();
        }
    }
    node.get("server").cloned().unwrap_or(Value::Null)
}

/// `ws-opts.get("path", "/")`（键存在但值为 null 时保留 null）。
fn ws_path(ws: Option<&Map<String, Value>>) -> Value {
    ws.and_then(|opts| opts.get("path"))
        .cloned()
        .unwrap_or_else(|| Value::String("/".to_string()))
}

/// `(grpc-opts or {}).get("grpc-service-name", "")`。
fn grpc_name(node: &Node) -> Value {
    truthy_object(node.get("grpc-opts"))
        .and_then(|opts| opts.get("grpc-service-name"))
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()))
}

fn join_params(params: &[(&str, String)]) -> String {
    params
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Python `json.dumps` 的字符串转义（`ensure_ascii=False`）。
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_value(value: &Value) -> String {
    match value {
        Value::String(text) => json_string(text),
        Value::Null => "null".to_string(),
        Value::Bool(flag) => {
            if *flag {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Value::Number(number) => number.to_string(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

fn hostname() -> Option<String> {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Some(value) = std::env::var_os(key) {
            let name = value.to_string_lossy().to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

fn render_qr_png(text: &str, path: &Path) -> Result<Vec<u8>> {
    let bytes = qr_png(text)?;
    std::fs::write(path, &bytes)?;
    Ok(bytes)
}

/// Rebuild address-bearing assets using the active generation, without network probes.
pub(crate) fn refresh_subscription(cfg: &Config, root: &Path, token: &str) -> Result<()> {
    let active = crate::phone_output::active_dir(root)?;
    let sub = active.join("shadowrocket-sub.txt");
    if !sub.try_exists()? {
        util::log("缺少已发布的手机订阅，请生成手机订阅后再导入。");
        return Ok(());
    }
    anyhow::ensure!(sub.symlink_metadata()?.is_file(), "订阅文件类型无效");
    let encoded = std::fs::read_to_string(sub)?;
    let decoded = String::from_utf8(STANDARD.decode(encoded.trim())?)?;
    let staging = crate::phone_output::stage(root)?;
    let out = staging.path();
    let mut items = Vec::new();
    let mut pngs = Vec::new();
    let mut uris = Vec::new();
    for (i, uri) in decoded.lines().enumerate() {
        let kind = uri.split_once("://").map(|s| s.0).unwrap_or("");
        anyhow::ensure!(
            !kind.is_empty()
                && kind.len() <= 32
                && kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "订阅条目格式无效"
        );
        let file = out.join(format!("{:02}-{kind}.png", i + 1));
        pngs.push(render_qr_png(uri, &file)?);
        items.push(PhoneItem {
            label: format!("节点 {}", i + 1),
            kind: kind.into(),
            uri: uri.into(),
            desc: kind.into(),
            png: Some(file),
        });
        uris.push(uri.to_owned());
    }
    anyhow::ensure!(!items.is_empty(), "空订阅无法迁移");
    write_subscription_files(out, &uris)?;
    for name in ["clash.yaml", "clash-meta.yaml"] {
        let from = active.join(name);
        if from.try_exists()? {
            anyhow::ensure!(from.symlink_metadata()?.is_file(), "订阅文件类型无效");
            std::fs::copy(from, out.join(name))?;
        }
    }
    let url = sub_url_with_token(cfg, Some(token));
    let clash = clash_sub_url_with_token(cfg, Some(token));
    let png = render_qr_png(&url, &out.join("00-subscription.png"))?;
    let html = index_html(
        cfg,
        &Run {
            path: "安全升级".into(),
        },
        &url,
        &clash,
        &items,
        &png,
        &pngs,
    )?;
    util::write_text(&out.join("index.html"), &html)?;
    write_zip(out, &items, &png, &pngs)?;
    crate::phone_output::publish(root, staging)?;
    Ok(())
}

fn write_subscription_files(out: &Path, uris: &[String]) -> Result<()> {
    let text = uris.join("\n");
    // 与 Python `write_text` 一致：Windows 上落盘为 CRLF（见 `util::write_text`）。
    util::write_text(&out.join("shadowrocket-nodes.txt"), &format!("{text}\n"))?;
    let encoded = STANDARD.encode(text.as_bytes());
    util::write_text(&out.join("shadowrocket-sub.txt"), &format!("{encoded}\n"))?;
    Ok(())
}

/// `run_dir.name[:8]` → `YYYY-MM-DD`；不足 8 位时原样使用运行目录名。
fn html_date(run_name: &str) -> String {
    let first: String = run_name.chars().take(8).collect();
    if first.chars().count() == 8 {
        let chars: Vec<char> = first.chars().collect();
        let part = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
        format!("{}-{}-{}", part(0, 4), part(4, 6), part(6, 8))
    } else {
        run_name.to_string()
    }
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn index_html(
    cfg: &Config,
    run: &Run,
    url: &str,
    clash_url: &str,
    items: &[PhoneItem],
    sub_png: &[u8],
    item_pngs: &[Vec<u8>],
) -> Result<String> {
    if items.len() != item_pngs.len() {
        bail!("二维码数量与节点条目不一致");
    }
    let title = escape_html(&cfg.get_str("phone.title", "None"));
    let date = escape_html(&html_date(&run.name()));
    let url = escape_html(url);
    let clash_url = escape_html(clash_url);
    let count = items.len();

    let subscription = STANDARD.encode(sub_png);
    let mut cards = format!(
        "<div class=\"card sub-card\"><div class=\"hd\">📲 一键订阅（{count} 条）</div>\n      \
         <div class=\"ty\">{url}</div>\n      \
         <div class=\"ty\">Clash 通用订阅：{clash_url}</div>\n      \
         <div class=\"st\">手机与电脑需同一 Wi-Fi</div>\n      \
         <img src=\"data:image/png;base64,{subscription}\" alt=\"subscription\"></div>"
    );
    for (item, png_bytes) in items.iter().zip(item_pngs.iter()) {
        let encoded = STANDARD.encode(png_bytes);
        let label = escape_html(&item.label);
        let desc = escape_html(&item.desc);
        cards.push_str(&format!(
            "<div class=\"card\"><div class=\"hd\">{label}</div>\n      \
             <div class=\"ty\">{desc}</div>\n      \
             <img src=\"data:image/png;base64,{encoded}\" alt=\"{label}\"></div>"
        ));
    }

    Ok(format!(
        "<!doctype html><html lang=\"zh\"><head><meta charset=\"utf-8\">
<title>{title}</title>
<style>
body{{font-family:-apple-system,Segoe UI,Microsoft YaHei,sans-serif;background:#f5f6f8;color:#1a1a1a;margin:0;padding:28px}}
h1{{font-size:20px;margin:0 0 4px}}
p.sub{{color:#666;font-size:13px;margin:0 0 22px}}
.grid{{display:grid;grid-template-columns:repeat(auto-fill,minmax(300px,1fr));gap:18px;max-width:1100px}}
.card{{background:#fff;border-radius:12px;padding:16px 16px 18px;box-shadow:0 1px 3px rgba(0,0,0,.07);text-align:center}}
.sub-card{{border:2px solid #0a7d33}}
.hd{{font-weight:600;font-size:15px;margin-bottom:2px}}
.ty{{color:#888;font-size:11px;margin-bottom:6px;word-break:break-all}}
.st{{font-size:12px;font-weight:600;color:#0a7d33;margin-bottom:10px}}
img{{width:100%;max-width:260px;height:auto;image-rendering:pixelated}}
</style></head><body>
<h1>{title} · {date} 维护后</h1>
<p class=\"sub\">{count} 条直连节点 · 全部真实流量验证通过 · 香港/美国/日本优先 · 顶部订阅码扫一次全导入</p>
<div class=\"grid\">{cards}</div>
</body></html>"
    ))
}

fn write_zip(out: &Path, items: &[PhoneItem], sub_png: &[u8], item_pngs: &[Vec<u8>]) -> Result<()> {
    use std::io::Write;

    if items.len() != item_pngs.len() {
        bail!("二维码数量与节点条目不一致");
    }

    let mut writer = zip::ZipWriter::new(std::fs::File::create(out.join("shadowrocket-qr.zip"))?);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    for (item, png_bytes) in items.iter().zip(item_pngs.iter()) {
        if let Some(path) = item.png.as_ref() {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string();
            writer.start_file(name, options)?;
            writer.write_all(png_bytes)?;
        }
    }
    writer.start_file("00-subscription.png", options)?;
    writer.write_all(sub_png)?;

    for name in ["shadowrocket-nodes.txt", "shadowrocket-sub.txt"] {
        writer.start_file(name, options)?;
        writer.write_all(&std::fs::read(out.join(name))?)?;
    }
    writer.finish()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 单元测试（私有 helper；完整 build 流程依赖 select::pick_phone，留给 F4）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn node(value: Value) -> Node {
        value.as_object().expect("测试节点应为对象").clone()
    }

    #[test]
    fn html_date_formats_first_eight_digits() {
        assert_eq!(html_date("20261209-1700"), "2026-12-09");
        assert_eq!(html_date("20261209"), "2026-12-09");
        assert_eq!(html_date("202612"), "202612");
        assert_eq!(html_date(""), "");
    }

    #[test]
    fn subscription_files_have_trailing_newline_and_round_trip() {
        let dir = tempfile::tempdir().expect("临时目录");
        let uris = vec!["vless://a".to_string(), "ss://b".to_string()];
        write_subscription_files(dir.path(), &uris).expect("写入");

        // 与 Python `write_text` 一致：Windows 上换行为 CRLF。
        let nl = if cfg!(windows) { "\r\n" } else { "\n" };
        let nodes =
            std::fs::read_to_string(dir.path().join("shadowrocket-nodes.txt")).expect("读取 nodes");
        assert_eq!(nodes, format!("vless://a{nl}ss://b{nl}"));

        let sub =
            std::fs::read_to_string(dir.path().join("shadowrocket-sub.txt")).expect("读取 sub");
        assert_eq!(sub, format!("{}{nl}", STANDARD.encode("vless://a\nss://b")));
        let decoded = STANDARD.decode(sub.trim_end()).expect("base64 可解码");
        assert_eq!(decoded, "vless://a\nss://b".as_bytes());
    }

    #[test]
    fn qr_png_is_square_and_decodes() {
        let bytes = qr_png("vless://example").expect("生成 PNG");
        let image = image::load_from_memory(&bytes).expect("解码 PNG");
        assert!(image.width() > 0);
        assert!(image.height() > 0);
        assert_eq!(image.width(), image.height());
        // 最小版本 QR（21 模块）+ 两侧 border 3，每模块 7px。
        assert!(image.width() >= (21 + 2 * QR_BORDER) * QR_SCALE);
    }

    #[test]
    fn items_from_picks_skips_unknown_protocols() {
        let picks = vec![
            PhonePick {
                node: node(json!({
                    "type": "vless", "server": "a.example.com", "port": 443,
                    "uuid": "11111111-1111-4111-8111-111111111111",
                })),
                label: "🇭🇰 HK 01 vless 0.3s".to_string(),
                cc: "HK".to_string(),
            },
            PhonePick {
                node: node(json!({"type": "tuic", "server": "b.example.com", "port": 443})),
                label: "🇭🇰 HK 02 tuic 0.1s".to_string(),
                cc: "HK".to_string(),
            },
        ];
        let items = items_from_picks(&picks).expect("构建条目");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, "vless");
        assert_eq!(items[0].desc, "vless · a.example.com:443");
        assert!(items[0].uri.starts_with("vless://"));
        assert!(items[0].png.is_none());
    }

    #[test]
    fn items_from_picks_rejects_missing_required_fields() {
        let picks = vec![PhonePick {
            node: node(json!({
                "type": "trojan", "server": "a.example.com", "port": 443,
            })),
            label: "🇭🇰 HK 01 trojan 0.3s".to_string(),
            cc: "HK".to_string(),
        }];
        let err = items_from_picks(&picks).expect_err("缺少 password 应报错");
        assert!(err.to_string().contains("password"), "{err}");
    }

    #[test]
    fn index_html_renders_cards_and_unescaped_css() {
        let dir = tempfile::tempdir().expect("临时目录");
        let sub_png = render_qr_png(
            "http://192.168.77.5:59192/shadowrocket-sub.txt",
            &dir.path().join("00-subscription.png"),
        )
        .expect("订阅二维码");
        let item_png =
            render_qr_png("vless://example", &dir.path().join("01-vless.png")).expect("节点二维码");

        let cfg = Config::new(crate::config::defaults(), None, PathBuf::from("."));
        let run = Run {
            path: PathBuf::from("data/runs/20261209-1700"),
        };
        let items = vec![PhoneItem {
            label: "🇭🇰 HK 01 vless 0.3s".to_string(),
            kind: "vless".to_string(),
            uri: "vless://example".to_string(),
            desc: "vless · hk1.example.com:443".to_string(),
            png: Some(dir.path().join("01-vless.png")),
        }];
        let url = "http://192.168.77.5:59192/shadowrocket-sub.txt";
        let clash_url = "http://192.168.77.5:59192/clash.yaml";
        let html = index_html(
            &cfg,
            &run,
            url,
            clash_url,
            &items,
            &sub_png,
            std::slice::from_ref(&item_png),
        )
        .expect("生成 index.html");

        assert!(html.starts_with("<!doctype html><html lang=\"zh\">"));
        assert!(html.ends_with("</body></html>"));
        assert!(html.contains("<title>Shadowrocket 节点二维码</title>"));
        assert!(html.contains("Shadowrocket 节点二维码 · 2026-12-09 维护后"));
        assert!(html.contains("body{font-family:-apple-system"));
        assert!(html.contains("img{width:100%;max-width:260px"));
        assert!(html.contains("📲 一键订阅（1 条）"));
        assert!(html.contains(url));
        assert!(html.contains(clash_url));
        assert!(html.contains("alt=\"🇭🇰 HK 01 vless 0.3s\""));
        assert_eq!(html.matches("<div class=\"card").count(), 2);
        assert!(html.contains(&format!(
            "data:image/png;base64,{}",
            STANDARD.encode(&sub_png)
        )));
        assert!(html.contains(&format!(
            "data:image/png;base64,{}",
            STANDARD.encode(&item_png)
        )));
    }

    #[test]
    fn write_zip_contains_qr_and_subscription_files() {
        use std::io::Read;

        let dir = tempfile::tempdir().expect("临时目录");
        let item_png_path = dir.path().join("01-vless.png");
        let item_png = render_qr_png("vless://example", &item_png_path).expect("节点二维码");
        let sub_png = render_qr_png(
            "http://192.168.77.5:59192/shadowrocket-sub.txt",
            &dir.path().join("00-subscription.png"),
        )
        .expect("订阅二维码");
        write_subscription_files(dir.path(), &["vless://example".to_string()]).expect("文本产物");
        let items = vec![PhoneItem {
            label: "HK".to_string(),
            kind: "vless".to_string(),
            uri: "vless://example".to_string(),
            desc: "vless · hk1.example.com:443".to_string(),
            png: Some(item_png_path),
        }];

        write_zip(
            dir.path(),
            &items,
            &sub_png,
            std::slice::from_ref(&item_png),
        )
        .expect("生成 zip");

        let mut archive = zip::ZipArchive::new(
            std::fs::File::open(dir.path().join("shadowrocket-qr.zip")).expect("打开 zip"),
        )
        .expect("解析 zip");
        let mut names: Vec<String> = (0..archive.len())
            .map(|index| {
                archive
                    .by_index(index)
                    .expect("条目")
                    .name()
                    .expect("条目名应为合法 UTF-8")
                    .to_string()
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "00-subscription.png",
                "01-vless.png",
                "shadowrocket-nodes.txt",
                "shadowrocket-sub.txt",
            ]
        );
        let mut zipped_sub = Vec::new();
        archive
            .by_name("00-subscription.png")
            .expect("订阅二维码条目")
            .read_to_end(&mut zipped_sub)
            .expect("读取订阅二维码");
        assert_eq!(zipped_sub, sub_png);
        assert_eq!(
            zipped_sub,
            std::fs::read(dir.path().join("00-subscription.png")).expect("磁盘订阅二维码")
        );
        let mut zipped_item = Vec::new();
        archive
            .by_name("01-vless.png")
            .expect("节点二维码条目")
            .read_to_end(&mut zipped_item)
            .expect("读取节点二维码");
        assert_eq!(zipped_item, item_png);
        assert_eq!(
            zipped_item,
            std::fs::read(dir.path().join("01-vless.png")).expect("磁盘节点二维码")
        );
        let mut text = String::new();
        archive
            .by_name("shadowrocket-nodes.txt")
            .expect("nodes 条目")
            .read_to_string(&mut text)
            .expect("读取 nodes");
        let nl = if cfg!(windows) { "\r\n" } else { "\n" };
        assert_eq!(text, format!("vless://example{nl}"));
    }

    #[test]
    fn parse_verified_moves_objects_and_validates_shape() {
        let nodes = parse_verified(json!([{"type": "vless", "server": "a.example"}])).unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["server"], "a.example");
        assert!(parse_verified(json!({})).is_err());
        assert!(parse_verified(json!(["bad"])).is_err());
    }

    #[test]
    fn ipv6_hosts_are_bracketed_and_html_is_escaped() {
        assert_eq!(format_host_port("2001:db8::1", "443"), "[2001:db8::1]:443");
        assert_eq!(
            format_host_port("[2001:db8::1]", "443"),
            "[2001:db8::1]:443"
        );
        assert_eq!(format_host_port("1.2.3.4", "443"), "1.2.3.4:443");
        let node: Node = serde_json::json!({
            "type": "ss",
            "cipher": "aes-256-gcm",
            "password": "pw",
            "server": "2001:db8::1",
            "port": 443
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(ss_uri(&node, "v6").contains("@[2001:db8::1]:443#"));
        assert_eq!(
            escape_html("<script>\"'&"),
            "&lt;script&gt;&quot;&#39;&amp;"
        );
    }
}
