//! 选点策略：电脑订阅的底座/地区直连，手机端的地区配额。
//!
//! 与 Python `cnodes/select.py` 一一对应：纯策略模块，不碰网络、不写文件。
//! 电脑端组装顺序固定为 `bases + existing_direct + new_direct + chained`，
//! 分组里的 proxies 与 Python 一样按首次出现去重。

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::types::{Config, Node, PcInfo, PhonePick};
use crate::util::{
    endpoint_key, https_verified, identity_key, nbool, ni64, nstr, strip_meta, truthy, value_string,
};

/// 手机端允许的协议。
const PHONE_TYPES: [&str; 5] = ["vless", "vmess", "trojan", "ss", "hysteria2"];

/// 底座节点名前缀（历史订阅与新增底座都用它识别）。
const BASE_PREFIX: &str = "BASE";

/// `_best` 缺失时的排序/比较哨兵值（与 Python 的 `99999` 一致）。
const MISSING_BEST_MS: i64 = 99999;

/// 底座协议优先级：数字越小越优先。
const BASE_RANK: [(&str, u8); 6] = [
    ("hysteria2", 0),
    ("tuic", 0),
    ("vless", 1),
    ("trojan", 2),
    ("ss", 3),
    ("vmess", 4),
];

/// 出口国旗帜；未收录的国家回退为代码本身。
const FLAGS: [(&str, &str); 23] = [
    ("US", "🇺🇸"),
    ("JP", "🇯🇵"),
    ("HK", "🇭🇰"),
    ("NL", "🇳🇱"),
    ("RO", "🇷🇴"),
    ("DE", "🇩🇪"),
    ("SG", "🇸🇬"),
    ("GB", "🇬🇧"),
    ("CH", "🇨🇭"),
    ("CA", "🇨🇦"),
    ("FR", "🇫🇷"),
    ("IT", "🇮🇹"),
    ("SE", "🇸🇪"),
    ("FI", "🇫🇮"),
    ("TR", "🇹🇷"),
    ("BG", "🇧🇬"),
    ("EE", "🇪🇪"),
    ("PL", "🇵🇱"),
    ("KR", "🇰🇷"),
    ("TW", "🇹🇼"),
    ("RU", "🇷🇺"),
    ("LT", "🇱🇹"),
    ("HR", "🇭🇷"),
];

/// 按地区配额挑选手机节点。
pub fn pick_phone(cfg: &Config, verified: &[Node]) -> Vec<PhonePick> {
    let quota = cfg.get_i64("phone.max_per_region", 2);
    let regions = cfg.get_string_list("phone.regions");
    let extras: HashSet<String> = cfg
        .get_string_list("phone.extra_regions")
        .into_iter()
        .collect();

    let mut ok: Vec<&Node> = verified
        .iter()
        .filter(|node| https_verified(node))
        .filter(|node| {
            nstr(node, "type")
                .map(|kind| PHONE_TYPES.contains(&kind))
                .unwrap_or(false)
        })
        .filter(|node| best(node).is_some_and(|value| value > 0))
        .collect();
    ok.sort_by_key(|node| best_or(node, MISSING_BEST_MS));

    let mut used: HashSet<(String, i64)> = HashSet::new();
    let mut picked: Vec<(Node, String)> = Vec::new();
    for cc in &regions {
        take_phone(&ok, &mut used, &mut picked, quota, |node| {
            nstr(node, "_exit") == Some(cc.as_str())
        });
    }
    if !extras.is_empty() {
        take_phone(&ok, &mut used, &mut picked, quota, |node| {
            nstr(node, "_exit").is_some_and(|exit| extras.contains(exit))
        });
    }

    let mut counter: HashMap<String, usize> = HashMap::new();
    let mut picks: Vec<PhonePick> = Vec::with_capacity(picked.len());
    for (node, cc) in picked {
        let seq = next_seq(&mut counter, &cc);
        let kind = nstr(&node, "type").unwrap_or_default();
        let label = format!(
            "{} {} {seq:02} {} {:.1}s",
            flag(&cc),
            cc,
            kind,
            best_or(&node, 0) as f64 / 1000.0
        );
        picks.push(PhonePick { node, label, cc });
    }
    picks
}

