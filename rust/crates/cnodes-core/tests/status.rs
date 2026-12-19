//! U9 集成测试：geo 全流程（缓存命中，不联网）与 status 的离线 helper。
//!
//! 运行：`cargo test --test status`。所有用例只写 `tempfile` 临时目录，
//! 不读写真实 `data/`、`output/`、`config/settings.yaml`。
//! ip-api 的真实联网用例标了 `#[ignore]`，默认不跑。

use std::net::TcpListener;
use std::path::Path;
use std::time::Duration;

use cnodes_core::config;
use cnodes_core::geo;
use cnodes_core::status;
use cnodes_core::types::{Config, GeoArgs, Node, Run};
use cnodes_core::util;
use serde_json::{json, Value};

fn test_config(root: &Path) -> Config {
    Config {
        data: config::defaults(),
        source: None,
        root: root.to_path_buf(),
    }
}

fn temp_run() -> (tempfile::TempDir, Run) {
    let dir = tempfile::tempdir().expect("创建临时运行目录");
    let run = Run {
        path: dir.path().to_path_buf(),
    };
    (dir, run)
}

#[test]
fn is_ip_matches_python_ipaddress() {
    for ok in [
        "1.2.3.4",
        "0.0.0.0",
        "255.255.255.255",
        "::1",
        "2001:db8::1",
    ] {
        assert!(geo::is_ip(ok), "{ok:?} 应识别为 IP");
    }
    for bad in [
        "",
        "example.com",
        "1.2.3",
        "999.1.1.1",
        "1.2.3.4:443",
        "01.2.3.4",
        "1.2.3.4 ",
    ] {
        assert!(!geo::is_ip(bad), "{bad:?} 不应识别为 IP");
    }
}

#[test]
fn country_distribution_counts_and_keeps_first_seen_order() {
    let raw = [
        json!({"_srv_cc": "HK"}),
        json!({"_srv_cc": "US"}),
        json!({"_srv_cc": null}),
        json!({"_srv_cc": "HK"}),
        json!({"_srv_cc": ""}),
        json!({}),
        json!({"_srv_cc": "DE"}),
        json!({"_srv_cc": "FR"}),
    ];
    let pool: Vec<Node> = raw
        .into_iter()
        .map(|value| value.as_object().expect("节点应为对象").clone())
        .collect();

    assert_eq!(
        geo::country_distribution(&pool),
        vec![
            ("?".to_string(), 3),
            ("HK".to_string(), 2),
            ("US".to_string(), 1),
            ("DE".to_string(), 1),
            ("FR".to_string(), 1),
        ]
    );
    assert!(geo::country_distribution(&[]).is_empty());
}

#[test]
fn dns_cache_reuses_success_and_retries_failed_localhost() {
    let dir = tempfile::tempdir().expect("创建临时目录");
    let cache_path = dir.path().join("dns-cache.json");
    util::write_json(
        &cache_path,
        &json!({"a.example": "1.2.3.4", "localhost": null}),
    )
    .expect("写 DNS 缓存");

    let domains = vec!["a.example".to_string(), "localhost".to_string()];
    let cache = geo::resolve_domains(&domains, &cache_path, 4).expect("读 DNS 缓存");
    assert_eq!(cache.get("a.example"), Some(&json!("1.2.3.4")));
    assert_eq!(cache.get("localhost"), Some(&json!("127.0.0.1")));

    let missing = dir.path().join("empty.json");
    let empty = geo::resolve_domains(&[], &missing, 4).expect("空域名列表");
    assert!(empty.is_empty());
    assert!(!missing.exists(), "无待解析域名时不应写缓存");
}

#[test]
fn falsy_cache_contents_are_treated_as_empty() {
    // Python 的 `read_json(path, {}) or {}` 会把空数组、0、""、false 都当成空缓存。
    let dir = tempfile::tempdir().expect("创建临时目录");
    for (name, contents) in [
        ("empty-array.json", json!([])),
        ("zero.json", json!(0)),
        ("empty-string.json", json!("")),
    ] {
        let cache_path = dir.path().join(name);
        util::write_json(&cache_path, &contents).expect("写缓存");
        let cache = geo::resolve_domains(&[], &cache_path, 4).expect("假值缓存应视为空");
        assert!(cache.is_empty(), "{name} 应被当作空缓存");
    }
}

#[test]
fn ip_geo_cache_hit_skips_network() {
    let dir = tempfile::tempdir().expect("创建临时目录");
    let cache_path = dir.path().join("ip-geo.json");
    util::write_json(&cache_path, &json!({"1.1.1.1": "AU"})).expect("写 IP 缓存");

    let cache = geo::batch_country(&["1.1.1.1".to_string()], &cache_path).expect("读 IP 缓存");
    assert_eq!(cache.get("1.1.1.1"), Some(&json!("AU")));
}

