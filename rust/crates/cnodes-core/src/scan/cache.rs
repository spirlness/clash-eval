use super::*;
pub(super) struct TcpRow {
    pub(super) server: String,
    pub(super) port: i64,
    pub(super) ip: Option<String>,
    pub(super) ms: i64,
    pub(super) node: Node,
}

pub(super) fn cache_key(node: &Node) -> String {
    format!(
        "{}:{}",
        server_string(node).to_lowercase(),
        util::ni64_or(node, "port", 0)
    )
}

/// 新格式：`{ "server:port": {"ip": ..., "ms": ...} }`；
/// 旧格式：`[[node, ip, ms], ...]`。无法解析的条目跳过（与 Python 相同）。
pub(super) fn load_tcp_cache(path: &Path) -> Result<HashMap<String, i64>> {
    let raw = read_json(path, Value::Null)?;
    let mut cache: HashMap<String, i64> = HashMap::new();
    match raw {
        Value::Object(entries) => {
            for (key, value) in entries {
                let ms = match &value {
                    Value::Object(fields) => fields.get("ms").and_then(util::value_i64),
                    // 旧式 list 值：Python 取 v[3]；字符串则取第 4 个字符。
                    Value::Array(items) => items.get(3).and_then(util::value_i64),
                    Value::String(text) => text
                        .chars()
                        .nth(3)
                        .and_then(|c| c.to_digit(10))
                        .map(i64::from),
                    _ => None,
                };
                if let Some(ms) = ms {
                    cache.insert(key, ms);
                }
            }
        }
        Value::Array(rows) => {
            for row in rows {
                let Value::Array(items) = row else { continue };
                if items.len() != 3 {
                    continue;
                }
                let Some(node) = items[0].as_object() else {
                    continue;
                };
                if items[2].is_null() {
                    continue;
                }
                let Some(ms) = util::value_i64(&items[2]) else {
                    continue;
                };
                let Some(server) = node.get("server") else {
                    continue;
                };
                let Some(port) = node.get("port").and_then(util::value_i64) else {
                    continue;
                };
                cache.insert(
                    format!("{}:{port}", value_string(server).to_lowercase()),
                    ms,
                );
            }
        }
        _ => {}
    }
    Ok(cache)
}

pub(super) fn save_tcp_cache(path: &Path, rows: &[TcpRow]) -> Result<()> {
    let mut out: Map<String, Value> = Map::new();
    for row in rows {
        let mut entry: Map<String, Value> = Map::new();
        entry.insert(
            "ip".to_string(),
            row.ip.clone().map(Value::String).unwrap_or(Value::Null),
        );
        entry.insert("ms".to_string(), Value::from(row.ms));
        out.insert(
            format!("{}:{}", row.server.to_lowercase(), row.port),
            Value::Object(entry),
        );
    }
    write_json(path, &Value::Object(out))?;
    Ok(())
}

pub(super) fn build_rows(
    tcp_c: &[Node],
    fresh: &HashMap<String, (String, i64)>,
    cache: &HashMap<String, i64>,
) -> Vec<TcpRow> {
    tcp_c
        .iter()
        .filter_map(|node| {
            let key = cache_key(node);
            let (ip, ms) = if let Some((ip, ms)) = fresh.get(&key) {
                (Some(ip.clone()), *ms)
            } else {
                (None, *cache.get(&key)?)
            };
            Some(TcpRow {
                server: server_string(node),
                port: util::ni64_or(node, "port", 0),
                ip,
                ms,
                node: node.clone(),
            })
        })
        .collect()
}
