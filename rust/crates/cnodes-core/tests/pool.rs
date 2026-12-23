//! `pool::run` 的 fixture 对照测试：计数、类型分布及连接身份保留。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cnodes_core::config;
use cnodes_core::pool;
use cnodes_core::types::{Config, PoolArgs, Run, ScanArgs};
use serde_json::{json, Value};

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
fn pool_keeps_distinct_transport_variants_at_known_endpoints() {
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
    assert_eq!(info.unique, 9);
    assert_eq!(info.base, 2);
    assert_eq!(info.new, 9);
    assert_eq!(info.union, 11);
    let types: Vec<(String, usize)> = info.types.clone().into_iter().collect();
    assert_eq!(
        types,
        vec![
            ("hysteria2".to_string(), 1),
            ("ss".to_string(), 1),
            ("trojan".to_string(), 2),
            ("tuic".to_string(), 1),
            ("vless".to_string(), 1),
            ("vmess".to_string(), 3),
        ]
    );

    let pool_json = read_json(&run.file("pool.json"));
    let new_json = read_json(&run.file("new.json"));
    let stats_json = read_json(&run.file("pool-stats.json"));
    let pool_nodes = pool_json.as_array().unwrap();
    let new_nodes = new_json.as_array().unwrap();
    assert_eq!(pool_nodes.len(), 11);
    assert_eq!(new_nodes.len(), 9);
    // base 项原样保留在前。
    assert_eq!(pool_nodes[0]["server"], Value::from("8.8.8.8"));
    assert_eq!(pool_nodes[1]["server"], Value::from("9.9.9.9"));

    let expected_endpoints: BTreeSet<String> = [
        "8.8.8.8:443",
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
    // 相同 VLESS 地址及 UUID，但 TLS 和 servername 与历史池不同。
    assert!(new_nodes
        .iter()
        .any(|node| node["server"] == "8.8.8.8" && node["tls"] == true));

    assert_eq!(
        stats_json,
        serde_json::json!({
            "files": 5,
            "raw": 14,
            "valid": 9,
            "unique": 9,
            "base": 2,
            "new": 9,
            "union": 11,
            "types": {
                "hysteria2": 1,
                "ss": 1,
                "trojan": 2,
                "tuic": 1,
                "vless": 1,
                "vmess": 3
            }
        })
    );
}

#[test]
fn rotated_credentials_reach_verification_and_do_not_retain_the_old_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        data: config::defaults(),
        source: None,
        root: dir.path().to_path_buf(),
    };
    let run = Run {
        path: dir.path().join("run"),
    };
    let old = json!({
        "name": "BASE0-trojan", "type": "trojan", "server": "rotated.example.com",
        "port": 443, "password": "old-test-password"
    });
    let mut fresh = old.clone();
    fresh["password"] = "new-test-password".into();
    let base = dir.path().join("base.json");
    std::fs::write(&base, json!([old]).to_string()).unwrap();
    let sources = run.file("sources");
    std::fs::create_dir_all(&sources).unwrap();
    std::fs::write(
        sources.join("rotated.yaml"),
        format!("proxies:\n  - {fresh}\n"),
    )
    .unwrap();

    let info = pool::run(
        &cfg,
        &run,
        &PoolArgs {
            base: Some(base.to_string_lossy().into_owned()),
            ..PoolArgs::default()
        },
    )
    .unwrap();
    assert_eq!((info.new, info.union), (1, 2));
    assert_eq!(
        read_json(&run.file("new.json"))[0]["password"],
        fresh["password"]
    );

    let mut candidates = cnodes_core::scan::build_candidates(
        &cfg,
        &run,
        &ScanArgs {
            all: true,
            no_sub: true,
            ..ScanArgs::default()
        },
    )
    .unwrap();
    assert_eq!(candidates.len(), 2);
    for candidate in &mut candidates {
        candidate.insert("_exit".into(), "HK".into());
        candidate.insert("_best".into(), 100.into());
    }
    let mut verified = cnodes_core::verify::select(&cfg, &candidates, 0);
    assert_eq!(verified.len(), 2);
    for candidate in &mut verified {
        let passed = if candidate["password"] == fresh["password"] {
            json!(true)
        } else {
            candidate.insert("_best".into(), 50.into());
            json!("false") // Malformed status must never allow the old credential through.
        };
        candidate.insert("_https_ok".into(), passed);
    }
    let mut chained = old.clone();
    chained["name"] = "old-base-dependent".into();
    chained["dialer-proxy"] = "BASE0-trojan".into();
    chained["server"] = "downstream.example.com".into();
    let (online, _) = cnodes_core::select::compose_pc(
        &cfg,
        &verified,
        &json!({"proxies": [old, chained], "rules": ["MATCH,DIRECT"]}),
    )
    .unwrap();
    let proxies = online["proxies"].as_array().unwrap();
    assert!(proxies
        .iter()
        .any(|node| node["password"] == fresh["password"]));
    assert!(!proxies.iter().any(|node| node["name"] == "BASE0-trojan"));
    assert!(!proxies
        .iter()
        .any(|node| node["server"] == old["server"] && node["password"] == old["password"]));
    let phone = cnodes_core::select::pick_phone(&cfg, &verified);
    assert_eq!(phone.len(), 1);
    assert_eq!(phone[0].node["password"], fresh["password"]);
}

#[test]
fn pool_counts_known_profiles_and_keeps_first_source_across_files() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = Config {
        data: config::defaults(),
        source: None,
        root: tmp.path().into(),
    };
    let run = Run {
        path: tmp.path().join("run"),
    };
    let sources = run.file("sources");
    std::fs::create_dir_all(sources.join("nested")).unwrap();
    let base = tmp.path().join("base.json");
    let existing = json!({
        "name": "original", "server": "known.example", "type": "trojan",
        "port": 443, "password": "old"
    });
    std::fs::write(&base, json!([existing]).to_string()).unwrap();
    // 写入顺序与排序相反。已知连接仍计入本次唯一数，更新密码产生新连接。
    std::fs::write(
        sources.join("Z.txt"),
        "trojan://fresh@known.example:443#later\n",
    )
    .unwrap();
    // 同一连接还跨越多个解析批次，后来的来源不能替换第一条。
    for i in 0..4 {
        std::fs::write(
            sources.join(format!("dup-{i}.txt")),
            "trojan://fresh@known.example:443#duplicate\n",
        )
        .unwrap();
    }
    std::fs::write(
        sources.join("nested/b.txt"),
        "trojan://old@known.example:443#again\ntrojan://other@second.example:443#second\n",
    )
    .unwrap();
    std::fs::write(
        sources.join("a.txt"),
        "trojan://old@KNOWN.example:443#seen\n\
         trojan://fresh@known.example:443#first\n\
         trojan://bad@127.0.0.1:443#invalid\n",
    )
    .unwrap();
    let args = PoolArgs {
        base: Some("base.json".into()),
        ..Default::default()
    };
    let info = pool::run(&cfg, &run, &args).unwrap();
    assert_eq!(
        (info.files, info.raw, info.valid, info.unique),
        (7, 10, 9, 3)
    );
    assert_eq!((info.base, info.new, info.union), (1, 2, 3));
    assert_eq!(info.types["trojan"], 3);
    let added = read_json(&run.file("new.json"));
    assert_eq!(added[0]["name"], "first");
    assert_eq!(added[0]["_src"], "src:a.txt");
    assert_eq!(added[1]["_src"], "src:nested/b.txt");
    assert_eq!(
        read_json(&run.file("pool.json")),
        json!([existing, added[0], added[1]])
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
