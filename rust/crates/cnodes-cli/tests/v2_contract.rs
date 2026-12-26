use std::fs;
use std::process::Command;

fn mock_controller() -> std::sync::Arc<tiny_http::Server> {
    let server = std::sync::Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let listener = server.clone();
    std::thread::spawn(move || {
        while let Ok(Some(req)) = listener.recv_timeout(std::time::Duration::from_secs(20)) {
            let _ = req.respond(tiny_http::Response::from_string(
                r#"{"tun":{"enable":true}}"#,
            ));
        }
    });
    server
}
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
    let mock = mock_controller();
    fs::write(
        &cfg,
        format!("schema_version: 2\npaths:\n  data: \"data\"\n  output: \"out\"\nclash:\n  controller: http://{}\ntemp_core:\n  port: 59992\n  mixed_port: 59993\nphone:\n  port: 59994\n  token: auto\n",mock.server_addr()),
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

#[test]
fn legacy_migration_requires_explicit_v2_before_production_commands() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("config");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("sources.txt"),
        "https://example.invalid/sub
",
    )
    .unwrap();
    let cfg = cfg_dir.join("settings.yaml");
    let mock = mock_controller();
    fs::write(
        &cfg,
        format!(
            "clash:\n  controller: http://{}\nphone:
  token: ''
  port: 59651
temp_core:
  port: 59652
  mixed_port: 59653
",
            mock.server_addr()
        ),
    )
    .unwrap();

    let legacy = cnodes(
        dir.path(),
        &["status", "--json", "--config", cfg.to_str().unwrap()],
    );
    assert_eq!(
        legacy.status.code(),
        Some(3),
        "legacy config must be rejected with exit code 3"
    );

    let preview = cnodes(
        dir.path(),
        &["config", "migrate", "--config", cfg.to_str().unwrap()],
    );
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(String::from_utf8_lossy(&preview.stdout).contains("schema_version: 2"));
    assert!(
        fs::read_to_string(&cfg).unwrap().contains("token: ''"),
        "dry-run must not write"
    );

    let apply = cnodes(
        dir.path(),
        &[
            "config",
            "migrate",
            "--apply",
            "--config",
            cfg.to_str().unwrap(),
        ],
    );
    assert!(
        apply.status.success(),
        "{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    assert!(fs::read_to_string(&cfg)
        .unwrap()
        .contains("schema_version: 2"));
    assert!(fs::read_to_string(cfg_dir.join("settings.yaml.v1.bak"))
        .unwrap()
        .contains("token: ''"));

    let valid = cnodes(
        dir.path(),
        &["config", "validate", "--config", cfg.to_str().unwrap()],
    );
    assert!(
        valid.status.success(),
        "{}",
        String::from_utf8_lossy(&valid.stdout)
    );
    let status = cnodes(
        dir.path(),
        &["status", "--json", "--config", cfg.to_str().unwrap()],
    );
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );

    let recover = cnodes(
        dir.path(),
        &["recover", "--json", "--config", cfg.to_str().unwrap()],
    );
    assert!(
        recover.status.success(),
        "{}",
        String::from_utf8_lossy(&recover.stdout)
    );
    fs::create_dir_all(dir.path().join("data")).unwrap();
    fs::write(
        dir.path().join("data/tun-recovery.json"),
        serde_json::json!({"controller":format!("http://{}",mock.server_addr()),"enabled":true})
            .to_string(),
    )
    .unwrap();
    let restored = cnodes(dir.path(), &["recover", "--json"]);
    assert!(restored.status.success());
    serde_json::from_slice::<serde_json::Value>(&restored.stdout).unwrap();
    assert!(!dir.path().join("data/tun-recovery.json").exists());
    let journal = dir.path().join("data/tun-recovery.json");
    fs::write(&journal, "{}").unwrap();
    let blocked = cnodes(dir.path(), &["build-pc", "--run", "absent"]);
    assert_eq!(blocked.status.code(), Some(10));
    let failed = cnodes(dir.path(), &["recover", "--json"]);
    assert_eq!(failed.status.code(), Some(10));
    let error: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(error["error"]["code"], "recovery_failed");
    assert!(journal.exists());
    let rec_json: serde_json::Value = serde_json::from_slice(&recover.stdout).unwrap();
    assert_eq!(rec_json["data"]["recovered"], true);
}

