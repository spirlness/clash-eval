//! `parsing` / `sanitize` 的对照测试。
//!
//! 协议用例与 `rust/fixtures/parsing/*.expected.json` 由 Python `cnodes.parsing`
//! 现场生成；这里同时覆盖 IRI 细节、`is_valid` 向量、目录解析与节点清洗规则。

use std::collections::BTreeSet;
use std::path::PathBuf;

use base64::Engine as _;
use cnodes_core::parsing::{
    b64decode_any, is_valid, merge_unique, parse_dir, parse_file, parse_text, parse_uri,
};
use cnodes_core::sanitize::clean_node;
use cnodes_core::types::Node;
use serde_json::{json, Value};

/// 把 `serde_json::json!` 的对象转成节点类型。
fn node(value: Value) -> Node {
    value.as_object().expect("测试节点必须是对象").clone()
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/parsing")
}

// ---------------------------------------------------------------------------
// fixture 对照：Rust 解析结果必须与 Python 生成的 expected.json 语义相等
// ---------------------------------------------------------------------------

#[test]
fn fixtures_match_python_expected() {
    let dir = fixture_dir();
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .expect("fixtures/parsing 存在")
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(|entry| entry.file_name());

    let mut checked = 0;
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".expected.json") || name == "README.md" {
            continue;
        }
        let expected_path = dir.join(format!("{name}.expected.json"));
        if !expected_path.exists() {
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).expect("fixture 是 UTF-8");
        let actual = serde_json::to_value(parse_text(&text, "src:fixture")).unwrap();
        let expected: Value =
            serde_json::from_str(&std::fs::read_to_string(&expected_path).unwrap()).unwrap();
        assert_eq!(actual, expected, "fixture {name} 与 Python 输出不一致");
        checked += 1;
    }
    assert_eq!(checked, 8, "应覆盖 8 个解析 fixture");
}

// ---------------------------------------------------------------------------
// URI 解析
// ---------------------------------------------------------------------------

const VMESS_WS: &str = "vmess://eyJ2IjoiMiIsInBzIjoidm1lc3Mtd3MiLCJhZGQiOiJ2bS1pbi5leGFtcGxlLmNvbSIsInBvcnQiOiI4NDQzIiwiaWQiOiIxMTExMTExMS0xMTExLTQxMTEtODExMS0xMTExMTExMTExMTEiLCJhaWQiOiIwIiwic2N5IjoiYXV0byIsIm5ldCI6IndzIiwidHlwZSI6Im5vbmUiLCJob3N0IjoiY2RuLmV4YW1wbGUuY29tIiwicGF0aCI6Ii93cz9lZD0yMDQ4IiwidGxzIjoidGxzIiwic25pIjoic25pLmV4YW1wbGUuY29tIiwiZnAiOiJjaHJvbWUifQ==";
const VMESS_MINIMAL: &str = "vmess://eyJhZGQiOiJ2bTMuZXhhbXBsZS5uZXQiLCJwb3J0IjoiNDQzIiwiaWQiOiIzMzMzMzMzMy0zMzMzLTQzMzMtODMzMy0zMzMzMzMzMzMzMzMifQ==";

#[test]
fn parse_vmess_variants() {
    let ws = parse_uri(VMESS_WS).expect("vmess ws 可解析");
    assert_eq!(
        Value::Object(ws),
        json!({
            "type": "vmess",
            "server": "vm-in.example.com",
            "port": 8443,
            "uuid": "11111111-1111-4111-8111-111111111111",
            "alterId": 0,
            "cipher": "auto",
            "name": "vmess-ws",
            "network": "ws",
            "tls": true,
            "servername": "sni.example.com",
            "client-fingerprint": "chrome",
            "ws-opts": {"path": "/ws?ed=2048", "headers": {"Host": "cdn.example.com"}}
        })
    );

    let minimal = parse_uri(VMESS_MINIMAL).expect("最简 vmess 可解析");
    assert_eq!(
        Value::Object(minimal),
        json!({
            "type": "vmess",
            "server": "vm3.example.net",
            "port": 443,
            "uuid": "33333333-3333-4333-8333-333333333333",
            "alterId": 0,
            "cipher": "auto",
            "name": "",
            "network": "tcp"
        })
    );
}

