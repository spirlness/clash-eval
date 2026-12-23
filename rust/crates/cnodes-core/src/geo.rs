//! 服务器侧地理标注：域名解析 + 离线 `Country.mmdb` 国别查询（可选回退 `ip-api`）。
//!
//! 用于「按服务器所在国筛节点」（例如只扫香港），避免逐条连接测出口：
//!
//! - 域名并发解析并缓存到 `dns-cache.json`（`std::net::ToSocketAddrs`，只取公网 IPv4）；
//! - IP 优先查询离线 `Country.mmdb`；仅当缺少数据库且显式启用 `geo.online_fallback` 时，
//!   按每批 100 条直连请求 `http://ip-api.com/batch`（批间限速）；
//! - 国别缓存 `ip-geo.json`，标注结果写 `pool-geo.json`，并向每个节点写入 `_srv_cc`。

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use serde_json::{Map, Value};

use crate::types::{Config, GeoArgs, GeoInfo, Node, Run};
use crate::util::{self, log, value_string};

/// ip-api 批量查询端点（字段与 Python 完全一致）。
const IP_API_URL: &str = "http://ip-api.com/batch?fields=status,countryCode,query";
/// 单批上限（ip-api 限制 100 条）。
const BATCH_SIZE: usize = 100;
/// 批间隔毫秒数，遵守 ip-api 的限速。
const BATCH_DELAY_MS: u64 = 4200;
/// 默认 DNS 并发数（与 Python `workers=300` 一致）。
const DNS_WORKERS: usize = 300;
/// 直连 HTTP 超时（与 Python `timeout=30` 一致）。
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// `ipaddress.ip_address(s)` 的近似实现：标准 IPv4/IPv6 字面量。
///
/// 对应 Python 的 `_is_ip`；用于区分「服务器是 IP 还是域名」。
pub fn is_ip(s: &str) -> bool {
    s.parse::<IpAddr>().is_ok()
}

/// 并发解析域名并维护 `dns-cache.json`。
///
/// 缓存命中直接复用；未命中的域名用 `ToSocketAddrs` 解析并取第一个 IPv4
/// （等价于 Python 的 `AF_INET` 查询），失败记为 `null`。只有存在待解析项时才回写缓存。
pub fn resolve_domains(
    domains: &[String],
    cache_path: &Path,
    workers: usize,
) -> Result<Map<String, Value>> {
    let mut cache = read_cache(cache_path)?;
    let todo: Vec<String> = domains
        .iter()
        .filter(|domain| !cache.get(domain.as_str()).is_some_and(Value::is_string))
        .cloned()
        .collect();
    log(format!(
        "域名解析：共 {}，待解析 {}",
        domains.len(),
        todo.len()
    ));
    if todo.is_empty() {
        return Ok(cache);
    }

    let threads = workers.max(1).min(todo.len());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .context("创建 DNS 线程池失败")?;
    let resolved: Vec<(String, Option<String>)> = pool.install(|| {
        todo.par_iter()
            .map(|domain| (domain.clone(), resolve_one(domain)))
            .collect()
    });

    for (domain, ip) in resolved {
        cache.insert(domain, ip.map_or(Value::Null, Value::String));
    }
    util::write_json(cache_path, &cache)?;
    Ok(cache)
}

/// 离线查询 IP 国别并维护 `ip-geo.json`（使用本地 `Country.mmdb`，零明文网络请求）。
pub fn lookup_countries_offline(
    ips: &[String],
    cache_path: &Path,
    mmdb_path: &Path,
) -> Result<Map<String, Value>> {
    offline_cached(ips, cache_path, mmdb_path, read_cache(cache_path)?)
}

fn offline_cached(
    ips: &[String],
    cache_path: &Path,
    mmdb_path: &Path,
    mut cache: Map<String, Value>,
) -> Result<Map<String, Value>> {
    let todo: Vec<String> = ips
        .iter()
        .filter(|ip| !cache.contains_key(ip.as_str()))
        .cloned()
        .collect();
    log(format!(
        "IP 国别离线查询：共 {}，待查 {}",
        ips.len(),
        todo.len()
    ));
    if todo.is_empty() {
        return Ok(cache);
    }
    let db = crate::mmdb::CountryDb::open(mmdb_path)?;
    for ip in todo {
        let cc = ip
            .parse::<IpAddr>()
            .ok()
            .and_then(|addr| db.lookup_country(addr).ok().flatten());
        cache.insert(ip, cc.map(Value::String).unwrap_or(Value::Null));
    }
    util::write_json(cache_path, &cache)?;
    Ok(cache)
}

