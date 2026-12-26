//! `scan::build_candidates` 的纯逻辑测试：不触碰 TUN、不启动内核、不发起网络请求。
//!
//! tcp-cache 的私有 helper 在 `src/scan.rs` 的 `#[cfg(test)] mod tests` 中测试
//! （私有项对集成测试不可见），由 `cargo test --workspace` 一并执行。

use std::fs;
use std::path::Path;

use cnodes_core::scan::build_candidates;
use cnodes_core::types::{Config, Node, Run, ScanArgs};
use serde_json::{json, Value};
use tempfile::TempDir;

fn test_config(root: &Path, subscription: Option<&Path>) -> Config {
    let mut data = json!({ "clash": { "subscription": "" } });
    if let Some(path) = subscription {
        data["clash"]["subscription"] = Value::String(path.to_string_lossy().into_owned());
    }
    Config {
        data,
        source: None,
        root: root.to_path_buf(),
        settings: cnodes_core::schema::Settings::default(),
    }
}

fn new_run(root: &Path) -> Run {
    let path = root.join("20261209-1200");
    fs::create_dir_all(&path).expect("创建运行目录");
    Run { path }
}

fn write_json(path: &Path, value: Value) {
    fs::write(path, serde_json::to_string(&value).expect("序列化")).expect("写 JSON");
}

fn write_subscription(path: &Path, proxies: &[Value]) {
    write_json(path, json!({ "proxies": proxies }));
}

fn trojan(server: &str, port: i64) -> Value {
    json!({
        "name": format!("{server}:{port}"),
        "type": "trojan",
        "server": server,
        "port": port,
        "password": "secret",
        "network": "tcp",
    })
}

fn hysteria2(server: &str, port: i64) -> Value {
    json!({
        "name": format!("{server}:{port}"),
        "type": "hysteria2",
        "server": server,
        "port": port,
        "password": "secret",
    })
}

fn reality(server: &str, port: i64) -> Value {
    json!({
        "name": format!("{server}:{port}"),
        "type": "vless",
        "server": server,
        "port": port,
        "uuid": "11111111-2222-3333-4444-555555555555",
        "tls": true,
        "network": "tcp",
        "reality-opts": { "public-key": "pk", "short-id": "" },
    })
}

fn with_cc(mut node: Value, cc: &str) -> Value {
    node["_srv_cc"] = Value::String(cc.to_string());
    node
}

/// `(server, _why)` 序列，便于断言顺序与来源。
fn picks(nodes: &[Node]) -> Vec<(String, String)> {
    nodes
        .iter()
        .map(|node| {
            (
                node["server"].as_str().unwrap_or("").to_string(),
                node["_why"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn pair(server: &str, why: &str) -> (String, String) {
    (server.to_string(), why.to_string())
}

#[test]
fn new_then_udp_reality_then_subscription() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    let sub_path = dir.path().join("subscription.yaml");
    write_json(
        &run.file("pool.json"),
        json!([
            trojan("tcp.example.com", 443),
            hysteria2("udp.example.com", 8443),
            reality("reality.example.com", 2053),
        ]),
    );
    write_json(
        &run.file("new.json"),
        json!([trojan("new.example.com", 443)]),
    );
    write_subscription(
        &sub_path,
        &[
            trojan("sub.example.com", 443),
            trojan("NEW.example.com", 443), // 与 new 端点重复（大小写不敏感）
            hysteria2("udp.example.com", 8443), // 与池内 UDP 端点重复
        ],
    );

    let cfg = test_config(dir.path(), Some(&sub_path));
    let candidates = build_candidates(&cfg, &run, &ScanArgs::default()).expect("组装候选");

    assert_eq!(
        picks(&candidates),
        vec![
            pair("new.example.com", "new"),
            pair("udp.example.com", "udp"),
            pair("reality.example.com", "reality"),
            pair("sub.example.com", "sub"),
        ]
    );
}

#[test]
fn missing_new_falls_back_to_whole_pool() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    write_json(
        &run.file("pool.json"),
        json!([
            trojan("tcp.example.com", 443),
            hysteria2("udp.example.com", 8443)
        ]),
    );

    let cfg = test_config(dir.path(), None);
    let args = ScanArgs {
        no_sub: true,
        ..ScanArgs::default()
    };
    let candidates = build_candidates(&cfg, &run, &args).expect("组装候选");

    assert_eq!(
        picks(&candidates),
        vec![
            pair("tcp.example.com", "pool"),
            pair("udp.example.com", "pool"),
        ]
    );
}

#[test]
fn null_new_file_is_treated_as_missing() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    write_json(
        &run.file("pool.json"),
        json!([trojan("a.example.com", 443)]),
    );
    fs::write(run.file("new.json"), "null").expect("写 new.json");

    let cfg = test_config(dir.path(), None);
    let args = ScanArgs {
        no_sub: true,
        ..ScanArgs::default()
    };
    let candidates = build_candidates(&cfg, &run, &args).expect("组装候选");
    assert_eq!(picks(&candidates), vec![pair("a.example.com", "pool")]);
}

#[test]
fn empty_new_array_is_present_and_only_udp_reality_added() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    write_json(
        &run.file("pool.json"),
        json!([
            trojan("tcp.example.com", 443),
            hysteria2("udp.example.com", 8443),
            reality("reality.example.com", 2053),
        ]),
    );
    write_json(&run.file("new.json"), json!([]));

    let cfg = test_config(dir.path(), None);
    let args = ScanArgs {
        no_sub: true,
        ..ScanArgs::default()
    };
    let candidates = build_candidates(&cfg, &run, &args).expect("组装候选");
    assert_eq!(
        picks(&candidates),
        vec![
            pair("udp.example.com", "udp"),
            pair("reality.example.com", "reality"),
        ]
    );
}

#[test]
fn all_flag_adds_remaining_pool_nodes() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    write_json(
        &run.file("pool.json"),
        json!([
            trojan("tcp.example.com", 443),
            hysteria2("udp.example.com", 8443),
            reality("reality.example.com", 2053),
        ]),
    );
    write_json(
        &run.file("new.json"),
        json!([trojan("new.example.com", 443)]),
    );

    let cfg = test_config(dir.path(), None);
    let args = ScanArgs {
        all: true,
        no_sub: true,
        ..ScanArgs::default()
    };
    let candidates = build_candidates(&cfg, &run, &args).expect("组装候选");
    assert_eq!(
        picks(&candidates),
        vec![
            pair("new.example.com", "new"),
            pair("udp.example.com", "udp"),
            pair("reality.example.com", "reality"),
            pair("tcp.example.com", "pool"),
        ]
    );
}