#[test]
fn parse_vless_reality_and_transports() {
    let reality = parse_uri(
        "vless://44444444-4444-4444-8444-444444444444@vl.example.com:443?security=reality&sni=sni.example.com&fp=chrome&pbk=abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG&sid=ab12&flow=xtls-rprx-vision&type=tcp#Reality%20Node%2B1",
    )
    .unwrap();
    assert_eq!(
        Value::Object(reality),
        json!({
            "type": "vless",
            "server": "vl.example.com",
            "port": 443,
            "uuid": "44444444-4444-4444-8444-444444444444",
            "name": "Reality Node+1",
            "network": "tcp",
            "tls": true,
            "servername": "sni.example.com",
            "client-fingerprint": "chrome",
            "flow": "xtls-rprx-vision",
            "reality-opts": {"public-key": "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG", "short-id": "ab12"}
        })
    );

    let ws = parse_uri(
        "vless://55555555-5555-4555-8555-555555555555@vl-ws.example.com:8443?type=ws&security=tls&path=%2Fpath%3Fed%3D2048&host=ws.example.com&sni=ws.example.com&allowInsecure=1#VLESS+Plus%20Name",
    )
    .unwrap();
    assert_eq!(ws["name"], json!("VLESS+Plus Name"));
    assert_eq!(ws["network"], json!("ws"));
    assert_eq!(ws["skip-cert-verify"], json!(true));
    assert_eq!(
        ws["ws-opts"],
        json!({"path": "/path?ed=2048", "headers": {"Host": "ws.example.com"}})
    );

    let grpc = parse_uri(
        "vless://66666666-6666-4666-8666-666666666666@[2001:db8::5]:443?type=grpc&security=tls&serviceName=svc&insecure=true#grpc",
    )
    .unwrap();
    assert_eq!(grpc["server"], json!("2001:db8::5"));
    assert_eq!(grpc["grpc-opts"], json!({"grpc-service-name": "svc"}));
    assert_eq!(grpc["skip-cert-verify"], json!(true));
}

#[test]
fn parse_trojan_ss_hy2_tuic() {
    let trojan = parse_uri(
        "trojan://p%40ss%3Aword@tr.example.com:443?sni=tr.example.com&type=ws&path=%2Ftr&host=tr.example.com&allowInsecure=true#Trojan%20WS",
    )
    .unwrap();
    assert_eq!(trojan["password"], json!("p@ss:word"));
    assert_eq!(trojan["name"], json!("Trojan WS"));
    assert_eq!(trojan["skip-cert-verify"], json!(true));

    let ss = parse_uri("ss://YWVzLTI1Ni1nY206cGFzc3dvcmQ=@ss.example.com:8388#SS%20Node").unwrap();
    assert_eq!(
        Value::Object(ss),
        json!({
            "type": "ss",
            "server": "ss.example.com",
            "port": 8388,
            "cipher": "aes-256-gcm",
            "password": "password",
            "name": "SS Node",
            "udp": true
        })
    );

    let legacy = parse_uri(
        "ss://Y2hhY2hhMjAtaWV0Zi1wb2x5MTMwNTpwQHNzQHNzMi5leGFtcGxlLmNvbTo4NDQz#Legacy%20SS",
    )
    .unwrap();
    assert_eq!(legacy["server"], json!("ss2.example.com"));
    assert_eq!(legacy["password"], json!("p@ss"));

    let hy2 =
        parse_uri("hy2://pw2@hy2.example.com?insecure=true&allowInsecure=true#hy2-default-port")
            .unwrap();
    assert_eq!(hy2["type"], json!("hysteria2"));
    assert_eq!(hy2["port"], json!(443));
    assert_eq!(hy2["skip-cert-verify"], json!(true));

    let tuic =
        parse_uri("tuic://user%3Awith%3Acolon@tu2.example.com:8443?alpn=h2&insecure=true#TUIC+Two")
            .unwrap();
    assert_eq!(tuic["uuid"], json!("user"));
    assert_eq!(tuic["password"], json!("with:colon"));
    assert_eq!(tuic["alpn"], json!(["h2"]));
    assert_eq!(tuic["name"], json!("TUIC+Two"));
}

