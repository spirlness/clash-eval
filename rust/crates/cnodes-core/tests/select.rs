//! E2E：Rust `select` 与 Python `cnodes/select.py` 的结果逐项一致。
//!
//! `expected.json` 由 Python 参考实现现场生成（见仓库说明 / 生成脚本），
//! fixture 覆盖多地区、UDP 与同服务器底座、历史链路节点、旧底座、
//! 超阈值节点以及 `_https_ok=false` 的干扰项。

use std::collections::HashSet;
use std::path::PathBuf;

use cnodes_core::config;
use cnodes_core::select::{compose_pc, pick_phone, summarize_regions};
use cnodes_core::types::{Config, Node};
use cnodes_core::util::{endpoint_key, load_yaml};
use serde_json::{json, Value};

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/select")
}

fn default_config() -> Config {
    Config {
        data: config::defaults(),
        source: None,
        root: PathBuf::from("."),
        settings: cnodes_core::schema::Settings::default(),
    }
}

fn load_verified() -> Vec<Node> {
    let text =
        std::fs::read_to_string(fixture_dir().join("verified.json")).expect("读取 verified.json");
    let items: Vec<Value> = serde_json::from_str(&text).expect("解析 verified.json");
    items
        .into_iter()
        .map(|item| item.as_object().expect("节点必须是 JSON 对象").clone())
        .collect()
}

fn load_sub() -> Value {
    load_yaml(&fixture_dir().join("subscription.yaml")).expect("读取 subscription.yaml")
}

fn load_expected() -> Value {
    let text =
        std::fs::read_to_string(fixture_dir().join("expected.json")).expect("读取 expected.json");
    serde_json::from_str(&text).expect("解析 expected.json")
}

fn as_strings(value: &Value, what: &str) -> Vec<String> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("{what} 必须是数组"))
        .iter()
        .map(|item| {
            item.as_str()
                .unwrap_or_else(|| panic!("{what} 必须全是字符串"))
                .to_string()
        })
        .collect()
}

#[test]
fn phone_matches_python_reference() {
    let cfg = default_config();
    let verified = load_verified();
    let expected = load_expected();
    let picks = pick_phone(&cfg, &verified);
    let want = expected["phone"].as_array().expect("expected.phone 数组");
    assert_eq!(picks.len(), want.len(), "手机节点数量");
    for (got, want) in picks.iter().zip(want) {
        assert_eq!(got.label, want["label"].as_str().unwrap(), "label");
        assert_eq!(got.cc, want["cc"].as_str().unwrap(), "cc");
        assert_eq!(
            got.node.get("type").and_then(Value::as_str),
            want["type"].as_str(),
            "type"
        );
        assert_eq!(
            got.node.get("server").and_then(Value::as_str),
            want["server"].as_str(),
            "server"
        );
        assert_eq!(
            got.node.get("port").and_then(Value::as_i64),
            want["port"].as_i64(),
            "port"
        );
    }
    let mut endpoints = HashSet::new();
    for pick in &picks {
        assert!(endpoints.insert(endpoint_key(&pick.node)), "端点重复");
    }
}

#[test]
fn compose_pc_matches_python_reference() {
    let cfg = default_config();
    let verified = load_verified();
    let sub = load_sub();
    let expected = load_expected();
    let (data, info) = compose_pc(&cfg, &verified, &sub).expect("compose_pc");
    let want_pc = &expected["pc"];

    // 整个订阅对象（proxies/groups/保留字段）与 Python 生成结果一致。
    assert_eq!(data, want_pc["data"], "订阅 dict 与 Python 不一致");

    // 节点名称序列严格相等（组装顺序 bases + existing_direct + new_direct + chained）。
    let names: Vec<String> = data["proxies"]
        .as_array()
        .expect("proxies 数组")
        .iter()
        .map(|proxy| proxy["name"].as_str().expect("节点 name").to_string())
        .collect();
    assert_eq!(names, as_strings(&want_pc["proxies"], "expected.proxies"));

    // 分组名称与每个分组的 proxies 顺序一致。
    let groups = data["proxy-groups"].as_array().expect("proxy-groups 数组");
    let want_groups = want_pc["groups"].as_array().expect("expected.groups 数组");
    assert_eq!(groups.len(), want_groups.len(), "分组数量");
    for (got, want) in groups.iter().zip(want_groups) {
        assert_eq!(got["name"], want["name"], "分组名称");
        assert_eq!(got["type"], want["type"], "分组类型");
        assert_eq!(
            as_strings(&got["proxies"], "分组 proxies"),
            as_strings(&want["proxies"], "expected 分组 proxies"),
            "分组 {} 的 proxies",
            want["name"]
        );
        for key in ["url", "interval", "tolerance"] {
            if let Some(value) = want.get(key) {
                assert_eq!(
                    got.get(key),
                    Some(value),
                    "分组 {} 的 {}",
                    want["name"],
                    key
                );
            }
        }
    }

    // PcInfo 关键字段。
    let want_info = &want_pc["info"];
    assert_eq!(
        info.surv,
        want_info["surv"].as_u64().unwrap() as usize,
        "surv"
    );
    assert_eq!(
        info.bases,
        as_strings(&want_info["bases"], "expected.bases")
    );
    assert_eq!(
        info.new_bases,
        as_strings(&want_info["new_bases"], "expected.new_bases")
    );
    assert_eq!(
        info.dropped,
        as_strings(&want_info["dropped"], "expected.dropped")
    );
    assert_eq!(
        info.new_direct,
        as_strings(&want_info["new_direct"], "expected.new_direct")
    );
    assert_eq!(
        info.total,
        want_info["total"].as_u64().unwrap() as usize,
        "total"
    );
    assert_eq!(info.total, names.len());
    let want_counts = want_info["counts"]
        .as_object()
        .expect("expected.counts 对象");
    assert_eq!(info.counts.len(), want_counts.len(), "counts 键数量");
    for (key, count) in &info.counts {
        assert_eq!(
            Some(&json!(count)),
            want_counts.get(key.as_str()),
            "counts[{key}]"
        );
    }
}

#[test]
fn summarize_matches_python_reference() {
    let verified = load_verified();
    let expected = load_expected();
    assert_eq!(
        summarize_regions(&verified),
        expected["summary"].as_str().unwrap()
    );
}

#[test]
fn empty_subscription_builds_fresh_pc() {
    let cfg = default_config();
    let verified = load_verified();
    let sub = json!({ "proxies": [] });
    let (data, info) = compose_pc(&cfg, &verified, &sub).expect("空订阅也应能重建");
    assert!(!info.bases.is_empty(), "应从 verified 补齐底座");
    assert!(!info.new_bases.is_empty());
    assert!(info.total > 0);
    assert_eq!(
        data["proxies"].as_array().expect("proxies").len(),
        info.total
    );
}

#[test]
fn chained_only_subscription_without_verified_errors() {
    let cfg = default_config();
    let sub = json!({
        "proxies": [{
            "name": "only-chain",
            "type": "vless",
            "server": "chain.example.com",
            "port": 443,
            "dialer-proxy": "🧱 链路底座"
        }]
    });
    let err = compose_pc(&cfg, &[], &sub).expect_err("没有可用节点时应报错");
    assert!(
        err.to_string().contains("没有可用节点"),
        "错误信息应提示没有可用节点：{err}"
    );
}
