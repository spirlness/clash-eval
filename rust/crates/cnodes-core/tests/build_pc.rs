//! `build_pc::build` 的黑盒测试。
//!
//! 覆盖失败路径与 dry-run（`select::compose_pc` + `core::fix_subscription` 已就绪）：
//! dry-run 用例会真实调用本机 `mihomo -t` 校验预览。
//!
//! 测试只写临时目录；不读 `config/settings.yaml`，不碰 `data/`、`output/`，更不执行
//! `--apply`。

use std::fs;
use std::path::Path;

use cnodes_core::build_pc;
use cnodes_core::config;
use cnodes_core::transaction::Transaction;
use cnodes_core::types::{BuildPcArgs, Config, Run};
use serde_json::{json, Value};
use tempfile::TempDir;

fn test_config(root: &Path) -> Config {
    Config {
        data: config::defaults(),
        source: None,
        root: root.to_path_buf(),
        settings: cnodes_core::schema::Settings::default(),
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

#[test]
fn build_recovers_pending_transaction_even_on_dry_run() {
    let tmp = TempDir::new().unwrap();
    let run = temp_run(&tmp);
    let mut cfg = test_config(tmp.path());
    let target = tmp.path().join("online-subscription.yaml");
    set_subscription(&mut cfg, &target);
    fs::write(&target, b"old").unwrap();

    let transaction = Transaction::begin(
        &tmp.path()
            .join("data")
            .join("runs")
            .join("pending")
            .join("backup"),
        std::slice::from_ref(&target),
    )
    .expect("创建未完成事务");
    transaction.replace(&target, b"new").unwrap();
    let err = build_pc::build(&cfg, &run, &BuildPcArgs::default())
        .expect_err("缺少 verified.json 仍应报错");
    assert!(err.to_string().contains("verified.json"), "{err}");
    assert_eq!(
        fs::read(&target).unwrap(),
        b"old",
        "dry-run 前也必须先恢复残留事务"
    );
}

/// dry-run 端到端用例：准备一份最小 verified.json + subscription.yaml，断言 preview
/// 落盘且含 proxies。`fix_subscription` 会真实调用本机 `mihomo -t`（节点合法，应一次通过）。
#[test]
#[ignore = "需要本机 mihomo 与 Country.mmdb"]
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

    if let Ok(exe) = std::env::var("CNODES_TEST_MIHOMO") {
        cfg.data["clash"]["exe"] = exe.into();
    }
    let before = fs::read(&sub).unwrap();
    let info = build_pc::build(&cfg, &run, &BuildPcArgs::default()).expect("dry-run 必须成功");
    assert_eq!(fs::read(&sub).unwrap(), before);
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

#[test]
fn pending_recovery_preflights_all_targets_and_finds_nested_runs() {
    use cnodes_core::transaction::ControllerState;
    for case in [
        "controller",
        "target",
        "runtime",
        "damaged",
        "foreign_backup",
    ] {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let mut cfg = test_config(root);
        let mut files = Vec::new();
        for key in ["subscription", "profile", "runtime"] {
            let path = root.join(key);
            fs::write(&path, "mode: rule").unwrap();
            cfg.data["clash"][key] = json!(path);
            files.push(path);
        }
        let parent = if case == "controller" {
            root.join("data/runs/group/child/backup")
        } else {
            root.join("data/backups")
        };
        let txn = Transaction::begin_with_controller(
            &parent,
            &files,
            Some(ControllerState {
                endpoint: cfg.get_str("clash.controller", ""),
                mode: "rule".into(),
                tun: false,
                global: "DIRECT".into(),
            }),
        )
        .unwrap();
        for path in &files {
            txn.replace(path, b"new").unwrap();
        }
        let journal = txn.directory().join("apply-journal.json");
        match case {
            "controller" => cfg.data["clash"]["controller"] = json!("http://127.0.0.1:1"),
            "target" => cfg.data["clash"]["profile"] = json!(root.join("other")),
            "damaged" => fs::write(txn.directory().join("0-backup"), "truncated").unwrap(),
            "runtime" => fs::write(txn.directory().join("2-backup"), "bad: [").unwrap(),
            _ => {
                let mut doc: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
                doc["files"][1]["backup"] = json!(files[0]);
                fs::write(&journal, doc.to_string()).unwrap();
            }
        }
        assert!(cnodes_core::ops::health(&cfg, true)
            .unwrap()
            .alerts
            .iter()
            .any(|s| s.contains("待恢复电脑")));
        assert!(build_pc::recover_pending(&cfg).is_err());
        for path in files {
            assert_eq!(fs::read(path).unwrap(), b"new", "{case}");
        }
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(journal).unwrap()).unwrap()["state"],
            "pending"
        );
    }
}