#[test]
fn urlsplit_and_query_edge_cases() {
    // scheme 大小写不敏感，hostname 小写，fragment 里的 `+` 不转空格。
    let node = parse_uri("VLESS://A@B.EXAMPLE.COM:443?security=tls#f%20g+h").unwrap();
    assert_eq!(node["server"], json!("b.example.com"));
    assert_eq!(node["uuid"], json!("A"));
    assert_eq!(node["name"], json!("f g+h"));

    // username 允许包含 @（按最后一个 @ 切分）。
    let trojan = parse_uri("trojan://user@@host.example.com:1#x").unwrap();
    assert_eq!(trojan["password"], json!("user@"));

    // query：`+` 当空格，重复键后值覆盖，空值丢弃。
    let node =
        parse_uri("vless://u@h.example.com:443?security=&type=ws&sni=a+b&security=tls&type=ws#x")
            .unwrap();
    assert_eq!(node["tls"], json!(true));
    assert_eq!(node["servername"], json!("a b"));

    // 尾部空白被 parser 的 strip 去掉；行首空白会破坏 scheme 识别（与 Python 一致）。
    let node = parse_uri("trojan://p@h.example.com:443#x  ").unwrap();
    assert_eq!(node["server"], json!("h.example.com"));
    assert!(parse_uri("  trojan://p@h.example.com:443#x").is_none());

    // 未加方括号的 IPv6 按 Python 语义无法得到 hostname，整体解析失败。
    assert!(parse_uri("vless://u@::1:443?security=tls").is_none());
    assert!(parse_uri("vless://u@[not-ip]:443?security=tls").is_none());
    assert!(parse_uri("vless://u@h.example.com:notaport?security=tls").is_none());
    assert!(parse_uri("vless://u@h.example.com").is_none());
    assert!(parse_uri("http://h.example.com:443").is_none());
    assert!(parse_uri("vmess://不是base64").is_none());
    // 方括号出现在 userinfo 时，Python 仍会把 hostname 当作被括起来的地址校验。
    assert!(parse_uri("vless://a[b]@h.example.com:443?security=tls").is_none());
    assert!(parse_uri("vless://a[b]@[::1]:443?security=tls").is_some());
}

#[test]
fn base64_decoder_is_lenient() {
    assert_eq!(b64decode_any("aGVs bG8").unwrap(), b"hello");
    assert_eq!(b64decode_any("aGVsbG8=").unwrap(), b"hello");
    assert_eq!(b64decode_any("aGVsbG8===").unwrap(), b"hello");
    assert_eq!(b64decode_any("aGVs!!!bG8").unwrap(), b"hello");
    assert_eq!(b64decode_any("ab=cd").unwrap(), b"i\xb7\x1d");
    // 完整填充后停止解码，忽略后续数据（与 binascii 非 strict 模式一致）。
    assert_eq!(b64decode_any("aGVsbG8=extra").unwrap(), b"hello");
    assert_eq!(b64decode_any("YQ==YQ==").unwrap(), b"a");
    // 数据字符数模 4 余 1 报错。
    assert!(b64decode_any("a").is_err());
    assert!(b64decode_any("abc$").is_err());
}

// ---------------------------------------------------------------------------
// is_valid：Python 3.13 ipaddress 向量 + 协议规则
// ---------------------------------------------------------------------------

fn trojan_at(server: &str) -> Node {
    node(json!({"type": "trojan", "server": server, "port": 443, "password": "x"}))
}