#[test]
fn country_uses_pool_geo_then_subscription() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    let sub_path = dir.path().join("subscription.yaml");
    // pool.json 与 pool-geo.json 内容不同，确认优先读 pool-geo.json。
    write_json(
        &run.file("pool.json"),
        json!([trojan("plain.example.com", 443)]),
    );
    write_json(
        &run.file("pool-geo.json"),
        json!([
            with_cc(trojan("geo-hk-1.example.com", 443), "hk"),
            with_cc(trojan("geo-us.example.com", 443), "US"),
            with_cc(trojan("geo-hk-2.example.com", 8443), "HK"),
        ]),
    );
    write_json(
        &run.file("new.json"),
        json!([with_cc(trojan("new-hk.example.com", 443), "HK")]),
    );
    write_subscription(
        &sub_path,
        &[
            with_cc(trojan("sub-hk.example.com", 443), "hk"),
            with_cc(trojan("sub-us.example.com", 443), "US"),
        ],
    );

    let cfg = test_config(dir.path(), Some(&sub_path));
    let args = ScanArgs {
        country: Some("hk".to_string()), // 小写输入，比较时应转大写
        all: true,                       // country 分支中 --all 不生效
        ..ScanArgs::default()
    };
    let candidates = build_candidates(&cfg, &run, &args).expect("组装候选");
    assert_eq!(
        picks(&candidates),
        vec![
            pair("geo-hk-1.example.com", "geo"),
            pair("geo-hk-2.example.com", "geo"),
            pair("sub-hk.example.com", "sub"),
        ]
    );
}

#[test]
fn country_without_matches_is_error() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    write_json(
        &run.file("pool-geo.json"),
        json!([with_cc(trojan("geo-us.example.com", 443), "US")]),
    );

    let cfg = test_config(dir.path(), None);
    let args = ScanArgs {
        country: Some("HK".to_string()),
        no_sub: true,
        ..ScanArgs::default()
    };
    let err = build_candidates(&cfg, &run, &args).expect_err("没有匹配节点应报错");
    let message = err.to_string();
    assert!(message.contains("_srv_cc=HK"), "错误信息：{message}");
    assert!(
        message.contains("cnodes.cmd geo --country HK"),
        "错误信息：{message}"
    );
}

#[test]
fn country_does_not_use_new_or_pool_udp_flags() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    write_json(
        &run.file("pool-geo.json"),
        json!([
            with_cc(hysteria2("udp-hk.example.com", 443), "HK"),
            with_cc(reality("reality-hk.example.com", 2053), "HK"),
        ]),
    );

    let cfg = test_config(dir.path(), None);
    let args = ScanArgs {
        country: Some("HK".to_string()),
        no_sub: true,
        ..ScanArgs::default()
    };
    let candidates = build_candidates(&cfg, &run, &args).expect("组装候选");
    assert_eq!(
        picks(&candidates),
        vec![
            pair("udp-hk.example.com", "geo"),
            pair("reality-hk.example.com", "geo"),
        ]
    );
}

