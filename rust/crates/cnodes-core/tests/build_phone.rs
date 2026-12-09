//! `build-phone` 与 Python `cnodes/build_phone.py` 的对等测试。
//!
//! 硬性验收：6 条 URI 与 Python 生成的 `expected.json` 逐字节一致；
//! 二维码 PNG 可被 `image` 解码。完整 `build` 流程依赖 `select::pick_phone`
//!（由 F4 集成），这里只验证不依赖选点的错误路径。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use cnodes_core::build_phone::{
    build, hy2_uri, lan_ip, q, qr_png, ss_uri, sub_url, trojan_uri, vless_uri, vmess_uri,
};
use cnodes_core::config;
use cnodes_core::types::{BuildPhoneArgs, Config, Node, Run};
use serde_json::Value;

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/build-phone")
        .join(name)
}

fn expected_json() -> Value {
    let text = std::fs::read_to_string(fixture_path("expected.json")).expect("读取 expected.json");
    serde_json::from_str(&text).expect("解析 expected.json")
}

fn fixture_nodes() -> Vec<Node> {
    let text = std::fs::read_to_string(fixture_path("verified.json")).expect("读取 verified.json");
    let value: Value = serde_json::from_str(&text).expect("解析 verified.json");
    value
        .as_array()
        .expect("verified.json 应为数组")
        .iter()
        .map(|item| item.as_object().expect("节点应为对象").clone())
        .collect()
}

fn nodes_by_test_id() -> HashMap<String, Node> {
    let mut nodes = HashMap::new();
    for node in fixture_nodes() {
        let id = node
            .get("_test_id")
            .and_then(Value::as_str)
            .expect("fixture 节点缺少 _test_id")
            .to_string();
        nodes.insert(id, node);
    }
    nodes
}

fn uri_for(node: &Node, kind: &str, label: &str) -> String {
    match kind {
        "vless" => vless_uri(node, label),
        "vmess" => vmess_uri(node, label),
        "trojan" => trojan_uri(node, label),
        "ss" => ss_uri(node, label),
        "hysteria2" => hy2_uri(node, label),
        other => panic!("未知协议类型：{other}"),
    }
}

#[test]
fn uris_match_python_byte_for_byte() {
    let nodes = nodes_by_test_id();
    let expected = expected_json();
    let items = expected["items"].as_array().expect("items 应为数组");
    assert_eq!(items.len(), 6, "fixture 应选出 6 条节点");

    let mut kinds = BTreeSet::new();
    for item in items {
        let id = item["id"].as_str().expect("item.id");
        let kind = item["type"].as_str().expect("item.type");
        let label = item["label"].as_str().expect("item.label");
        let want = item["uri"].as_str().expect("item.uri");
        let node = nodes
            .get(id)
            .unwrap_or_else(|| panic!("fixture 缺少节点 {id}"));
        kinds.insert(kind);

        let got = uri_for(node, kind, label);
        assert_eq!(
            got.as_bytes(),
            want.as_bytes(),
            "URI 与 Python 不一致（{id}）：\n got={got}\nwant={want}"
        );
    }
    assert_eq!(kinds.len(), 5, "fixture 应覆盖全部 5 种协议");
}

#[test]
fn q_matches_python_quote() {
    let expected = expected_json();
    let cases = expected["q_cases"].as_array().expect("q_cases 应为数组");
    assert!(!cases.is_empty());
    for case in cases {
        let input = case["input"].as_str().expect("input");
        let want = case["quoted"].as_str().expect("quoted");
        assert_eq!(
            q(input),
            want,
            "q() 与 urllib.parse.quote 不一致：{input:?}"
        );
    }
}

#[test]
fn lan_ip_and_sub_url_match_python() {
    let expected = expected_json();
    let mut data = config::defaults();
    data["phone"]["host"] = Value::String("192.168.77.5".to_string());
    let cfg = Config {
        data,
        source: None,
        root: PathBuf::from("."),
    };
    assert_eq!(lan_ip(&cfg), "192.168.77.5");
    assert_eq!(
        sub_url(&cfg),
        expected["sub_url"].as_str().expect("sub_url")
    );
}

#[test]
fn lan_ip_auto_is_private_or_loopback() {
    let mut data = config::defaults();
    data["phone"]["host"] = Value::String("auto".to_string());
    let cfg = Config {
        data,
        source: None,
        root: PathBuf::from("."),
    };
    let ip = lan_ip(&cfg);
    assert!(
        ip.starts_with("192.168.")
            || ip.starts_with("10.")
            || ip.starts_with("172.")
            || ip == "127.0.0.1",
        "phone.host=auto 只应返回私有网段或 127.0.0.1，实际 {ip}"
    );
}

#[test]
fn generated_qr_pngs_decode() {
    let expected = expected_json();
    for item in expected["items"].as_array().expect("items 应为数组") {
        let uri = item["uri"].as_str().expect("item.uri");
        let bytes = qr_png(uri).expect("生成二维码 PNG");
        let image = image::load_from_memory(&bytes).expect("image 解码 PNG");
        assert!(image.width() > 0, "PNG 宽度应大于 0");
        assert!(image.height() > 0, "PNG 高度应大于 0");
        assert_eq!(image.width(), image.height(), "二维码应接近正方形");
        // scale=7、border=3：最小版本（21 模块）也有 (21+6)*7 = 189px。
        assert!(image.width() >= 189, "二维码尺寸异常：{}", image.width());
    }
}

#[test]
fn missing_verified_does_not_touch_output() {
    let run_dir = tempfile::tempdir().expect("临时目录");
    let out_dir = tempfile::tempdir().expect("临时目录");
    let cfg = Config {
        data: config::defaults(),
        source: None,
        root: PathBuf::from("."),
    };
    let run = Run {
        path: run_dir.path().to_path_buf(),
    };
    let args = BuildPhoneArgs {
        run: None,
        out: Some(out_dir.path().to_string_lossy().to_string()),
    };
    let err = build(&cfg, &run, &args).expect_err("缺少 verified.json 应报错");
    assert!(err.to_string().contains("verified.json"));
    assert_eq!(
        std::fs::read_dir(out_dir.path())
            .expect("读取输出目录")
            .count(),
        0,
        "报错时不应写入旧产物目录"
    );
}
