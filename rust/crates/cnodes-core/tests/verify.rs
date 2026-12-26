//! `verify` 模块纯逻辑 E2E：抽样顺序/去重/截断与 `_https_ok` 判定。
//!
//! 不调用 `verify::run`：不碰 TUN、不启动临时内核、不发真实请求。
//! 配置直接由内置默认值深合并构造，不读取 `config/settings.yaml`。

use std::path::PathBuf;

use cnodes_core::config;
use cnodes_core::types::{Config, Node};
use cnodes_core::verify::{https_ok, select};
use serde_json::{json, Map, Value};

/// 用内置默认值 + 覆盖项构造配置，不读任何文件。
fn test_config(over: Value) -> Config {
    Config {
        data: config::deep_merge(&config::defaults(), &over),
        source: None,
        root: PathBuf::from("."),
        settings: cnodes_core::schema::Settings::default(),
    }
}

fn node(
    name: &str,
    kind: &str,
    server: &str,
    port: i64,
    best: Option<i64>,
    exit: Option<&str>,
) -> Node {
    let mut item = Map::new();
    item.insert("name".to_string(), json!(name));
    item.insert("type".to_string(), json!(kind));
    item.insert("server".to_string(), json!(server));
    item.insert("port".to_string(), json!(port));
    if let Some(best) = best {
        item.insert("_best".to_string(), json!(best));
    }
    if let Some(exit) = exit {
        item.insert("_exit".to_string(), json!(exit));
    }
    item
}