/// 批量查询 IP 国别并维护 `ip-geo.json`（在线明文 HTTP 回退实现）。
///
/// 每批最多 100 条，批间休眠 4.2s；请求走 `no_proxy` 直连。单批失败只记日志并继续，
/// 每批结束后都会把缓存落盘（与 Python 行为一致）。
pub fn batch_country(ips: &[String], cache_path: &Path) -> Result<Map<String, Value>> {
    online_cached(ips, cache_path, read_cache(cache_path)?)
}

fn online_cached(
    ips: &[String],
    cache_path: &Path,
    mut cache: Map<String, Value>,
) -> Result<Map<String, Value>> {
    let todo: Vec<String> = ips
        .iter()
        .filter(|ip| !cache.contains_key(ip.as_str()))
        .cloned()
        .collect();
    log(format!(
        "IP 国别查询：共 {}，待查 {}",
        ips.len(),
        todo.len()
    ));
    if todo.is_empty() {
        return Ok(cache);
    }

    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(HTTP_TIMEOUT)
        .build()
        .context("创建直连 HTTP 客户端失败")?;

    for (index, chunk) in todo.chunks(BATCH_SIZE).enumerate() {
        let body = serde_json::to_string(chunk).context("序列化 IP 批次失败")?;
        let response = client
            .post(IP_API_URL)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .and_then(|resp| resp.error_for_status())
            .and_then(|resp| resp.text());
        match response {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(Value::Array(rows)) => {
                    for row in rows {
                        let Value::Object(row) = row else { continue };
                        let Some(Value::String(query)) = row.get("query") else {
                            continue;
                        };
                        let country = row.get("countryCode").cloned().unwrap_or(Value::Null);
                        cache.insert(query.clone(), country);
                    }
                }
                Ok(_) => log(format!("  批次 {} 失败：响应不是数组", index + 1)),
                Err(err) => log(format!("  批次 {} 失败：{err}", index + 1)),
            },
            Err(err) => log(format!("  批次 {} 失败：{err}", index + 1)),
        }
        util::write_json(cache_path, &cache)?;
        let done = ((index + 1) * BATCH_SIZE).min(todo.len());
        log(format!("  已查 {done}/{}", todo.len()));
        if done < todo.len() {
            std::thread::sleep(Duration::from_millis(BATCH_DELAY_MS));
        }
    }
    Ok(cache)
}

/// 服务器国别分布：按数量降序，同数量保持首次出现顺序（Python `Counter.most_common`）。
pub fn country_distribution(pool: &[Node]) -> Vec<(String, usize)> {
    let mut order: Vec<String> = Vec::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for node in pool {
        let cc: Cow<'_, str> = match node.get("_srv_cc") {
            Some(Value::String(s)) => {
                if s.is_empty() {
                    Cow::Borrowed("?")
                } else {
                    Cow::Borrowed(s.as_str())
                }
            }
            Some(value) if util::truthy(value) => Cow::Owned(value_string(value)),
            _ => Cow::Borrowed("?"),
        };
        if let Some(slot) = counts.get_mut(cc.as_ref()) {
            *slot += 1;
        } else {
            let owned = cc.into_owned();
            order.push(owned.clone());
            counts.insert(owned, 1);
        }
    }
    let mut dist: Vec<(String, usize)> = order
        .into_iter()
        .map(|cc| {
            let count = counts.get(&cc).copied().unwrap_or(0);
            (cc, count)
        })
        .collect();
    dist.sort_by_key(|a| std::cmp::Reverse(a.1));
    dist
}

