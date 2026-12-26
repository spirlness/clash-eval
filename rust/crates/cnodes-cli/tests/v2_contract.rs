use std::fs;
use std::process::Command;

fn cnodes(root: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cnodes"))
        .env("CNODES_ROOT", root)
        .env_remove("CNODES_CONFIG")
        .args(args)
        .output()
        .expect("run cnodes")
}

#[test]
fn config_validate_and_maintain_plan_honor_v2_schema_and_json() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("config");
    fs::create_dir_all(&cfg_dir).unwrap();
    let sources = "https://example.invalid/sub\n";
    fs::write(cfg_dir.join("sources.txt"), sources).unwrap();

    let bad = cnodes(dir.path(), &["config", "validate"]);
    assert_eq!(bad.status.code(), Some(3), "missing file is config error");
    let bad_json: serde_json::Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(bad_json["schema_version"], 2);
    assert_eq!(bad_json["error"]["code"], "config_error");

    let yaml = format!(
        "schema_version: 2\npaths:\n  data: {}\n  output: {}\nphone:\n  port: 59555\ntemp_core:\n  port: 59556\n  mixed_port: 59557\n",
        dir.path().join("data").display().to_string().replace('\\', "/"),
        dir.path().join("out").display().to_string().replace('\\', "/"),
    );
    let cfg_path = cfg_dir.join("settings.yaml");
    fs::write(&cfg_path, yaml).unwrap();
    let valid = cnodes(dir.path(), &["config", "validate"]);
    assert!(
        valid.status.success(),
        "{}",
        String::from_utf8_lossy(&valid.stdout)
    );
    let value: serde_json::Value = serde_json::from_slice(&valid.stdout).unwrap();
    assert_eq!(value["status"], "success");

    let before: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
    let plan = cnodes(
        dir.path(),
        &["maintain", "--plan", "--json", "--bypass", "auto"],
    );
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stdout)
    );
    let plan_json: serde_json::Value = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(plan_json["command"], "maintain");
    assert_eq!(plan_json["data"]["bypass_mode"], "auto");
    assert_eq!(plan_json["data"]["writes_pc"], false);
    let after: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(
        before.len(),
        after.len(),
        "--plan must not create run directories"
    );

    let pending_dir = dir.path().join("data");
    fs::create_dir_all(&pending_dir).unwrap();
    fs::write(pending_dir.join("tun-recovery.json"), "{}").unwrap();
    let pending = cnodes(dir.path(), &["maintain", "--plan", "--json"]);
    let pending_json: serde_json::Value = serde_json::from_slice(&pending.stdout).unwrap();
    assert_eq!(pending_json["data"]["tun_recovery_pending"], true);
    assert!(pending_json["data"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str().unwrap().contains("tun-recovery")));
}

#[test]
fn production_status_accepts_versioned_settings_and_retire_check_blocks_pending_state() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("config")).unwrap();
    let cfg = dir.path().join("config/settings.yaml");
    fs::write(
        &cfg,
        "schema_version: 2\npaths:\n  data: \"data\"\n  output: \"out\"\nclash:\n  controller: http://127.0.0.1:59991\ntemp_core:\n  port: 59992\n  mixed_port: 59993\nphone:\n  port: 59994\n  token: auto\n",
    )
    .unwrap();
    let status = cnodes(
        dir.path(),
        &["status", "--json", "--config", cfg.to_str().unwrap()],
    );
    assert!(
        status.status.success(),
        "versioned settings must work on production status: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    let clean = cnodes(
        dir.path(),
        &["retire-check", "--config", cfg.to_str().unwrap()],
    );
    assert_eq!(clean.status.code(), Some(0));
    let report: serde_json::Value = serde_json::from_slice(&clean.stdout).unwrap();
    assert_eq!(report["safe_to_retire"], true);

    let backup = dir.path().join("data/backups/pending-one");
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("apply-journal.json"), r#"{"state":"pending"}"#).unwrap();
    let blocked = cnodes(
        dir.path(),
        &["retire-check", "--config", cfg.to_str().unwrap()],
    );
    assert_eq!(blocked.status.code(), Some(10));
    let report: serde_json::Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(report["safe_to_retire"], false);
    assert!(report["rollback_steps"].as_array().unwrap().len() >= 2);
}