#[test]
fn geo_run_reports_missing_pool_like_python() {
    let (dir, run) = temp_run();
    let cfg = test_config(dir.path());
    let err = geo::run(&cfg, &run, &GeoArgs::default()).expect_err("缺少 pool.json 应报错");
    assert_eq!(
        err.to_string(),
        format!("{} 缺少 pool.json，请先运行 `cnodes.cmd pool`", run.name())
    );
}

#[test]
fn geo_run_annotates_servers_from_caches() {
    let (dir, run) = temp_run();
    let cfg = test_config(dir.path());
    let pool = json!([
        {"type": "ss", "server": "1.2.3.4", "port": 8388,
         "cipher": "aes-128-gcm", "password": "p"},
        {"type": "trojan", "server": "edge.example.com", "port": 443, "password": "p"},
        {"type": "ss", "port": 1}
    ]);
    util::write_json(&run.file("pool.json"), &pool).expect("写 pool.json");
    util::write_json(
        &run.file("dns-cache.json"),
        &json!({"edge.example.com": "5.6.7.8"}),
    )
    .expect("写 DNS 缓存");
    util::write_json(
        &run.file("ip-geo.json"),
        &json!({"1.2.3.4": "HK", "5.6.7.8": "US"}),
    )
    .expect("写 IP 缓存");

    let info = geo::run(
        &cfg,
        &run,
        &GeoArgs {
            run: None,
            country: Some("hk".to_string()),
        },
    )
    .expect("geo 运行");

    assert_eq!(info.country, "HK");
    assert_eq!(info.geo.get("HK"), Some(&1));
    assert_eq!(info.geo.get("US"), Some(&1));
    assert_eq!(info.geo.get("?"), Some(&1));

    let annotated = util::read_json(&run.file("pool-geo.json"), Value::Null).expect("读 pool-geo");
    let nodes = annotated.as_array().expect("pool-geo 应为数组");
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[0]["_srv_cc"], json!("HK"));
    assert_eq!(nodes[1]["_srv_cc"], json!("US"));
    assert_eq!(nodes[2]["_srv_cc"], Value::Null);

    let original = util::read_json(&run.file("pool.json"), Value::Null).expect("读回 pool");
    assert!(
        original[0].get("_srv_cc").is_none(),
        "pool.json 不应被原地修改"
    );
}