#[test]
fn migration_is_lossless_or_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("config")).unwrap();
    let path = root.join("config/settings.yaml");
    let bak = root.join("config/settings.yaml.v1.bak");
    for bad in [
        "schema_version: 3",
        "unknown: 1",
        "pc: {recheck_workers: 0}",
        "verify: {require: {unknown: 204}}",
    ] {
        fs::write(&path, bad).unwrap();
        assert_eq!(
            cnodes(root, &["config", "migrate", "--apply"])
                .status
                .code(),
            Some(3)
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
        assert!(!bak.exists());
        fs::write(&path, format!("schema_version: 2\n{bad}")).unwrap();
        for cmd in [
            &["config", "validate"][..],
            &["maintain", "--plan", "--json"],
            &["history"],
        ] {
            assert_eq!(cnodes(root, cmd).status.code(), Some(3));
        }
    }
    let raw="scan: {max_profiles: 0}\nnetwork: {bypass_mode: 'off'}\nclash: {secret: synthetic-private}";
    fs::write(&path, raw).unwrap();
    fs::write(&bak, "unrelated").unwrap();
    let args = ["config", "migrate", "--apply"];
    assert_eq!(cnodes(root, &args).status.code(), Some(3));
    assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    fs::remove_file(&bak).unwrap();
    let out = cnodes(root, &["config", "migrate"]);
    assert!(out.status.success());
    assert!(!String::from_utf8(out.stdout)
        .unwrap()
        .contains("synthetic-private"));
    for _ in 0..2 {
        assert!(cnodes(root, &args).status.success());
    }
    assert_eq!(fs::read_to_string(&bak).unwrap(), raw);
    let cfg = cnodes_core::config::load_strict_v2(Some(&path)).unwrap();
    assert_eq!(cfg.get_str("phone.token", "missing"), "");
    assert_eq!(cfg.get_str("network.bypass_mode", ""), "disable_tun");
    assert_eq!(cfg.get_i64("scan.max_profiles", -1), 0);
}
#[test]
fn retirement_checks_old_root_and_nested_journals() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let old = root.join("old");
    let backup = old.join("data/runs/a/b/backup/job");
    fs::create_dir_all(&backup).unwrap();
    let args = ["retire-check", "--root", old.to_str().unwrap()];
    let journal = backup.join("apply-journal.json");
    for raw in ["invalid", r#"{"state":"pending"}"#] {
        fs::write(&journal, raw).unwrap();
        assert_eq!(cnodes(root, &args).status.code(), Some(10));
    }
    fs::write(journal, r#"{"state":"restored"}"#).unwrap();
    assert!(cnodes(root, &args).status.success());
    fs::write(old.join("data/tun-recovery.json"), "{}").unwrap();
    assert_eq!(cnodes(root, &args).status.code(), Some(10));
}
#[test]
fn plans_reflect_mode_and_publication() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("config")).unwrap();
    fs::write(root.join("config/settings.yaml"), "schema_version: 2").unwrap();
    for (mode, budget) in [("quick", 1024), ("daily", 6144), ("full", 0)] {
        for target in ["none", "phone", "both"] {
            let out = cnodes(
                root,
                &[
                    "maintain",
                    "--plan",
                    "--json",
                    "--mode",
                    mode,
                    "--publish",
                    target,
                ],
            );
            let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            let d = &doc["data"];
            assert_eq!(d["writes_pc"], target == "both");
            assert_eq!(d["publish_target"], target);
            assert_eq!(d["scan_budget"], budget);
            assert_eq!(d["stages"].as_array().unwrap().last().unwrap(), "pc");
        }
    }
    assert_eq!(
        cnodes(root, &["maintain", "--publish", "phone", "--apply"])
            .status
            .code(),
        Some(2)
    );
    assert!(!root.join("data").exists());
}
