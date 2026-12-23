//! 节点清洗：把订阅里的脏字段修正成 mihomo 内核能接受的形式。
//!
//! 与 Python `cnodes/sanitize.py` 逐条规则对齐；无法修复时返回 `None`。
//! 布尔判定复用 `util::nbool`，网络白名单与 base64 解码复用 `parsing` 中的实现，
//! 避免两份规则漂移。

use serde_json::Value;

use crate::parsing::{b64decode_binascii, network_ok, py_int};
use crate::types::Node;
use crate::util::{nbool, truthy, value_string};

/// 零分配纯字节校验标准 UUID（`8-4-4-4-12` 十六进制）。
fn is_uuid_str(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, &b)| {
        if matches!(i, 8 | 13 | 18 | 23) {
            b == b'-'
        } else {
            b.is_ascii_hexdigit()
        }
    })
}

/// 外部订阅节点必须剥离的内部元数据与节点级出站路由控制字段。
///
/// 防止恶意订阅注入 `dialer-proxy`、`interface-name`、`routing-mark`
/// 覆盖临时内核直连隔离设置或污染最终 PC/手机订阅。
pub(crate) fn is_stripped_proxy_key(key: &str) -> bool {
    key.starts_with('_')
        || key.eq_ignore_ascii_case("dialer-proxy")
        || key.eq_ignore_ascii_case("interface-name")
        || key.eq_ignore_ascii_case("routing-mark")
}

/// 返回清洗后的副本；无法修复则返回 `None`。
pub fn clean_node(node: &Node) -> Option<Node> {
    let kind = node.get("type").and_then(Value::as_str)?;
    if !matches!(
        kind,
        "vless" | "vmess" | "trojan" | "ss" | "hysteria2" | "tuic"
    ) {
        return None;
    }

    let mut clean = Node::new();
    for (key, value) in node {
        if is_stripped_proxy_key(key) {
            continue;
        }
        clean.insert(key.clone(), value.clone());
    }

    match kind {
        "vless" => {
            if !uuid_ok(&clean) {
                return None;
            }
            let keep_flow = clean
                .get("flow")
                .map(|value| value.as_str() == Some("xtls-rprx-vision"))
                .unwrap_or(false);
            if nbool(&clean, "flow") && !keep_flow {
                clean.remove("flow");
            }
            if nbool(&clean, "reality-opts") {
                let (public_key, short_id) = reality_fields(&clean)?;
                if b64_urlsafe_len(&public_key) != Some(32) {
                    return None;
                }
                let short_id = if short_id_ok(&short_id) {
                    short_id
                } else {
                    String::new()
                };
                let opts = clean
                    .get_mut("reality-opts")
                    .and_then(Value::as_object_mut)?;
                opts.insert("short-id".into(), Value::String(short_id));
                opts.insert("public-key".into(), Value::String(public_key));
            }
            if !network_ok(&clean) {
                return None;
            }
        }
        "vmess" => {
            if !uuid_ok(&clean) {
                return None;
            }
            if !network_ok(&clean) {
                return None;
            }
            let alter_id = match clean.get("alterId") {
                Some(value) if truthy(value) => py_int(value).unwrap_or(0),
                _ => 0,
            };
            clean.insert("alterId".into(), Value::from(alter_id));
            if !nbool(&clean, "cipher") {
                clean.insert("cipher".into(), Value::String("auto".into()));
            }
        }
        "trojan" => {
            if !nbool(&clean, "password") {
                return None;
            }
            if !network_ok(&clean) {
                return None;
            }
        }
        "ss" => {
            if !nbool(&clean, "password") || !nbool(&clean, "cipher") {
                return None;
            }
        }
        "hysteria2" => {
            if !nbool(&clean, "password") {
                return None;
            }
            if nbool(&clean, "obfs") && !nbool(&clean, "obfs-password") {
                clean.remove("obfs");
                clean.remove("obfs-password");
            }
        }
        "tuic" => {
            if !uuid_ok(&clean) || !nbool(&clean, "password") {
                return None;
            }
        }
        _ => return None,
    }
    Some(clean)
}

/// Python `UUID_RE.match(str(node.get("uuid", "")))` 的完全匹配版本。
fn uuid_ok(node: &Node) -> bool {
    node.get("uuid")
        .and_then(Value::as_str)
        .is_some_and(is_uuid_str)
}

/// 读取并规范化 `reality-opts` 的 `public-key`/`short-id` 原始值。
fn reality_fields(node: &Node) -> Option<(String, String)> {
    let opts = node.get("reality-opts").and_then(Value::as_object)?;
    let public_key = opts
        .get("public-key")
        .filter(|value| truthy(value))
        .map(value_string)
        .unwrap_or_default()
        .trim()
        .to_string();
    let short_id = opts
        .get("short-id")
        .filter(|value| truthy(value))
        .map(value_string)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    Some((public_key, short_id))
}

/// Python `SHORT_ID_RE.fullmatch`：空串或不超过 8 组两位十六进制。
fn short_id_ok(text: &str) -> bool {
    text.len() <= 16 && text.len().is_multiple_of(2) && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// 近似 Python `base64.urlsafe_b64decode`：解码成功时返回字节数。
fn b64_urlsafe_len(text: &str) -> Option<usize> {
    let mut padded: String = text
        .chars()
        .map(|ch| match ch {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    padded.extend(std::iter::repeat_n(
        '=',
        (4 - padded.chars().count() % 4) % 4,
    ));
    b64decode_binascii(&padded).ok().map(|bytes| bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clean_node_strips_routing_control_and_meta_keys() {
        let node: Node = json!({
            "name": "n1",
            "type": "trojan",
            "server": "example.com",
            "port": 443,
            "password": "pw",
            "_src": "src:test",
            "dialer-proxy": "other",
            "Dialer-Proxy": "other2",
            "interface-name": "Meta",
            "Interface-Name": "utun3",
            "routing-mark": 1234,
            "Routing-Mark": 5678
        })
        .as_object()
        .unwrap()
        .clone();
        let cleaned = clean_node(&node).expect("valid trojan node");
        for forbidden in [
            "_src",
            "dialer-proxy",
            "Dialer-Proxy",
            "interface-name",
            "Interface-Name",
            "routing-mark",
            "Routing-Mark",
        ] {
            assert!(!cleaned.contains_key(forbidden), "should strip {forbidden}");
        }
    }

    #[test]
    fn is_uuid_str_and_unsupported_type_boundaries() {
        assert!(is_uuid_str("550e8400-e29b-41d4-a716-446655440000"));
        assert!(is_uuid_str("550E8400-E29B-41D4-A716-446655440000"));
        assert!(!is_uuid_str("550e8400-e29b-41d4-a716-44665544000"));
        assert!(!is_uuid_str("550e8400-e29b-41d4-a716-4466554400000"));
        assert!(!is_uuid_str("550e8400_e29b-41d4-a716-446655440000"));
        assert!(!is_uuid_str("550e8400-e29b-41d4-a716-44665544000g"));
        assert!(!is_uuid_str("550e8400-e29b-41d4-a716-44665544000é"));

        let vless_num_uuid: Node = json!({
            "type": "vless",
            "server": "example.com",
            "port": 443,
            "uuid": 12345
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(clean_node(&vless_num_uuid).is_none());

        let unknown_type: Node = json!({
            "type": "wireguard",
            "server": "example.com",
            "port": 51820
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(clean_node(&unknown_type).is_none());
    }
}