#[test]
fn port_open_detects_listening_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定临时端口");
    let port = listener.local_addr().expect("读本地地址").port();
    assert!(status::port_open(port), "监听中的端口应返回 true");

    drop(listener);
    let mut closed = false;
    for _ in 0..100 {
        if !status::port_open(port) {
            closed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(closed, "监听器关闭后端口 {port} 仍显示监听中");
}

#[test]
fn geo_run_queries_offline_mmdb_without_network() {
    fn encode_ctrl(type_num: usize, size: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let (base_type, ext) = if type_num <= 7 {
            (type_num as u8, None)
        } else {
            (0u8, Some((type_num - 7) as u8))
        };
        out.push((base_type << 5) | (size as u8));
        if let Some(e) = ext {
            out.push(e);
        }
        out
    }
    fn encode_str(s: &str) -> Vec<u8> {
        let mut out = encode_ctrl(2, s.len());
        out.extend_from_slice(s.as_bytes());
        out
    }
    fn encode_uint(type_num: usize, val: u64) -> Vec<u8> {
        let bytes = val.to_be_bytes();
        let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
        let payload = &bytes[first_nz..];
        let mut out = encode_ctrl(type_num, payload.len());
        out.extend_from_slice(payload);
        out
    }

    let (dir, run) = temp_run();
    let cfg = test_config(dir.path());
    std::fs::create_dir_all(dir.path().join("coretest")).unwrap();

    // 合成最小 IPv4 MMDB：仅 1.2.3.4 -> HK
    let bits = u32::from(std::net::Ipv4Addr::new(1, 2, 3, 4));
    let node_count = 32usize;
    let mut tree = Vec::with_capacity(node_count * 6);
    for depth in 0..32 {
        let bit = ((bits >> (31 - depth)) & 1) as usize;
        let next = if depth == 31 {
            node_count + 16
        } else {
            depth + 1
        };
        let left = if bit == 0 { next } else { node_count };
        let right = if bit == 1 { next } else { node_count };
        tree.extend_from_slice(&[
            ((left >> 16) & 0xff) as u8,
            ((left >> 8) & 0xff) as u8,
            (left & 0xff) as u8,
            ((right >> 16) & 0xff) as u8,
            ((right >> 8) & 0xff) as u8,
            (right & 0xff) as u8,
        ]);
    }
    let mut data = Vec::new();
    data.extend_from_slice(&encode_ctrl(7, 1));
    data.extend_from_slice(&encode_str("country"));
    data.extend_from_slice(&encode_ctrl(7, 1));
    data.extend_from_slice(&encode_str("iso_code"));
    data.extend_from_slice(&encode_str("HK"));
    let mut meta = Vec::new();
    // 元数据字段与数值类型必须齐全且精确（uint16 / uint32 / uint64），否则 maxminddb 判非法。
    meta.extend_from_slice(&encode_ctrl(7, 8));
    meta.extend_from_slice(&encode_str("binary_format_major_version"));
    meta.extend_from_slice(&encode_uint(5, 2));
    meta.extend_from_slice(&encode_str("binary_format_minor_version"));
    meta.extend_from_slice(&encode_uint(5, 0));
    meta.extend_from_slice(&encode_str("build_epoch"));
    meta.extend_from_slice(&encode_uint(9, 1));
    meta.extend_from_slice(&encode_str("database_type"));
    meta.extend_from_slice(&encode_str("GeoLite2-Country"));
    meta.extend_from_slice(&encode_str("description"));
    meta.extend_from_slice(&encode_ctrl(7, 1));
    meta.extend_from_slice(&encode_str("en"));
    meta.extend_from_slice(&encode_str("synthetic test database"));
    meta.extend_from_slice(&encode_str("node_count"));
    meta.extend_from_slice(&encode_uint(6, node_count as u64));
    meta.extend_from_slice(&encode_str("record_size"));
    meta.extend_from_slice(&encode_uint(5, 24));
    meta.extend_from_slice(&encode_str("ip_version"));
    meta.extend_from_slice(&encode_uint(5, 4));
    let mut mmdb = Vec::new();
    mmdb.extend_from_slice(&tree);
    mmdb.extend_from_slice(&[0u8; 16]);
    mmdb.extend_from_slice(&data);
    mmdb.extend_from_slice(b"\xab\xcd\xefMaxMind.com");
    mmdb.extend_from_slice(&meta);
    std::fs::write(dir.path().join("coretest/Country.mmdb"), mmdb).unwrap();

    let pool = json!([
        {"type": "ss", "server": "1.2.3.4", "port": 8388, "cipher": "aes-128-gcm", "password": "p"},
        {"type": "ss", "server": "1.2.3.5", "port": 8388, "cipher": "aes-128-gcm", "password": "p"}
    ]);
    util::write_json(&run.file("pool.json"), &pool).expect("写 pool.json");

    let info = geo::run(&cfg, &run, &GeoArgs::default()).expect("离线 geo 应成功");
    assert_eq!(info.geo.get("HK"), Some(&1));
    assert_eq!(info.geo.get("?"), Some(&1));
    let ip_cache = util::read_json(&run.file("ip-geo.json"), Value::Null).expect("读 ip-geo");
    assert_eq!(ip_cache["1.2.3.4"], json!("HK"));
    assert_eq!(ip_cache["1.2.3.5"], Value::Null);
}

#[test]
fn geo_run_refuses_cleartext_ip_api_when_mmdb_missing_by_default() {
    let (dir, run) = temp_run();
    let cfg = test_config(dir.path());
    let pool = json!([
        {"type": "ss", "server": "1.2.3.4", "port": 8388, "cipher": "aes-128-gcm", "password": "p"}
    ]);
    util::write_json(&run.file("pool.json"), &pool).expect("写 pool.json");

    let err = geo::run(&cfg, &run, &GeoArgs::default())
        .expect_err("缺少 Country.mmdb 且未开启 online_fallback 时应拒绝联网");
    assert!(err.to_string().contains("Country.mmdb"), "{err}");
    assert!(err.to_string().contains("cnodes init"), "{err}");
}

#[test]
#[ignore = "联网测试：请求 http://ip-api.com/batch"]
fn ip_api_live_lookup() {
    let dir = tempfile::tempdir().expect("创建临时目录");
    let cache_path = dir.path().join("ip-geo.json");
    let cache = geo::batch_country(&["1.1.1.1".to_string()], &cache_path).expect("ip-api 查询");
    match cache.get("1.1.1.1") {
        Some(Value::String(cc)) => assert!(!cc.is_empty(), "countryCode 不应为空"),
        other => panic!("ip-api 未返回 1.1.1.1 的 countryCode：{other:?}"),
    }
}