/// 在现有订阅基础上重建电脑端订阅，返回（订阅，统计）。
pub fn compose_pc(cfg: &Config, verified: &[Node], sub: &Value) -> Result<(Value, PcInfo)> {
    let keep_base_max_ms = cfg.get_i64("pc.keep_base_max_ms", 800);
    let base_max_ms = cfg.get_i64("pc.base_max_ms", 3500);
    let direct_max_ms = cfg.get_i64("pc.direct_max_ms", 4000);
    let max_bases = cfg.get_i64("pc.max_bases", 4);
    let direct_per_region = cfg.get_i64("pc.direct_per_region", 3);
    let regions = cfg.get_string_list("pc.regions");
    let mut group_regions = cfg.get_string_list("pc.group_regions");
    if group_regions.is_empty() {
        group_regions = vec!["US".to_string(), "JP".to_string(), "HK".to_string()];
    }
    let group_main = cfg.get_str("pc.group_main", "🚀 精选节点");
    let group_auto = cfg.get_str("pc.group_auto", "⚡ 自动优选");
    let group_base = cfg.get_str("pc.group_base", "🧱 链路底座");
    let test_url = cfg
        .get("clash.test_url")
        .map(value_string)
        .unwrap_or_else(|| "None".to_string());

    let surv: Vec<&Node> = verified
        .iter()
        .filter(|node| https_verified(node) && best(node).is_some_and(|value| value > 0))
        .collect();
    let mut best_of: HashMap<String, i64> = HashMap::new();
    for node in &surv {
        let ms = best_or(node, MISSING_BEST_MS);
        best_of
            .entry(identity_key(node))
            .and_modify(|prev| *prev = (*prev).min(ms))
            .or_insert(ms);
    }

    let root = sub
        .as_object()
        .ok_or_else(|| anyhow!("订阅格式错误：根节点不是对象"))?;
    let old_proxies = subscription_proxies(root)?;
    let mut kept: Vec<Node> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    for node in old_proxies {
        let name = nstr(node, "name")
            .ok_or_else(|| anyhow!("订阅节点缺少 name 字段"))?
            .to_string();
        let chained = nbool(node, "dialer-proxy");
        let is_base = name.starts_with(BASE_PREFIX);
        let keep = chained
            || best_of
                .get(&identity_key(node))
                .is_some_and(|best| !is_base || *best <= keep_base_max_ms);
        if keep {
            kept.push(node.clone());
        } else {
            dropped.push(name);
        }
    }

    // 旧底座：原配置必须通过验证且延迟达标。
    // 正常情况下节点不会同时是 base 与 chained，直接移动所有权避免冗余深拷贝。
    let mut bases: Vec<Node> = Vec::new();
    let mut existing_direct: Vec<Node> = Vec::new();
    let mut chained: Vec<Node> = Vec::new();
    for node in kept {
        let is_base = node_name(&node).starts_with(BASE_PREFIX);
        let is_chained = nbool(&node, "dialer-proxy");
        if is_base && is_chained {
            bases.push(node.clone());
            chained.push(node);
        } else if is_base {
            bases.push(node);
        } else if is_chained {
            chained.push(node);
        } else {
            existing_direct.push(node);
        }
    }
    let mut base_eps: HashSet<(String, i64)> = bases.iter().map(endpoint_key).collect();
    let mut used_names: HashSet<String> = bases
        .iter()
        .chain(&existing_direct)
        .chain(&chained)
        .map(node_name)
        .collect();
    // Historical dialer references must not bind to a different newly generated proxy.
    used_names.extend(dropped.iter().cloned());

    // 新底座：按协议优先级 + 延迟排序，同服务器只取一个。
    let mut candidates: Vec<&Node> = surv
        .iter()
        .copied()
        .filter(|node| !base_eps.contains(&endpoint_key(node)))
        .filter(|node| best_or(node, MISSING_BEST_MS) <= base_max_ms)
        .filter(|node| nstr(node, "type").and_then(base_rank).is_some())
        .collect();
    candidates.sort_by_key(|node| {
        (
            nstr(node, "type").and_then(base_rank).unwrap_or(9),
            best_or(node, MISSING_BEST_MS),
        )
    });

    let mut picked_bases: Vec<Node> = Vec::new();
    let mut used_servers: HashSet<String> = bases.iter().map(node_server).collect();
    for node in candidates {
        if (bases.len() + picked_bases.len()) as i64 >= max_bases {
            break;
        }
        let server = node_server(node);
        if used_servers.contains(&server) {
            continue;
        }
        used_servers.insert(server);
        let (mut proxy, kind) = output_proxy(node);
        let name = new_base_name(&kind, &mut used_names);
        proxy.insert("name".to_string(), Value::String(name));
        picked_bases.push(proxy);
    }
    let new_base_names: Vec<String> = picked_bases.iter().map(node_name).collect();
    base_eps.extend(picked_bases.iter().map(endpoint_key));
    bases.extend(picked_bases);
    let base_names: Vec<String> = bases.iter().map(node_name).collect();

    if bases.is_empty() && !chained.is_empty() {
        dropped.extend(chained.iter().map(node_name));
        chained.clear();
    }

    // 历史直连可能与底座同端点（Python 注释：用于保留 HK/US 地区分组），
    // 这里只保证本轮新增不重复。
    let mut existing_eps: HashSet<(String, i64)> = base_eps;
    existing_eps.extend(existing_direct.iter().map(endpoint_key));

    let mut counter: HashMap<String, usize> = HashMap::new();
    for node in &existing_direct {
        let name = node_name(node);
        if let Some(cc) = regions.iter().find(|cc| name.starts_with(cc.as_str())) {
            next_seq(&mut counter, cc);
        }
    }

    // 预先按延迟做一次稳定排序，各地区直接顺序扫描，避免按地区重复分配与排序。
    let mut surv_by_best = surv.clone();
    surv_by_best.sort_by_key(|node| best_or(node, MISSING_BEST_MS));

    let mut new_direct: Vec<Node> = Vec::new();
    let mut new_direct_names: Vec<String> = Vec::new();
    for cc in &regions {
        let mut got = 0i64;
        for &node in &surv_by_best {
            if got >= direct_per_region {
                break;
            }
            if nstr(node, "_exit") != Some(cc.as_str()) {
                continue;
            }
            let best_ms = best_or(node, MISSING_BEST_MS);
            if best_ms > direct_max_ms {
                continue;
            }
            let endpoint = endpoint_key(node);
            if existing_eps.contains(&endpoint) {
                continue;
            }
            existing_eps.insert(endpoint);
            let (mut proxy, kind) = output_proxy(node);
            let name = loop {
                let seq = next_seq(&mut counter, cc);
                let name = format!("{cc}{seq:02}-{kind}-direct-{:.2}s", best_ms as f64 / 1000.0);
                if used_names.insert(name.clone()) {
                    break name;
                }
            };
            got += 1;
            new_direct_names.push(name.clone());
            proxy.insert("name".to_string(), Value::String(name));
            new_direct.push(proxy);
        }
    }

    let mut direct_names: Vec<String> =
        Vec::with_capacity(existing_direct.len() + new_direct_names.len());
    direct_names.extend(existing_direct.iter().map(node_name));
    direct_names.extend(new_direct_names.iter().cloned());

    let mut proxies: Vec<Node> =
        Vec::with_capacity(bases.len() + existing_direct.len() + new_direct.len() + chained.len());
    proxies.extend(bases);
    proxies.extend(existing_direct);
    proxies.extend(new_direct);
    proxies.extend(chained);
    let mut seen_names: HashSet<String> = HashSet::new();
    proxies.retain(|node| seen_names.insert(node_name(node)));
    if proxies.is_empty() {
        bail!("没有可用节点，取消构建");
    }

    let names: Vec<String> = proxies.iter().map(node_name).collect();

    let direct_set: HashSet<&str> = direct_names.iter().map(String::as_str).collect();
    let base_set: HashSet<&str> = base_names.iter().map(String::as_str).collect();
    let others: Vec<&String> = names
        .iter()
        .filter(|name| !direct_set.contains(name.as_str()) && !base_set.contains(name.as_str()))
        .collect();

    let mut auto_names: Vec<String> = vec![group_auto.clone()];
    let mut regions_present: Vec<(String, Vec<String>)> = Vec::new();
    for cc in &group_regions {
        let got: Vec<String> = names
            .iter()
            .filter(|name| name.starts_with(cc.as_str()))
            .cloned()
            .collect();
        if !got.is_empty() {
            auto_names.push(auto_group_name(cc));
            regions_present.push((cc.clone(), got));
        }
    }

    let mut main_proxies: Vec<String> = auto_names;
    main_proxies.extend(direct_names);
    main_proxies.extend(others.into_iter().cloned());
    main_proxies.extend(base_names.iter().cloned());
    main_proxies.push("DIRECT".to_string());
    let mut seen_main: HashSet<String> = HashSet::new();
    main_proxies.retain(|name| seen_main.insert(name.clone()));

    let mut main_group = Map::new();
    main_group.insert("name".to_string(), Value::String(group_main));
    main_group.insert("type".to_string(), Value::String("select".to_string()));
    main_group.insert(
        "proxies".to_string(),
        Value::Array(main_proxies.into_iter().map(Value::String).collect()),
    );
    let mut groups: Vec<Value> = vec![Value::Object(main_group)];
    groups.push(url_test_group(&group_auto, &names, &test_url, 300, 200));
    for (cc, got) in &regions_present {
        groups.push(url_test_group(
            &auto_group_name(cc),
            got,
            &test_url,
            300,
            200,
        ));
    }
    if !base_names.is_empty() {
        groups.push(url_test_group(
            &group_base,
            &base_names,
            &test_url,
            120,
            150,
        ));
    }

    let total = proxies.len();
    let mut data: Map<String, Value> = (*root).clone();
    data.insert(
        "proxies".to_string(),
        Value::Array(proxies.into_iter().map(Value::Object).collect()),
    );
    data.insert("proxy-groups".to_string(), Value::Array(groups));

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for node in &surv {
        *counts.entry(exit_or(node, "?")).or_insert(0) += 1;
    }
    let info = PcInfo {
        surv: surv.len(),
        bases: base_names,
        new_bases: new_base_names,
        dropped,
        new_direct: new_direct_names,
        counts,
        total,
    };
    Ok((Value::Object(data), info))
}