#[test]
fn no_sub_skips_subscription_even_if_path_is_missing() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    write_json(
        &run.file("pool.json"),
        json!([trojan("a.example.com", 443)]),
    );

    let missing = dir.path().join("does-not-exist.yaml");
    let cfg = test_config(dir.path(), Some(&missing));
    let skip = ScanArgs {
        no_sub: true,
        ..ScanArgs::default()
    };
    let candidates = build_candidates(&cfg, &run, &skip).expect("--no-sub 不应读取订阅");
    assert_eq!(picks(&candidates), vec![pair("a.example.com", "pool")]);

    let use_sub = ScanArgs::default();
    assert!(
        build_candidates(&cfg, &run, &use_sub).is_err(),
        "未跳过订阅时缺文件应报错"
    );
}

#[test]
fn dedup_normalizes_endpoints_but_keeps_different_protocols() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    write_json(
        &run.file("pool.json"),
        json!([hysteria2("Dup.Example.com", 443)]),
    );
    write_json(
        &run.file("new.json"),
        json!([
            trojan("Dup.Example.com", 443),
            json!({ // 端口是字符串，仍与 443 视为同一端点
                "name": "dup.example.com:443",
                "type": "trojan",
                "server": "dup.example.com",
                "port": "443",
                "password": "secret",
            }),
            trojan("dup.example.com", 8443),
        ]),
    );

    let cfg = test_config(dir.path(), None);
    let args = ScanArgs {
        no_sub: true,
        ..ScanArgs::default()
    };
    let candidates = build_candidates(&cfg, &run, &args).expect("组装候选");
    assert_eq!(
        picks(&candidates),
        vec![
            pair("Dup.Example.com", "new"),
            pair("dup.example.com", "new"),
            pair("Dup.Example.com", "udp"),
        ]
    );
    let ports: Vec<i64> = candidates
        .iter()
        .map(|node| node["port"].as_i64().unwrap_or(-1))
        .collect();
    assert_eq!(ports, vec![443, 8443, 443]);
}

#[test]
fn limit_truncates_after_all_sources_are_merged() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    write_json(
        &run.file("new.json"),
        json!([
            trojan("a.example.com", 443),
            trojan("b.example.com", 443),
            trojan("c.example.com", 443),
            trojan("d.example.com", 443),
            trojan("e.example.com", 443),
        ]),
    );

    let cfg = test_config(dir.path(), None);
    let limited = build_candidates(
        &cfg,
        &run,
        &ScanArgs {
            no_sub: true,
            limit: 3,
            ..ScanArgs::default()
        },
    )
    .expect("组装候选");
    assert_eq!(
        picks(&limited),
        vec![
            pair("a.example.com", "new"),
            pair("b.example.com", "new"),
            pair("c.example.com", "new"),
        ]
    );

    let unlimited = build_candidates(
        &cfg,
        &run,
        &ScanArgs {
            no_sub: true,
            ..ScanArgs::default()
        },
    )
    .expect("组装候选");
    assert_eq!(unlimited.len(), 5);
}

#[test]
fn existing_why_is_overwritten_by_source_tag() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    let mut node = trojan("stale.example.com", 443);
    node["_why"] = Value::String("stale".to_string());
    write_json(&run.file("new.json"), json!([node]));

    let cfg = test_config(dir.path(), None);
    let args = ScanArgs {
        no_sub: true,
        ..ScanArgs::default()
    };
    let candidates = build_candidates(&cfg, &run, &args).expect("组装候选");
    assert_eq!(picks(&candidates), vec![pair("stale.example.com", "new")]);
}

#[test]
fn non_object_pool_entries_are_skipped() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    write_json(
        &run.file("pool.json"),
        json!([null, "not-a-node", 42, trojan("ok.example.com", 443)]),
    );

    let cfg = test_config(dir.path(), None);
    let args = ScanArgs {
        no_sub: true,
        ..ScanArgs::default()
    };
    let candidates = build_candidates(&cfg, &run, &args).expect("组装候选");
    assert_eq!(picks(&candidates), vec![pair("ok.example.com", "pool")]);
}

#[test]
fn non_array_subscription_proxies_are_ignored() {
    let dir = TempDir::new().expect("临时目录");
    let run = new_run(dir.path());
    let sub_path = dir.path().join("subscription.yaml");
    write_json(&run.file("new.json"), json!([]));
    write_json(&sub_path, json!({ "proxies": "not-an-array" }));

    let cfg = test_config(dir.path(), Some(&sub_path));
    let candidates = build_candidates(&cfg, &run, &ScanArgs::default()).expect("组装候选");
    assert!(candidates.is_empty());
}
