//! `pool::run` 的 fixture 对照测试：计数、类型分布与 new.json 端点集合。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cnodes_core::config;
use cnodes_core::pool;
use cnodes_core::types::{Config, PoolArgs, Run};
use serde_json::Value;

fn fixture_sources() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/pool/sources")
}

fn write_base(path: &Path) {
    std::fs::write(
        path,
        r#"[
 {"type": "vless", "server": "8.8.8.8", "port": 443, "uuid": "11111111-1111-4111-8111-111111111111"},
 {"type": "trojan", "server": "9.9.9.9", "port": 999, "password": "x"}
]"#,
    )
    .unwrap();
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn endpoints(nodes: &[Value]) -> BTreeSet<String> {
    nodes
        .iter()
        .map(|node| {
            format!(
                "{}:{}",
                node["server"].as_str().unwrap_or_default().to_lowercase(),
                node["port"].as_i64().unwrap_or_default()
            )
        })
        .collect()
}

#[test]
fn pool_run_matches_python_counts_and_new_endpoints() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        data: config::defaults(),
        source: None,
        root: dir.path().to_path_buf(),
    };
    let run = Run {
        path: dir.path().join("run"),
    };
    let base_path = dir.path().join("base.json");
    write_base(&base_path);
    let args = PoolArgs {
        run: None,
        dir: Some(fixture_sources().to_string_lossy().to_string()),
        base: Some(base_path.to_string_lossy().to_string()),
    };

    let info = pool::run(&cfg, &run, &args).unwrap();
    assert_eq!(info.files, 5);
    assert_eq!(info.raw, 14);
    assert_eq!(info.valid, 9);
    assert_eq!(info.unique, 8);
    assert_eq!(info.base, 2);
    assert_eq!(info.new, 7);
    assert_eq!(info.union, 9);
    let types: Vec<(String, usize)> = info.types.clone().into_iter().collect();
    assert_eq!(
        types,
        vec![
            ("hysteria2".to_string(), 1),
            ("ss".to_string(), 1),
            ("trojan".to_string(), 2),
            ("tuic".to_string(), 1),
            ("vless".to_string(), 1),
            ("vmess".to_string(), 2),
        ]
    );

    let pool_json = read_json(&run.file("pool.json"));
    let new_json = read_json(&run.file("new.json"));
    let stats_json = read_json(&run.file("pool-stats.json"));
    let pool_nodes = pool_json.as_array().unwrap();
    let new_nodes = new_json.as_array().unwrap();
    assert_eq!(pool_nodes.len(), 9);
    assert_eq!(new_nodes.len(), 7);
    // base 项原样保留在前。
    assert_eq!(pool_nodes[0]["server"], Value::from("8.8.8.8"));
    assert_eq!(pool_nodes[1]["server"], Value::from("9.9.9.9"));

    let expected_endpoints: BTreeSet<String> = [
        "vm.example.net:8443",
        "tr.example.org:443",
        "hy.example.org:8443",
        "tu.example.org:443",
        "ss.example.org:8388",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(endpoints(new_nodes), expected_endpoints);
    // base 中已有端点不再进入 new.json。
    assert!(new_nodes
        .iter()
        .all(|node| node["server"].as_str() != Some("8.8.8.8")));

    assert_eq!(
        stats_json,
        serde_json::json!({
            "files": 5,
            "raw": 14,
            "valid": 9,
            "unique": 8,
            "base": 2,
            "new": 7,
            "union": 9,
            "types": {
                "hysteria2": 1,
                "ss": 1,
                "trojan": 2,
                "tuic": 1,
                "vless": 1,
                "vmess": 2
            }
        })
    );
}

#[test]
fn pool_run_resolves_relative_paths_and_missing_base() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("sources")).unwrap();
    std::fs::write(
        root.join("sources/one.txt"),
        "trojan://p1@a.example.com:443#a\ntrojan://p2@b.example.com:443#b\n",
    )
    .unwrap();
    std::fs::write(root.join("sources/small.txt"), "tiny\n").unwrap();
    let cfg = Config {
        data: config::defaults(),
        source: None,
        root: root.to_path_buf(),
    };
    let run = Run {
        path: root.join("run"),
    };
    let args = PoolArgs {
        run: None,
        dir: Some("sources".to_string()),
        base: None,
    };

    let info = pool::run(&cfg, &run, &args).unwrap();
    assert_eq!(info.files, 2);
    assert_eq!(info.raw, 2);
    assert_eq!(info.valid, 2);
    assert_eq!(info.unique, 2);
    assert_eq!(info.base, 0);
    assert_eq!(info.new, 2);
    assert_eq!(info.union, 2);
    assert_eq!(info.types.get("trojan"), Some(&2));

    let new_json = read_json(&run.file("new.json"));
    assert_eq!(new_json.as_array().unwrap().len(), 2);
    let stats_json = read_json(&run.file("pool-stats.json"));
    assert_eq!(stats_json["base"], Value::from(0));
    assert_eq!(stats_json["new"], Value::from(2));
}