/// 出口国分布摘要，例如 `HK:5, US:4`；计数相同的按首次出现顺序。
pub fn summarize_regions(nodes: &[Node]) -> String {
    let mut pairs: Vec<(String, usize)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for node in nodes {
        let key = match node.get("_exit") {
            Some(Value::Null) | None => "None".to_string(),
            Some(value) => value_string(value),
        };
        match index.get(&key) {
            Some(&slot) => pairs[slot].1 += 1,
            None => {
                index.insert(key.clone(), pairs.len());
                pairs.push((key, 1));
            }
        }
    }
    // 稳定排序：计数相同保持首次出现顺序（与 Counter.most_common 一致）。
    pairs.sort_by_key(|a| std::cmp::Reverse(a.1));
    pairs
        .iter()
        .map(|(key, count)| format!("{key}:{count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------------------
// 私有辅助
// ---------------------------------------------------------------------------

fn take_phone(
    ok: &[&Node],
    used: &mut HashSet<(String, i64)>,
    picked: &mut Vec<(Node, String)>,
    quota: i64,
    pred: impl Fn(&Node) -> bool,
) {
    let mut got = 0i64;
    for node in ok {
        if got >= quota {
            break;
        }
        if !pred(node) {
            continue;
        }
        let endpoint = endpoint_key(node);
        if used.contains(&endpoint) {
            continue;
        }
        used.insert(endpoint);
        picked.push(((*node).clone(), exit_or(node, "XX")));
        got += 1;
    }
}

fn best(node: &Node) -> Option<i64> {
    ni64(node, "_best")
}

fn best_or(node: &Node, default: i64) -> i64 {
    best(node).unwrap_or(default)
}

/// 递增计数器并返回新序号（Python `Counter` 的自增语义）。
fn next_seq(counter: &mut HashMap<String, usize>, key: &str) -> usize {
    let slot = counter.entry(key.to_string()).or_insert(0);
    *slot += 1;
    *slot
}

/// 去掉流水线元数据与出站路由控制字段，并返回协议类型，供底座/直连重命名复用。
fn output_proxy(node: &Node) -> (Node, String) {
    let mut proxy = strip_meta(node);
    proxy.retain(|key, _| !crate::sanitize::is_stripped_proxy_key(key));
    let kind = nstr(&proxy, "type").unwrap_or_default().to_string();
    (proxy, kind)
}

fn auto_group_name(cc: &str) -> String {
    format!("{} {}自动", flag(cc), cc)
}

fn exit_or(node: &Node, default: &str) -> String {
    match node.get("_exit") {
        Some(value) if truthy(value) => value_string(value),
        _ => default.to_string(),
    }
}

fn base_rank(kind: &str) -> Option<u8> {
    BASE_RANK
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, rank)| *rank)
}

fn flag(cc: &str) -> &str {
    FLAGS
        .iter()
        .find(|(code, _)| *code == cc)
        .map(|(_, emoji)| *emoji)
        .unwrap_or(cc)
}

fn node_name(node: &Node) -> String {
    nstr(node, "name").unwrap_or_default().to_string()
}

fn node_server(node: &Node) -> String {
    node.get("server")
        .map(value_string)
        .unwrap_or_default()
        .to_lowercase()
}

fn new_base_name(kind: &str, used_names: &mut HashSet<String>) -> String {
    let mut index = 0usize;
    loop {
        let name = format!("{BASE_PREFIX}{index}-{kind}");
        if used_names.insert(name.clone()) {
            return name;
        }
        index += 1;
    }
}

fn url_test_group(
    name: &str,
    proxies: &[String],
    url: &str,
    interval: i64,
    tolerance: i64,
) -> Value {
    let mut group = Map::new();
    group.insert("name".to_string(), Value::String(name.to_string()));
    group.insert("type".to_string(), Value::String("url-test".to_string()));
    group.insert(
        "proxies".to_string(),
        Value::Array(proxies.iter().cloned().map(Value::String).collect()),
    );
    group.insert("url".to_string(), Value::String(url.to_string()));
    group.insert("interval".to_string(), json!(interval));
    group.insert("tolerance".to_string(), json!(tolerance));
    Value::Object(group)
}

fn subscription_proxies(root: &Map<String, Value>) -> Result<Vec<&Node>> {
    let items = match root.get("proxies") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => bail!("订阅 proxies 字段不是列表"),
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item.as_object() {
            Some(node) => out.push(node),
            None => bail!("订阅 proxies 中存在非对象节点"),
        }
    }
    Ok(out)
}