/// `geo` 子命令：读 `pool.json`、解析/查询服务器国别、写 `pool-geo.json`。
pub fn run(cfg: &Config, run: &Run, args: &GeoArgs) -> Result<GeoInfo> {
    let pool_path = run.file("pool.json");
    let pool_value = util::read_json(&pool_path, Value::Null)?;
    if pool_value.is_null() {
        bail!("{} 缺少 pool.json，请先运行 `cnodes.cmd pool`", run.name());
    }
    let Value::Array(items) = pool_value else {
        bail!("{} 不是节点数组", pool_path.display());
    };
    let mut pool: Vec<Node> = Vec::with_capacity(items.len());
    for item in items {
        let Value::Object(node) = item else {
            bail!("{} 存在非对象节点", pool_path.display());
        };
        pool.push(node);
    }

    let mut servers: BTreeSet<String> = BTreeSet::new();
    for node in &pool {
        if let Some(server) = node.get("server").filter(|value| util::truthy(value)) {
            servers.insert(value_string(server));
        }
    }
    let domains: Vec<String> = servers.iter().filter(|s| !is_ip(s)).cloned().collect();
    let dns = resolve_domains(&domains, &run.file("dns-cache.json"), DNS_WORKERS)?;

    let mut ips: BTreeSet<String> = servers.iter().filter(|s| is_ip(s)).cloned().collect();
    for ip in dns.values() {
        if let Value::String(ip) = ip {
            if !ip.is_empty() {
                ips.insert(ip.clone());
            }
        }
    }
    let ips: Vec<String> = ips.into_iter().collect();
    let geo_cache = run.file("ip-geo.json");
    let cached = read_cache(&geo_cache)?;
    let geo = if ips.iter().all(|ip| cached.contains_key(ip.as_str())) {
        cached
    } else {
        let mmdb_path = cfg
            .path("paths.coretest", Some("coretest"))?
            .join("Country.mmdb");
        if mmdb_path.is_file() {
            offline_cached(&ips, &geo_cache, &mmdb_path, cached)?
        } else if cfg.get_bool("geo.online_fallback", false) {
            log("!! 未找到离线 Country.mmdb，按 geo.online_fallback 回退至在线 ip-api 查询");
            online_cached(&ips, &geo_cache, cached)?
        } else {
            bail!(
                "缺少离线地理库 {}，请先运行 `cnodes init` 准备 Country.mmdb（若确需回退明文 ip-api 在线查询，可在 settings.yaml 中设置 geo.online_fallback: true）",
                mmdb_path.display()
            );
        }
    };

    for node in &mut pool {
        let cc = {
            let server: Cow<'_, str> = match node.get("server") {
                Some(Value::String(s)) => Cow::Borrowed(s.as_str()),
                Some(value) => Cow::Owned(value_string(value)),
                None => Cow::Borrowed(""),
            };
            let ip = if is_ip(server.as_ref()) {
                Some(server.as_ref())
            } else {
                dns.get(server.as_ref()).and_then(|value| match value {
                    Value::String(ip) if !ip.is_empty() => Some(ip.as_str()),
                    _ => None,
                })
            };
            ip.and_then(|ip_str| geo.get(ip_str).cloned())
                .unwrap_or(Value::Null)
        };
        node.insert("_srv_cc".to_string(), cc);
    }

    util::write_json(&run.file("pool-geo.json"), &pool)?;

    let dist = country_distribution(&pool);
    let summary = dist
        .iter()
        .take(12)
        .map(|(cc, count)| format!("{cc}:{count}"))
        .collect::<Vec<_>>()
        .join(", ");
    log(format!("服务器国别分布：{summary}"));

    let country = args.country.as_deref().unwrap_or("").to_uppercase();
    if !country.is_empty() {
        let hits = pool
            .iter()
            .filter(|node| node.get("_srv_cc").and_then(Value::as_str) == Some(country.as_str()))
            .count();
        log(format!("{country} 候选：{hits}"));
    }

    let dist_map: BTreeMap<String, usize> = dist.into_iter().collect();
    Ok(GeoInfo {
        geo: dist_map,
        country,
    })
}

/// 解析单个域名的 IP 地址（优先 IPv4，无 IPv4 时回退 IPv6）。
fn resolve_one(domain: &str) -> Option<String> {
    let addrs = (domain, 443u16).to_socket_addrs().ok()?;
    let mut fallback_v6 = None;
    for addr in addrs {
        match addr {
            SocketAddr::V4(v4) => return Some(v4.ip().to_string()),
            SocketAddr::V6(v6) if fallback_v6.is_none() => {
                fallback_v6 = Some(v6.ip().to_string());
            }
            _ => {}
        }
    }
    fallback_v6
}

