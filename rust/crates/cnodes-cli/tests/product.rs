use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

fn cli(root: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cnodes"));
    c.current_dir(root)
        .env("CNODES_ROOT", root)
        .env_remove("CNODES_CONFIG")
        .stdin(Stdio::null());
    c
}

#[test]
fn diagnose_never_copies_untrusted_text() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    fs::create_dir_all(p.join("config")).unwrap();
    fs::create_dir_all(p.join("data/runs/private-node")).unwrap();
    let summary = p.join("data/runs/private-node/summary.json");
    fs::write(&summary,r#"{"failed_stage":"private-node","error":"https://private-node:secret@192.0.2.1","counts":{"verified":7,"scanned":10000001}}"#).unwrap();
    let cfg = p.join("config/settings.yaml");
    for (data, expected) in [
        ("", "missing"),
        ("private-node: [\nsecret", "invalid_yaml"),
        ("schema_version: 2\nprivate-node: secret", "invalid_schema"),
        ("schema_version: 2\nclash:\n  secret: private-node", "valid"),
    ] {
        if !data.is_empty() {
            fs::write(&cfg, data).unwrap();
        }
        let o = cli(p).args(["diagnose", "--json"]).output().unwrap();
        assert!(o.status.success());
        assert!(o.stderr.is_empty());
        let report: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(report["config_state"], expected);
        assert_eq!(report["latest"]["stage"], "unknown");
        assert_eq!(report["latest"]["verified"], 7);
        assert!(report["latest"]["scanned"].is_null());
        assert_eq!(report.as_object().unwrap().len(), 9);
        for marker in ["private-node", "secret", "192.0.2.1", "https://"] {
            assert!(!report.to_string().contains(marker));
        }
    }
    fs::write(summary, "private-node").unwrap();
    fs::write(cfg, vec![b'x'; 1048577]).unwrap();
    let write = || {
        cli(p)
            .args(["diagnose", "--json", "--output", "report.json"])
            .output()
            .unwrap()
    };
    let o = write();
    assert!(o.status.success() && o.stdout.is_empty() && o.stderr.is_empty());
    let path = p.join("report.json");
    let body = fs::read_to_string(&path).unwrap();
    assert!(
        body.contains("unsupported") && body.contains("invalid") && !body.contains("private-node")
    );
    assert!(!write().status.success());
    assert_eq!(body, fs::read_to_string(path).unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            p.join("report.json")
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
#[test]
fn interactive_rejects_redirected_input_and_preview_is_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    assert_eq!(
        cli(p)
            .args(["init", "--interactive"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
    assert!(cli(p)
        .args(["init", "--dry-run"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(p.read_dir().unwrap().next().is_none());
}

#[test]
fn init_refuses_stale_plan_and_conflicting_backup() {
    use cnodes_core::{
        init::{prepare, ProbeEnv},
        types::InitArgs,
    };
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    let target = p.join("测试 config.yaml");
    let args = InitArgs {
        force: true,
        dry_run: false,
        mmdb: None,
        mihomo: None,
        clash_dir: None,
    };
    let create = || prepare(p, Some(&target), &args, &ProbeEnv::default()).unwrap();
    let mut plan = create();
    fs::write(&target, "schema_version: 2").unwrap();
    assert!(plan.commit().is_err());
    fs::write(p.join("测试 config.yaml.bak"), "other").unwrap();
    assert!(create().commit().is_err());
    assert_eq!(fs::read_to_string(target).unwrap(), "schema_version: 2");
    assert!(!p.join("data").exists());
}

#[test]
fn documented_setup_options_and_outputs_match_the_binary() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    fs::create_dir(p.join("config")).unwrap();
    fs::write(p.join("config/sources.txt"), "# offline\n").unwrap();
    for (subcommand, options) in [
        (
            "init",
            &[
                "--interactive",
                "--dry-run",
                "--clash-dir",
                "--mihomo",
                "--mmdb",
            ][..],
        ),
        ("diagnose", &["--json", "--output"][..]),
        ("maintain", &["--plan", "--publish", "--json"][..]),
        ("config", &["--apply", "--config"][..]),
    ] {
        let out = cli(p).args([subcommand, "--help"]).output().unwrap();
        assert!(out.status.success());
        let help = String::from_utf8(out.stdout).unwrap();
        for option in options {
            assert!(help.contains(option), "{subcommand} {option}");
        }
    }
    fs::write(p.join("config/settings.yaml"), "schema_version: 2\n").unwrap();
    let out = cli(p)
        .args(["maintain", "--plan", "--json", "--publish", "none"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["data"]["writes_pc"], false);
    assert_eq!(result["data"]["publishes_phone"], false);
    assert_eq!(result["data"]["conflicts"], serde_json::json!([]));
    assert!(!p.join("data").exists());
}

#[test]
fn diagnose_resolves_path_mihomo_and_custom_coretest_mmdb() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let bin_dir = tempfile::tempdir().unwrap();
    let exe_name = if cfg!(windows) {
        "custom-mihomo-diag.exe"
    } else {
        "custom-mihomo-diag"
    };
    let fake_bin = bin_dir.path().join(exe_name);
    fs::write(&fake_bin, b"#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let custom_coretest = p.join("alt-coretest");
    fs::create_dir_all(&custom_coretest).unwrap();
    fs::create_dir_all(p.join("config")).unwrap();
    fs::write(
        custom_coretest.join("Country.mmdb"),
        cnodes_core::mmdb::testing::minimal_database(),
    )
    .unwrap();
    fs::write(
        p.join("config/settings.yaml"),
        format!("schema_version: 2\npaths:\n  coretest: alt-coretest\nclash:\n  exe: {exe_name}\n"),
    )
    .unwrap();

    let path_var = match std::env::var_os("PATH") {
        Some(existing) => {
            let mut paths = vec![bin_dir.path().to_path_buf()];
            paths.extend(std::env::split_paths(&existing));
            std::env::join_paths(paths).unwrap()
        }
        None => bin_dir.path().as_os_str().to_os_string(),
    };

    let out = cli(p)
        .env("PATH", &path_var)
        .args(["diagnose", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report.as_object().unwrap().len(), 9);
    assert_eq!(report["config_state"], "valid");
    assert_eq!(report["mihomo_present"], true);
    assert_eq!(report["mmdb_present"], true);
    let raw = report.to_string();
    assert!(!raw.contains("alt-coretest") && !raw.contains(exe_name));

    // 将 Country.mmdb 替换为损坏内容后应报告 mmdb_present = false。
    fs::write(custom_coretest.join("Country.mmdb"), b"<html>404</html>").unwrap();
    let bad = cli(p)
        .env("PATH", &path_var)
        .args(["diagnose", "--json"])
        .output()
        .unwrap();
    assert!(bad.status.success());
    let bad_report: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(bad_report["mmdb_present"], false);
}

#[cfg(unix)]
#[test]
fn diagnostic_input_and_output_do_not_follow_links() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("settings.yaml"), "schema_version: 2\n").unwrap();
    symlink(outside.path(), root.path().join("config")).unwrap();
    let out = cli(root.path())
        .args(["diagnose", "--json"])
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["config_state"], "blocked");
    let out = cli(root.path())
        .args(["diagnose", "--output", "config/report.txt"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!outside.path().join("report.txt").exists());
}