#[test]
fn direct_name_skips_occupied_sequence() {
    let mut cfg = Config {
        data: crate::config::defaults(),
        root: Default::default(),
        source: None,
    };
    cfg.data["pc"]["max_bases"] = json!(0);
    let old = json!({"name":"US02-ss-direct-0.20s","server":"a.example","type":"ss","port":443});
    let mut first = old.clone();
    first["_https_ok"] = json!(true);
    first["_exit"] = json!("US");
    first["_best"] = json!(200);
    let mut second = first.clone();
    second["server"] = json!("b.example");
    let verified: Vec<Node> = serde_json::from_value(json!([first, second])).unwrap();
    let (result, info) = compose_pc(&cfg, &verified, &json!({"proxies":[old]})).unwrap();
    assert_eq!(info.new_direct, ["US03-ss-direct-0.20s"]);
    assert_eq!(result["proxies"][1]["server"], "b.example");
}

#[test]
fn output_proxy_strips_routing_control_fields() {
    let node: Node = json!({
        "name": "n1",
        "type": "vless",
        "_best": 100,
        "dialer-proxy": "p",
        "interface-name": "Meta",
        "routing-mark": 42
    })
    .as_object()
    .unwrap()
    .clone();
    let (proxy, kind) = output_proxy(&node);
    assert_eq!(kind, "vless");
    assert!(!proxy.contains_key("_best"));
    assert!(!proxy.contains_key("dialer-proxy"));
    assert!(!proxy.contains_key("interface-name"));
    assert!(!proxy.contains_key("routing-mark"));
}