/// 读取缓存对象；缺失、`null` 或其他「假值」内容都当作空缓存。
///
/// 对应 Python 的 `read_json(path, {}) or {}`：空数组、`0`、`""`、`false` 都会
/// 退化成空缓存继续运行；只有非空且非对象的缓存才报错。
fn read_cache(path: &Path) -> Result<Map<String, Value>> {
    match util::read_json(path, Value::Object(Map::new()))? {
        Value::Object(map) => Ok(map),
        value if !util::truthy(&value) => Ok(Map::new()),
        _ => bail!("{} 不是 JSON 对象", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;
    use serde_json::json;

    fn node(value: Value) -> Node {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn country_distribution_borrows_strings_and_preserves_order() {
        let pool = vec![
            node(json!({"_srv_cc": "SG"})),
            node(json!({"_srv_cc": "HK"})),
            node(json!({"_srv_cc": ""})),
            node(json!({"_srv_cc": null})),
            node(json!({})),
            node(json!({"_srv_cc": "HK"})),
            node(json!({"_srv_cc": "US"})),
            node(json!({"_srv_cc": "SG"})),
            node(json!({"_srv_cc": 7})),
            node(json!({"_srv_cc": 0})),
            node(json!({"_srv_cc": false})),
            node(json!({"_srv_cc": 7})),
        ];
        assert_eq!(
            country_distribution(&pool),
            vec![
                ("?".to_string(), 5),
                ("SG".to_string(), 2),
                ("HK".to_string(), 2),
                ("7".to_string(), 2),
                ("US".to_string(), 1),
            ]
        );
    }

    #[test]
    fn geo_run_annotates_cached_ips_domains_and_missing_servers() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            data: config::defaults(),
            source: None,
            root: dir.path().to_path_buf(),
        };
        let run = Run {
            path: dir.path().join("run"),
        };
        std::fs::create_dir_all(&run.path).unwrap();

        let pool = json!([
            {"name": "ip4", "server": "1.1.1.1"},
            {"name": "ip6", "server": "2001:db8::1"},
            {"name": "dom-hk", "server": "hk.example.test"},
            {"name": "dom-empty", "server": "empty.example.test"},
            {"name": "dom-null-geo", "server": "nullgeo.example.test"},
            {"name": "missing"},
            {"name": "num", "server": 12345}
        ]);
        let dns_cache = json!({
            "hk.example.test": "2.2.2.2",
            "empty.example.test": "",
            "nullgeo.example.test": "4.4.4.4",
            "12345": "3.3.3.3"
        });
        let ip_geo = json!({
            "1.1.1.1": "US",
            "2001:db8::1": "JP",
            "2.2.2.2": "HK",
            "3.3.3.3": "HK",
            "4.4.4.4": null
        });
        util::write_json(&run.file("pool.json"), &pool).unwrap();
        util::write_json(&run.file("dns-cache.json"), &dns_cache).unwrap();
        util::write_json(&run.file("ip-geo.json"), &ip_geo).unwrap();

        let info = super::run(
            &cfg,
            &run,
            &GeoArgs {
                country: Some("hk".to_string()),
                ..GeoArgs::default()
            },
        )
        .unwrap();
        assert_eq!(info.country, "HK");
        assert_eq!(info.geo.get("HK"), Some(&2));
        assert_eq!(info.geo.get("US"), Some(&1));
        assert_eq!(info.geo.get("JP"), Some(&1));
        assert_eq!(info.geo.get("?"), Some(&3));

        let annotated: Value = util::read_json(&run.file("pool-geo.json"), Value::Null).unwrap();
        let ccs: Vec<(&str, Value)> = annotated
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n["name"].as_str().unwrap(), n["_srv_cc"].clone()))
            .collect();
        assert_eq!(
            ccs,
            vec![
                ("ip4", json!("US")),
                ("ip6", json!("JP")),
                ("dom-hk", json!("HK")),
                ("dom-empty", json!(null)),
                ("dom-null-geo", json!(null)),
                ("missing", json!(null)),
                ("num", json!("HK")),
            ]
        );
    }
}