#[test]
fn is_valid_ip_global_vectors() {
    let vectors = [
        ("8.8.8.8", true),
        ("10.0.0.1", false),
        ("127.0.0.1", false),
        ("100.64.0.1", false),
        ("192.0.2.1", false),
        ("198.51.100.1", false),
        ("203.0.113.1", false),
        ("169.254.1.1", false),
        ("224.0.0.1", true),
        ("240.0.0.1", false),
        ("::1", false),
        ("fe80::1", false),
        ("2001:db8::1", false),
        ("2606:4700::1", true),
        ("192.0.0.1", false),
        ("192.0.0.9", true),
        ("192.0.0.10", true),
        ("0.0.0.0", false),
        ("255.255.255.255", false),
        ("198.18.0.1", false),
        ("64:ff9b::1", true),
        ("2001::1", false),
        ("2002::1", false),
        ("ff02::1", true),
        ("::ffff:8.8.8.8", true),
        ("1.1.1.1", true),
        ("172.16.0.1", false),
        ("192.168.1.1", false),
    ];
    for (host, expected) in vectors {
        assert_eq!(is_valid(&trojan_at(host), false), expected, "host {host}");
    }
}

#[test]
fn is_valid_domain_and_protocol_rules() {
    for (host, expected) in [
        ("example.com", true),
        ("sub-domain.example.co", true),
        ("a..com", true),
        ("example", false),
        ("example.c", false),
        ("example.123", false),
        ("exa mple.com", false),
        (".com", false),
        ("", false),
    ] {
        assert_eq!(is_valid(&trojan_at(host), false), expected, "host {host}");
    }

    let good = json!({"type": "trojan", "server": "1.1.1.1", "port": "443", "password": "x"});
    assert!(is_valid(&node(good.clone()), false));
    for port in [json!(" 443 "), json!("1_000"), json!(443.9)] {
        let candidate =
            json!({"type": "trojan", "server": "1.1.1.1", "port": port, "password": "x"});
        assert!(is_valid(&node(candidate), false), "port {port}");
    }
    for port in [json!("443.0"), json!("1e3"), json!("0x1bc")] {
        let candidate =
            json!({"type": "trojan", "server": "1.1.1.1", "port": port, "password": "x"});
        assert!(!is_valid(&node(candidate), false), "port {port}");
    }
    let port_zero = json!({"type": "trojan", "server": "1.1.1.1", "port": 0, "password": "x"});
    assert!(!is_valid(&node(port_zero), false));
    let port_big = json!({"type": "trojan", "server": "1.1.1.1", "port": 65536, "password": "x"});
    assert!(!is_valid(&node(port_big), false));
    let bad_type = json!({"type": "http", "server": "1.1.1.1", "port": 443});
    assert!(!is_valid(&node(bad_type), false));
    let bad_network = json!({"type": "trojan", "server": "1.1.1.1", "port": 443, "password": "x", "network": "quic"});
    assert!(!is_valid(&node(bad_network), false));

    // skip-cert-verify：true / "true"（忽略大小写） / 1 视为不安全；allow_insecure 放行。
    for value in [
        json!(true),
        json!("true"),
        json!("True"),
        json!("TRUE"),
        json!(1),
    ] {
        let candidate = json!({
            "type": "trojan", "server": "1.1.1.1", "port": 443, "password": "x",
            "skip-cert-verify": value
        });
        assert!(!is_valid(&node(candidate.clone()), false));
        assert!(is_valid(&node(candidate), true));
    }
    for value in [json!(false), json!("false"), json!("yes")] {
        let candidate = json!({
            "type": "trojan", "server": "1.1.1.1", "port": 443, "password": "x",
            "skip-cert-verify": value
        });
        assert!(is_valid(&node(candidate), false));
    }

    let ss = json!({"type": "ss", "server": "1.1.1.1", "port": 443, "cipher": "aes-256-gcm", "password": "p"});
    assert!(is_valid(&node(ss.clone()), false));
    let mut bad_cipher = ss;
    bad_cipher["cipher"] = json!("rc4-md5");
    assert!(!is_valid(&node(bad_cipher), false));

    let vless = json!({"type": "vless", "server": "1.1.1.1", "port": 443, "uuid": "u"});
    assert!(!is_valid(&node(vless.clone()), false));
    let mut with_tls = vless.clone();
    with_tls["tls"] = json!(true);
    assert!(is_valid(&node(with_tls), false));
    let mut with_reality = vless;
    with_reality["reality-opts"] = json!({"public-key": "x"});
    assert!(is_valid(&node(with_reality), false));

    let hy2 = json!({"type": "hysteria2", "server": "1.1.1.1", "port": 443, "password": "p", "obfs": "salamander"});
    assert!(!is_valid(&node(hy2.clone()), false));
    let mut with_obfs_pass = hy2;
    with_obfs_pass["obfs-password"] = json!("x");
    assert!(is_valid(&node(with_obfs_pass), false));
}