#[test]
fn compose_pc_preserves_stable_order_and_ownership_assembly() {
    let mut cfg = Config {
        data: crate::config::defaults(),
        root: Default::default(),
        source: None,
    };
    cfg.data["pc"]["max_bases"] = json!(1);
    cfg.data["pc"]["direct_per_region"] = json!(2);
    cfg.data["pc"]["regions"] = json!(["HK", "US"]);
    cfg.data["pc"]["group_regions"] = json!(["HK", "US"]);
    cfg.data["pc"]["keep_base_max_ms"] = json!(800);
    cfg.data["pc"]["base_max_ms"] = json!(1000);
    cfg.data["pc"]["direct_max_ms"] = json!(2000);

    let old_base = json!({"name":"BASE0-vless","server":"base.old","type":"vless","port":443});
    let old_direct =
        json!({"name":"HK01-ss-direct-0.30s","server":"hk.old","type":"ss","port":443});
    let old_chained = json!({"name":"Chain01","server":"chain.old","type":"trojan","port":443,"dialer-proxy":"BASE0-vless"});
    let old_dropped =
        json!({"name":"US01-ss-direct-0.90s","server":"dead.old","type":"ss","port":443});

    let verified: Vec<Node> = serde_json::from_value(json!([
        // 旧直连：在 verified 中存活，应保留并推动 HK 序号从 02 开始。
        {"name":"hk-old-surv","server":"hk.old","type":"ss","port":443,"_https_ok":true,"_exit":"HK","_best":320},
        // 新底座：hy2 优先级高于 vless，应被选为新增底座（且与 old_base 不同服务器）。
        {"name":"new-hy2","server":"base.new","type":"hysteria2","port":443,"_https_ok":true,"_exit":"SG","_best":500},
        // HK 同延迟节点：应保持输入稳定顺序 hk-tie-1 在 hk-tie-2 前。
        {"name":"hk-tie-1","server":"hk1.new","type":"vless","port":443,"_https_ok":true,"_exit":"HK","_best":300},
        {"name":"hk-tie-2","server":"hk2.new","type":"vless","port":443,"_https_ok":true,"_exit":"HK","_best":300},
        {"name":"hk-slow","server":"hk3.new","type":"vless","port":443,"_https_ok":true,"_exit":"HK","_best":450},
        // US 节点：按延迟升序选取 us-fast 再 us-mid，跳过超阈值节点。
        {"name":"us-slow","server":"us1.new","type":"ss","port":443,"_https_ok":true,"_exit":"US","_best":2500},
        {"name":"us-mid","server":"us2.new","type":"ss","port":443,"_https_ok":true,"_exit":"US","_best":700},
        {"name":"us-fast","server":"us3.new","type":"ss","port":443,"_https_ok":true,"_exit":"US","_best":200},
    ]))
    .unwrap();

    let sub = json!({
        "proxies": [old_base, old_direct, old_chained, old_dropped]
    });
    let (result, info) = compose_pc(&cfg, &verified, &sub).unwrap();
    let names: Vec<&str> = result["proxies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(info.new_bases, vec!["BASE0-hysteria2"]);
    assert_eq!(info.bases, vec!["BASE0-hysteria2"]);
    assert_eq!(info.dropped, vec!["BASE0-vless", "US01-ss-direct-0.90s"]);
    assert_eq!(
        info.new_direct,
        vec![
            "HK02-vless-direct-0.30s",
            "HK03-vless-direct-0.30s",
            "US01-ss-direct-0.20s",
            "US02-ss-direct-0.70s",
        ]
    );
    assert_eq!(
        names,
        vec![
            "BASE0-hysteria2",
            "HK01-ss-direct-0.30s",
            "HK02-vless-direct-0.30s",
            "HK03-vless-direct-0.30s",
            "US01-ss-direct-0.20s",
            "US02-ss-direct-0.70s",
            "Chain01",
        ]
    );
    assert_eq!(
        result["proxies"][2]["server"], "hk1.new",
        "同延迟应保持稳定顺序"
    );
    assert_eq!(result["proxies"][3]["server"], "hk2.new");
    assert_eq!(info.total, names.len());
}
