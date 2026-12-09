//! `build_pc::build` 的黑盒测试。
//!
//! dry-run parity 依赖 `select::compose_pc` 与 `core::fix_subscription`；它们在本
//! worktree 里还是 stub（`unimplemented!()`），因此完整的 dry-run parity 留给 F4
//! 集成（`docs/RUST-REWRITE.md` 验收 5）。这里覆盖不依赖 stub 的失败路径，并保留
//! 一个 `#[ignore]` 的 dry-run 用例；F4 实现 `compose_pc`/`fix_subscription` 后去掉
//! ignore 即可启用。
//!
//! 测试只写临时目录；不读 `config/settings.yaml`，不碰 `data/`、`output/`，更不执行
//! `--apply`。

use std::fs;
use std::path::Path;

use cnodes_core::build_pc;
use cnodes_core::config;
use cnodes_core::types::{BuildPcArgs, Config, Run};
use serde_json::{json, Value};
use tempfile::TempDir;

fn test_config(root: &Path) -> Config {
    Config {
        data: config::defaults(),
        source: None,
        root: root.to_path_buf(),
    }
}

fn temp_run(tmp: &TempDir) -> Run {
    let run = Run {
        path: tmp.path().join("run"),
    };
    fs::create_dir_all(&run.path).expect("创建临时运行目录");
    run
}

fn set_subscription(cfg: &mut Config, path: &Path) {
    let clash = cfg
        .data
        .get_mut("clash")
        .and_then(Value::as_object_mut)
        .expect("默认配置必须含 clash");
    clash.insert("subscription".into(), json!(path.to_string_lossy()));
}

#[test]
fn build_rejects_missing_verified_file() {
    let tmp = TempDir::new().unwrap();
    let run = temp_run(&tmp);
    let cfg = test_config(tmp.path());

    let err = build_pc::build(&cfg, &run, &BuildPcArgs::default())
        .expect_err("缺少 verified.json 必须报错");
    assert!(
        err.to_string().contains("verified.json"),
        "错误应提到 verified.json：{err}"
    );
    assert!(!run.file("pc-preview.yaml").exists(), "失败时不应写出预览");
}

#[test]
fn build_rejects_null_verified_file() {
    let tmp = TempDir::new().unwrap();
    let run = temp_run(&tmp);
    fs::write(run.file("verified.json"), "null").unwrap();
    let cfg = test_config(tmp.path());

    let err = build_pc::build(&cfg, &run, &BuildPcArgs::default())
        .expect_err("verified.json 为 null 必须报错");
    assert!(err.to_string().contains("verified.json"));
}

#[test]
fn build_rejects_non_array_verified_file() {
    let tmp = TempDir::new().unwrap();
    let run = temp_run(&tmp);
    fs::write(run.file("verified.json"), r#"{"nodes": []}"#).unwrap();
    let cfg = test_config(tmp.path());

    let err = build_pc::build(&cfg, &run, &BuildPcArgs::default())
        .expect_err("verified.json 顶层必须是数组");
    assert!(err.to_string().contains("verified.json"));
}

#[test]
fn build_rejects_empty_subscription() {
    let tmp = TempDir::new().unwrap();
    let run = temp_run(&tmp);
    fs::write(run.file("verified.json"), "[]").unwrap();
    let sub = tmp.path().join("subscription.yaml");
    fs::write(&sub, "proxies: []\nproxy-groups: []\n").unwrap();
    let mut cfg = test_config(tmp.path());
    set_subscription(&mut cfg, &sub);

    let err = build_pc::build(&cfg, &run, &BuildPcArgs::default()).expect_err("空订阅必须报错");
    assert!(
        err.to_string().contains("线上订阅为空或格式异常"),
        "错误提示应与 Python 一致：{err}"
    );
    assert!(!run.file("pc-preview.yaml").exists());
}

#[test]
fn build_requires_subscription_config() {
    let tmp = TempDir::new().unwrap();
    let run = temp_run(&tmp);
    fs::write(run.file("verified.json"), "[]").unwrap();
    let cfg = test_config(tmp.path());

    let err = build_pc::build(&cfg, &run, &BuildPcArgs::default())
        .expect_err("未配置 clash.subscription 必须报错");
    assert!(
        err.to_string().contains("clash.subscription"),
        "错误应提到 clash.subscription：{err}"
    );
}

/// F4 集成用例：`select::compose_pc` 与 `core::fix_subscription` 就绪后去掉 ignore。
/// 准备一份最小 verified.json + subscription.yaml，断言 preview 落盘且含 proxies。
#[test]
#[ignore = "select::compose_pc 与 core::fix_subscription 仍是 stub；dry-run parity 留给 F4"]
fn build_dry_run_writes_preview() {
    let tmp = TempDir::new().unwrap();
    let run = temp_run(&tmp);

    let verified = json!([{
        "name": "US01-vless-direct-1.23s",
        "type": "vless",
        "server": "example.com",
        "port": 443,
        "uuid": "00000000-0000-4000-8000-000000000000",
        "_https_ok": true,
        "_best": 1230,
        "_exit": "US",
    }]);
    fs::write(
        run.file("verified.json"),
        serde_json::to_string(&verified).unwrap(),
    )
    .unwrap();

    let sub = tmp.path().join("subscription.yaml");
    fs::write(
        &sub,
        "proxies:\n  - name: US00-vless-direct-1.00s\n    type: vless\n    server: sub.example.com\n    port: 443\n    uuid: 11111111-1111-4111-8111-111111111111\nproxy-groups: []\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();
    let mut cfg = test_config(tmp.path());
    set_subscription(&mut cfg, &sub);

    let info = build_pc::build(&cfg, &run, &BuildPcArgs::default()).expect("dry-run 必须成功");
    assert_eq!(info.surv, 1);
    assert!(run.file("pc-preview.yaml").exists(), "dry-run 应写出预览");

    let preview = cnodes_core::util::load_yaml(&run.file("pc-preview.yaml")).unwrap();
    assert!(
        preview
            .get("proxies")
            .is_some_and(|value| value.as_array().is_some_and(|a| !a.is_empty())),
        "预览必须包含节点"
    );
}