// ---------------------------------------------------------------------------
// parse_text / parse_file / parse_dir / merge_unique
// ---------------------------------------------------------------------------

#[test]
fn parse_text_yaml_branch() {
    let text = "proxies:\n  - name: a\n    type: trojan\n    server: h.example.com\n    port: 443\n    password: p\n  - not-a-mapping\n";
    let nodes = parse_text(text, "src:test");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["name"], json!("a"));
    assert_eq!(nodes[0]["_src"], json!("src:test"));

    // 顶层是 mapping 但 proxies 不是数组：Python 返回空列表，不回退到 URI 解析。
    assert!(parse_text("proxies:\n  a: 1\n", "src:test").is_empty());
    // 文件太短直接返回空。
    assert!(parse_text("proxies:", "src:test").is_empty());

    // 同一 mapping 内重复键：Python 后者覆盖前者。
    let duplicate = "proxies:\n  - name: dup\n    type: trojan\n    server: h.example.com\n    port: 443\n    password: p\n    password: q\n";
    let nodes = parse_text(duplicate, "src:test");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["password"], json!("q"));

    // 开头 BOM 后直接写 proxies 也能识别。
    let with_bom = "\u{feff}proxies:\n  - {name: b, type: trojan, server: h.example.com, port: 443, password: p}\n";
    assert_eq!(parse_text(with_bom, "src:test").len(), 1);
}

#[test]
fn parse_text_falls_back_when_yaml_is_broken() {
    let text = "proxies:\n\t- bad yaml indent\nvless://44444444-4444-4444-8444-444444444444@h.example.com:443?security=tls#x\n";
    let nodes = parse_text(text, "src:fallback");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["type"], json!("vless"));
    assert_eq!(nodes[0]["_src"], json!("src:fallback"));
}

#[test]
fn parse_text_base64_and_plain_lists() {
    let raw = "trojan://pass@a.example.com:443#a\nhysteria2://pw@b.example.com:8443?sni=b.example.com#b\n";
    let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
    let nodes = parse_text(&encoded, "src:encoded");
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["_src"], json!("src:encoded"));
    assert_eq!(nodes[1]["sni"], json!("b.example.com"));

    // 引号剥离先于 "- " 前缀处理：`- "..."` 的引号会留下，导致该行无法解析（与 Python 一致）。
    let plain = "'trojan://p1@c.example.com:443#c'\n- trojan://p2@d.example.com:443#d\nnot a uri\n";
    let nodes = parse_text(plain, "src:plain");
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["server"], json!("c.example.com"));
    assert_eq!(nodes[1]["server"], json!("d.example.com"));
    let quoted_dash = parse_text("- \"trojan://p@e.example.com:443#e\"\n", "src:quoted");
    assert!(quoted_dash.is_empty());

    assert!(parse_text("!!!!!!!!!a", "src:bad").is_empty());
}