fn names(sel: &[Node]) -> Vec<String> {
    sel.iter()
        .map(|item| {
            item.get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// select：地区分支
// ---------------------------------------------------------------------------

#[test]
fn select_wanted_regions_in_scan_order() {
    let cfg = test_config(json!({ "verify": { "top_extra": 0 } }));
    let scan = vec![
        node("us-1", "vless", "a.example", 443, Some(800), Some("US")),
        node("ru", "vless", "c.example", 443, Some(100), Some("RU")),
        node("hk", "vless", "b.example", 443, Some(3000), Some("HK")),
        node("jp", "vless", "d.example", 443, Some(200), Some("JP")),
        node("sg", "vless", "e.example", 443, Some(400), Some("SG")),
    ];
    let sel = select(&cfg, &scan, 0);
    // pc.regions 含 US；phone.regions 含 HK/JP；phone.extra_regions 含 SG。
    assert_eq!(names(&sel), ["us-1", "hk", "jp", "sg"]);
}

#[test]
fn select_region_branch_filters_by_best_and_max_ms() {
    let cfg = test_config(json!({ "verify": { "top_extra": 0, "max_ms": 1000 } }));
    let scan = vec![
        node(
            "at-limit",
            "vless",
            "a.example",
            443,
            Some(1000),
            Some("US"),
        ),
        node("over", "vless", "b.example", 443, Some(1001), Some("US")),
        node("unmeasured", "vless", "c.example", 443, None, Some("US")),
    ];
    let sel = select(&cfg, &scan, 0);
    // 缺 `_best` 按 99999 处理，超出 max_ms 被排除。
    assert_eq!(names(&sel), ["at-limit"]);
}

// ---------------------------------------------------------------------------
// select：UDP 分支
// ---------------------------------------------------------------------------

#[test]
fn select_udp_types_ignore_exit_and_max_ms() {
    let cfg = test_config(json!({ "verify": { "top_extra": 0, "max_ms": 1000 } }));
    let scan = vec![
        node(
            "hy2",
            "hysteria2",
            "udp1.example",
            443,
            Some(9000),
            Some("RU"),
        ),
        node("plain", "vless", "plain.example", 443, Some(10), Some("RU")),
        node("tuic", "tuic", "udp2.example", 443, Some(5000), None),
    ];
    let sel = select(&cfg, &scan, 0);
    assert_eq!(names(&sel), ["hy2", "tuic"]);
}

// ---------------------------------------------------------------------------
// select：top_extra 分支
// ---------------------------------------------------------------------------

#[test]
fn select_top_extra_takes_fastest_stably() {
    let cfg = test_config(json!({ "verify": { "top_extra": 3, "max_ms": 0 } }));
    let scan = vec![
        node("a", "vless", "a.example", 443, Some(400), Some("RU")),
        node("b", "vless", "b.example", 443, Some(100), Some("RU")),
        node("c", "vless", "c.example", 443, Some(300), Some("RU")),
        node("d", "vless", "d.example", 443, Some(100), Some("RU")),
        node("e", "vless", "e.example", 443, Some(50), Some("RU")),
    ];
    let sel = select(&cfg, &scan, 0);
    // 100ms 并列时保持扫描顺序（稳定排序）。
    assert_eq!(names(&sel), ["e", "b", "d"]);
}

#[test]
fn select_top_extra_excludes_unmeasured_beyond_slots() {
    let cfg = test_config(json!({ "verify": { "top_extra": 2 } }));
    let scan = vec![
        node("slow", "vless", "a.example", 443, Some(5000), Some("RU")),
        node("unmeasured", "vless", "b.example", 443, None, Some("RU")),
        node("fast", "vless", "c.example", 443, Some(700), Some("RU")),
    ];
    let sel = select(&cfg, &scan, 0);
    assert_eq!(names(&sel), ["fast", "slow"]);
}

#[test]
fn select_top_extra_zero_disables_branch() {
    let cfg = test_config(json!({ "verify": { "top_extra": 0 } }));
    let scan = vec![node("ru", "vless", "a.example", 443, Some(10), Some("RU"))];
    assert!(select(&cfg, &scan, 0).is_empty());
}

#[test]
fn select_negative_top_extra_matches_python_slice() {
    let cfg = test_config(json!({ "verify": { "top_extra": -1, "max_ms": 0 } }));
    let scan = vec![
        node("a", "vless", "a.example", 443, Some(400), Some("RU")),
        node("b", "vless", "b.example", 443, Some(100), Some("RU")),
        node("c", "vless", "c.example", 443, Some(300), Some("RU")),
    ];
    let sel = select(&cfg, &scan, 0);
    // Python `sorted(...)[:-1]`：除最慢的 1 条外全部，按最快排序。
    assert_eq!(names(&sel), ["b", "c"]);
}

// ---------------------------------------------------------------------------
// select：去重与截断
// ---------------------------------------------------------------------------

#[test]
fn select_dedupes_equivalent_profiles_case_insensitively() {
    let cfg = test_config(json!({ "verify": { "top_extra": 0 } }));
    let scan = vec![
        node("first", "vless", "Example.COM", 443, Some(100), Some("US")),
        node("dup", "vless", "example.com", 443, Some(200), Some("US")),
        node(
            "other-port",
            "vless",
            "example.com",
            8443,
            Some(300),
            Some("US"),
        ),
    ];
    let sel = select(&cfg, &scan, 0);
    assert_eq!(names(&sel), ["first", "other-port"]);
}

#[test]
fn select_region_and_top_extra_share_dedupe() {
    let cfg = test_config(json!({ "verify": { "top_extra": 5 } }));
    let scan = vec![
        node("us", "vless", "a.example", 443, Some(100), Some("US")),
        node("ru", "vless", "b.example", 443, Some(50), Some("RU")),
    ];
    let sel = select(&cfg, &scan, 0);
    // `us` 先由地区分支收录，top_extra 再遇到时按端点跳过。
    assert_eq!(names(&sel), ["us", "ru"]);
}

#[test]
fn select_limit_truncates_after_ordering() {
    let cfg = test_config(json!({ "verify": { "top_extra": 0 } }));
    let scan = vec![
        node("us-1", "vless", "a.example", 443, Some(100), Some("US")),
        node("us-2", "vless", "b.example", 443, Some(200), Some("US")),
        node("us-3", "vless", "c.example", 443, Some(300), Some("US")),
    ];
    let sel = select(&cfg, &scan, 2);
    assert_eq!(names(&sel), ["us-1", "us-2"]);
}

// ---------------------------------------------------------------------------
// _https_ok 判定
// ---------------------------------------------------------------------------

fn results(entries: &[(&str, Value)]) -> Map<String, Value> {
    let mut res = Map::new();
    for (key, value) in entries {
        res.insert((*key).to_string(), value.clone());
    }
    res
}

#[test]
fn https_ok_all_required_pass() {
    let require = json!({ "gstatic": 204, "google": 204, "cf": 200 });
    let res = results(&[
        ("gstatic", json!([204, 120])),
        ("google", json!([204, 300])),
        ("cf", json!([200, 90])),
        // github 只记录，不参与判定。
        ("github", json!([0, "URLError"])),
    ]);
    assert!(https_ok(&res, &require));
}

#[test]
fn https_ok_rejects_partial_failure() {
    let require = json!({ "gstatic": 204, "google": 204, "cf": 200 });
    let res = results(&[
        ("gstatic", json!([204, 120])),
        ("google", json!([0, "TimeoutError"])),
        ("cf", json!([200, 90])),
        ("github", json!([200, 55])),
    ]);
    assert!(!https_ok(&res, &require));
}

#[test]
fn https_ok_rejects_missing_required_status() {
    let require = json!({ "gstatic": 204, "google": 204, "cf": 200 });
    let res = results(&[
        ("gstatic", json!([204, 120])),
        ("cf", json!([200, 90])),
        // 缺失的 google 按状态 0 处理，与 Python `res.get(k, [0])[0]` 对齐。
    ]);
    assert!(!https_ok(&res, &require));
}

#[test]
fn https_ok_follows_require_keys_not_hardcoded_checks() {
    let require = json!({ "cf": 200, "github": 200 });
    let res = results(&[
        ("gstatic", json!([0, "URLError"])),
        ("cf", json!([200, 10])),
        ("github", json!([200, 20])),
    ]);
    assert!(https_ok(&res, &require));

    let stricter = json!({ "cf": 200, "github": 204 });
    assert!(!https_ok(&res, &stricter));
}

#[test]
fn https_ok_empty_require_object_is_vacuously_true() {
    let empty = Map::new();
    assert!(https_ok(&empty, &json!({})));
    // 非对象（如 null）fail-closed：配置错误不能当成全部通过。
    assert!(!https_ok(&empty, &Value::Null));
}

#[test]
fn https_ok_compares_statuses_numerically() {
    // Python `204 == 204.0` 为真：YAML 写成浮点也应通过。
    let res = results(&[("cf", json!([200, 10]))]);
    assert!(https_ok(&res, &json!({ "cf": 200.0 })));
    assert!(!https_ok(&res, &json!({ "cf": 201 })));
}
