//! `build-phone` 与 Python `cnodes/build_phone.py` 的对等测试。
//!
//! 硬性验收：6 条 URI 与 Python 生成的 `expected.json` 逐字节一致；完整 `build`
//! 流程落盘的 `shadowrocket-nodes.txt` / `shadowrocket-sub.txt` 与 Python 的文件
//! 字节一致（Windows 上 Python `write_text` 会把换行翻译成 CRLF）；二维码 PNG
//! 可被 `image` 解码。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use cnodes_core::build_phone::{
    build, clash_sub_url_with_token, hy2_uri, lan_ip, q, qr_png, ss_uri, sub_url, trojan_uri,
    vless_uri, vmess_uri,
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

    let mut tokenized = cfg.clone();
    tokenized.data["phone"]["token"] = serde_json::json!("my-secret-token");
    assert_eq!(
        sub_url(&tokenized),
        "http://192.168.77.5:59192/my-secret-token/shadowrocket-sub.txt"
    );

    let run_dir = tempfile::tempdir().expect("临时运行目录");
    let out_dir = tempfile::tempdir().expect("临时输出目录");
    std::fs::copy(
        fixture_path("verified.json"),
        run_dir.path().join("verified.json"),
    )
    .expect("复制 verified.json");
    let mut auto_data = config::defaults();
    auto_data["phone"]["host"] = Value::String("192.168.77.5".to_string());
    auto_data["phone"]["token"] = serde_json::json!("auto");
    let auto_cfg = Config {
        data: auto_data,
        source: None,
        root: run_dir.path().to_path_buf(),
    };
    let run = Run {
        path: run_dir.path().to_path_buf(),
    };
    let args = BuildPhoneArgs {
        run: None,
        out: Some(out_dir.path().to_string_lossy().to_string()),
    };
    build(&auto_cfg, &run, &args).expect("auto token 下 build-phone 应成功");
    let persisted = std::fs::read_to_string(out_dir.path().join(".cnodes-token"))
        .expect("应写入 .cnodes-token");
    assert_eq!(persisted.trim().len(), 32);
    let active = cnodes_core::phone_output::active_dir(out_dir.path()).unwrap();
    let html = std::fs::read_to_string(active.join("index.html")).unwrap();
    assert!(html.contains(&format!("/{}/shadowrocket-sub.txt", persisted.trim())));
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

/// 完整 `build` 流程的落盘 parity：URI 顺序、节点/订阅文件的换行字节（Windows
/// 上 Python 写 CRLF）、二维码可解码、`index.html` 引用订阅地址。
#[test]
fn build_writes_python_compatible_artifacts() {
    let run_dir = tempfile::tempdir().expect("临时目录");
    let out_dir = tempfile::tempdir().expect("临时目录");
    std::fs::copy(
        fixture_path("verified.json"),
        run_dir.path().join("verified.json"),
    )
    .expect("复制 verified.json");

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
    let items = build(&cfg, &run, &args).expect("构建手机产物");
    let active = cnodes_core::phone_output::active_dir(out_dir.path()).expect("读取已发布目录");
    assert_eq!(items.len(), 6, "fixture 应选出 6 条节点");
    for item in &items {
        let path = item.png.as_deref().unwrap();
        assert!(path.is_file());
        assert_eq!(path.parent(), Some(active.as_path()));
    }

    let expected = expected_json();
    let wants: Vec<&str> = expected["items"]
        .as_array()
        .expect("items 应为数组")
        .iter()
        .map(|item| item["uri"].as_str().expect("item.uri"))
        .collect();
    let got: Vec<&str> = items.iter().map(|item| item.uri.as_str()).collect();
    assert_eq!(got, wants, "选点顺序与 URI 必须与 Python 一致");

    // Python `write_text` 在 Windows 上把 `\n` 翻译成 CRLF；订阅 base64 编码的是
    // 未翻译的 LF 字符串，只有文件末尾的换行随平台翻译。
    let nl = if cfg!(windows) { "\r\n" } else { "\n" };
    let nodes =
        std::fs::read_to_string(active.join("shadowrocket-nodes.txt")).expect("读取 nodes.txt");
    assert_eq!(nodes, format!("{}{nl}", wants.join(nl)));
    let sub = std::fs::read_to_string(active.join("shadowrocket-sub.txt")).expect("读取 sub.txt");
    assert_eq!(
        sub,
        format!("{}{nl}", STANDARD.encode(wants.join("\n"))),
        "订阅文件必须与 Python 字节一致"
    );

    assert!(
        active.join("00-subscription.png").exists(),
        "应生成订阅二维码"
    );
    let mut png_count = 0;
    for entry in std::fs::read_dir(&active).expect("读取输出目录").flatten() {
        if entry.file_name().to_string_lossy().ends_with(".png") {
            let bytes = std::fs::read(entry.path()).expect("读取 PNG");
            image::load_from_memory(&bytes).expect("PNG 必须可解码");
            png_count += 1;
        }
    }
    assert_eq!(png_count, 7, "1 张订阅码 + 6 张节点码");

    let html = std::fs::read_to_string(active.join("index.html")).expect("读取 index.html");
    assert!(html.contains("shadowrocket-sub.txt"));
    assert!(html.contains("clash.yaml"));
    assert!(html.contains("6 条直连节点"));
    assert!(active.join("shadowrocket-qr.zip").exists());

    let clash_path = active.join("clash.yaml");
    assert!(clash_path.is_file(), "应同步发布 clash.yaml 通用订阅");
    let clash_yaml = std::fs::read_to_string(&clash_path).expect("读取 clash.yaml");
    let clash_doc: Value = serde_yaml_ng::from_str(&clash_yaml).expect("clash.yaml 应为合法 YAML");
    let proxies = clash_doc["proxies"].as_array().expect("proxies 应为数组");
    assert!(!proxies.is_empty(), "clash.yaml proxies 不能为空");
    for proxy in proxies {
        let obj = proxy.as_object().expect("proxy 项应为对象");
        assert!(
            obj.keys().all(|k| !k.starts_with('_')),
            "clash.yaml 节点不得包含内部元数据键：{obj:?}"
        );
    }
    let groups = clash_doc["proxy-groups"]
        .as_array()
        .expect("proxy-groups 应为数组");
    assert!(!groups.is_empty(), "proxy-groups 不能为空");
    assert!(
        clash_doc["rules"].as_array().is_some_and(|r| !r.is_empty()),
        "rules 不能为空"
    );
    assert!(clash_doc["dns"].is_object(), "dns 配置块应存在");
}

#[test]
fn clash_sub_url_respects_token_and_explicit_host() {
    let mut cfg = Config {
        data: config::defaults(),
        source: None,
        root: PathBuf::from("."),
    };
    cfg.data["phone"]["host"] = serde_json::json!("10.0.0.8");
    cfg.data["phone"]["port"] = serde_json::json!(60001);
    assert_eq!(
        clash_sub_url_with_token(&cfg, None),
        "http://10.0.0.8:60001/clash.yaml"
    );
    assert_eq!(
        clash_sub_url_with_token(&cfg, Some("tok_abc")),
        "http://10.0.0.8:60001/tok_abc/clash.yaml"
    );
}