#[test]
fn parse_file_and_directory_stats() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("a.txt"),
        "trojan://p1@a.example.com:443#a\ntrojan://p2@a2.example.com:443#a2\n",
    )
    .unwrap();
    std::fs::write(root.join("b.txt"), "trojan://p3@b.example.com:443#b\n").unwrap();
    std::fs::write(root.join("tiny.txt"), "tiny\n").unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(
        root.join("sub/c.yaml"),
        "proxies:\n  - name: c\n    type: trojan\n    server: c.example.com\n    port: 443\n    password: p\n",
    )
    .unwrap();
    std::fs::write(
        root.join("bin.dat"),
        b"trojan://p4@d.example.com:443#d\xff\n",
    )
    .unwrap();

    let (nodes, stats) = parse_dir(root, true);
    assert_eq!(stats.files, 5);
    assert_eq!(stats.empty, 1);
    assert_eq!(stats.nodes, 5);
    assert_eq!(nodes.len(), 5);
    let sources: BTreeSet<String> = nodes
        .iter()
        .map(|node| node["_src"].as_str().unwrap().to_string())
        .collect();
    assert!(sources.contains("src:sub/c.yaml"));
    assert!(sources.contains("src:bin.dat"));

    let (nodes, stats) = parse_dir(root, false);
    assert_eq!(stats.files, 4);
    assert_eq!(stats.nodes, 4);
    assert!(nodes
        .iter()
        .all(|node| !node["_src"].as_str().unwrap().contains("sub/")));

    assert!(parse_file(&root.join("missing.txt"), None).is_empty());
}

#[test]
fn merge_unique_keeps_first_and_counts_duplicates() {
    let make = |server: &str, uuid: &str| {
        node(json!({"type": "vmess", "server": server, "port": 443, "uuid": uuid, "password": "p"}))
    };
    let nodes = vec![
        make("A.example.com", "u1"),
        make("a.example.com", "u1"), // 同 type/server(小写)/port/凭据
        make("a.example.com", "u2"),
        make("a.example.com", "u1"), // 再次重复
    ];
    let (merged, duplicates) = merge_unique(nodes);
    assert_eq!(merged.len(), 2);
    assert_eq!(duplicates, 2);
    assert_eq!(merged[0]["uuid"], json!("u1"));
    assert_eq!(merged[1]["uuid"], json!("u2"));
}

#[test]
fn tuic_identity_includes_password_as_well_as_uuid() {
    let old = node(json!({
        "type": "tuic", "server": "example.com", "port": 443,
        "uuid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", "password": "old"
    }));
    let mut rotated = old.clone();
    rotated.insert("password".into(), json!("rotated"));
    let (_, duplicates) = merge_unique(vec![old, rotated]);
    assert_eq!(duplicates, 0);
}

// ---------------------------------------------------------------------------
// sanitize.clean_node
// ---------------------------------------------------------------------------

const VALID_UUID: &str = "AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA";
const VALID_PUBKEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

#[test]
fn clean_node_strips_metadata_and_dialer_proxy() {
    let cleaned = clean_node(&node(json!({
        "type": "trojan", "server": "h.example.com", "port": 443, "password": "p",
        "_src": "x", "_why": "y", "dialer-proxy": "direct"
    })))
    .unwrap();
    assert!(cleaned.get("_src").is_none());
    assert!(cleaned.get("_why").is_none());
    assert!(cleaned.get("dialer-proxy").is_none());
    assert_eq!(cleaned["password"], json!("p"));
}

#[test]
fn clean_node_vless_rules() {
    let base = json!({
        "type": "vless", "server": "h.example.com", "port": 443, "uuid": VALID_UUID,
        "flow": "bogus", "network": "tcp"
    });
    let cleaned = clean_node(&node(base.clone())).unwrap();
    assert!(cleaned.get("flow").is_none());

    let mut vision = base.clone();
    vision["flow"] = json!("xtls-rprx-vision");
    assert_eq!(
        clean_node(&node(vision)).unwrap()["flow"],
        json!("xtls-rprx-vision")
    );

    let mut bad_uuid = base.clone();
    bad_uuid["uuid"] = json!("not-a-uuid");
    assert!(clean_node(&node(bad_uuid)).is_none());

    let mut bad_network = base.clone();
    bad_network["network"] = json!("quic");
    assert!(clean_node(&node(bad_network)).is_none());

    let mut reality = base;
    reality["reality-opts"] =
        json!({"public-key": format!("  {VALID_PUBKEY}  "), "short-id": " AB12 "});
    let cleaned = clean_node(&node(reality)).unwrap();
    let opts = cleaned["reality-opts"].as_object().unwrap();
    assert_eq!(opts["public-key"], json!(VALID_PUBKEY));
    assert_eq!(opts["short-id"], json!("ab12"));

    let bad_len = json!({
        "type": "vless", "server": "h.example.com", "port": 443, "uuid": VALID_UUID,
        "network": "tcp", "reality-opts": {"public-key": "abc", "short-id": ""}
    });
    assert!(clean_node(&node(bad_len)).is_none());

    let mut bad_sid = json!({
        "type": "vless", "server": "h.example.com", "port": 443, "uuid": VALID_UUID,
        "network": "tcp", "reality-opts": {"public-key": VALID_PUBKEY, "short-id": "xyz"}
    });
    assert_eq!(
        clean_node(&node(bad_sid.clone())).unwrap()["reality-opts"]["short-id"],
        json!("")
    );
    bad_sid["reality-opts"]["short-id"] = json!("ABC");
    assert_eq!(
        clean_node(&node(bad_sid)).unwrap()["reality-opts"]["short-id"],
        json!("")
    );
}

#[test]
fn clean_node_vmess_trojan_ss_hy2_tuic_rules() {
    let vmess = json!({
        "type": "vmess", "server": "h.example.com", "port": 443, "uuid": VALID_UUID,
        "alterId": "oops", "network": "tcp", "password": "p"
    });
    let cleaned = clean_node(&node(vmess)).unwrap();
    assert_eq!(cleaned["alterId"], json!(0));
    assert_eq!(cleaned["cipher"], json!("auto"));

    let vmess = json!({
        "type": "vmess", "server": "h.example.com", "port": 443, "uuid": VALID_UUID,
        "alterId": "64", "cipher": "aes-128-gcm", "network": "ws"
    });
    let cleaned = clean_node(&node(vmess)).unwrap();
    assert_eq!(cleaned["alterId"], json!(64));
    assert_eq!(cleaned["cipher"], json!("aes-128-gcm"));

    assert!(clean_node(&node(json!({
        "type": "trojan", "server": "h.example.com", "port": 443, "network": "tcp"
    })))
    .is_none());
    assert!(clean_node(&node(json!({
        "type": "trojan", "server": "h.example.com", "port": 443, "password": "p", "network": "quic"
    })))
    .is_none());

    assert!(clean_node(&node(json!({
        "type": "ss", "server": "h.example.com", "port": 443, "password": "p"
    })))
    .is_none());
    assert!(clean_node(&node(json!({
        "type": "ss", "server": "h.example.com", "port": 443, "cipher": "aes-128-gcm"
    })))
    .is_none());

    let cleaned = clean_node(&node(json!({
        "type": "hysteria2", "server": "h.example.com", "port": 443, "password": "p",
        "obfs": "salamander"
    })))
    .unwrap();
    assert!(cleaned.get("obfs").is_none());
    assert!(cleaned.get("obfs-password").is_none());

    let cleaned = clean_node(&node(json!({
        "type": "hysteria2", "server": "h.example.com", "port": 443, "password": "p",
        "obfs": "salamander", "obfs-password": "secret"
    })))
    .unwrap();
    assert_eq!(cleaned["obfs-password"], json!("secret"));

    assert!(clean_node(&node(json!({
        "type": "tuic", "server": "h.example.com", "port": 443, "uuid": VALID_UUID
    })))
    .is_none());
    assert!(clean_node(&node(json!({
        "type": "tuic", "server": "h.example.com", "port": 443, "uuid": "x", "password": "p"
    })))
    .is_none());
    assert!(clean_node(&node(json!({
        "type": "unknown", "server": "h.example.com", "port": 443, "password": "p"
    })))
    .is_none());
}
