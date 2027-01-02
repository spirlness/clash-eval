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

#[test]
fn doctor_reports_actionable_hints_for_auth_mmdb_exe_and_corrupted_journal() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("coretest")).unwrap();
    fs::create_dir_all(root.join("data/backups/bad")).unwrap();
    fs::create_dir_all(root.join("exe-dir")).unwrap();
    fs::write(root.join("coretest/Country.mmdb"), b"<html>404</html>").unwrap();
    fs::write(root.join("data/tun-recovery.json"), "{}").unwrap();
    fs::write(root.join("data/backups/bad/apply-journal.json"), "not-json").unwrap();

    // 启动返回 HTTP 401 的回环 mock 控制器。
    let server = std::sync::Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let addr = server.server_addr().to_ip().unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_bg = stop.clone();
    let server_bg = server.clone();
    let handle = std::thread::spawn(move || {
        while !stop_bg.load(std::sync::atomic::Ordering::SeqCst) {
            if let Ok(Some(req)) = server_bg.recv_timeout(std::time::Duration::from_millis(50)) {
                let _ = req.respond(tiny_http::Response::from_string("").with_status_code(401));
            }
        }
    });

    let cfg = root.join("config/settings.yaml");
    fs::write(
        &cfg,
        format!(
            "schema_version: 2\nclash:\n  exe: exe-dir\n  controller: http://{addr}\n  secret: super-secret-do-not-print\ntemp_core:\n  port: 59751\n  mixed_port: 59752\nphone:\n  port: 59753\n"
        ),
    )
    .unwrap();

    let out = cnodes(root, &["doctor"]);
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "doctor 应失败：{combined}");
    assert!(
        combined.contains("401") && combined.contains("clash.secret"),
        "{combined}"
    );
    assert!(
        !combined.contains("super-secret-do-not-print"),
        "绝不能泄露明文 secret：{combined}"
    );
    assert!(combined.contains("目录"), "{combined}");
    assert!(combined.contains("格式无效或已损坏"), "{combined}");
    assert!(combined.contains("cnodes recover"), "{combined}");
    assert!(
        combined.contains("apply-journal.json") && combined.contains("勿删除备份目录"),
        "{combined}"
    );

    let status = cnodes(root, &["status", "--json"]);
    let status_json: serde_json::Value =
        serde_json::from_slice(&status.stdout).expect("status --json 应输出单份合法 JSON");
    assert_eq!(status_json["healthy"], false);

    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn maintain_plan_reports_pending_and_corrupted_apply_journal_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(root.join("config/sources.txt"), "# offline\n").unwrap();
    fs::write(root.join("config/settings.yaml"), "schema_version: 2\n").unwrap();
    let tx_dir = root.join("data/backups/tx1");
    fs::create_dir_all(&tx_dir).unwrap();
    let journal = tx_dir.join("apply-journal.json");

    fs::write(&journal, r#"{"state":"pending"}"#).unwrap();
    let pending = cnodes(root, &["maintain", "--plan", "--json", "--publish", "none"]);
    assert!(pending.status.success());
    let pending_json: serde_json::Value = serde_json::from_slice(&pending.stdout).unwrap();
    let conflicts = pending_json["data"]["conflicts"].as_array().unwrap();
    assert!(
        conflicts.iter().any(|v| {
            let s = v.as_str().unwrap();
            s.contains("apply-journal.json") && s.contains("cnodes recover")
        }),
        "{pending_json}"
    );
    assert!(!root.join("data/runs").exists(), "--plan 不得创建运行目录");

    fs::write(&journal, "{broken").unwrap();
    let corrupt = cnodes(root, &["maintain", "--plan", "--json", "--publish", "none"]);
    assert!(corrupt.status.success());
    let corrupt_json: serde_json::Value = serde_json::from_slice(&corrupt.stdout).unwrap();
    let conflicts = corrupt_json["data"]["conflicts"].as_array().unwrap();
    assert!(
        conflicts.iter().any(|v| {
            let s = v.as_str().unwrap();
            s.contains("损坏") && s.contains("人工核查")
        }),
        "{corrupt_json}"
    );
}

#[test]
fn recover_reports_controller_mismatch_and_coexisting_apply_journal() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("data/backups/tx1")).unwrap();
    fs::write(
        root.join("config/settings.yaml"),
        "schema_version: 2\nclash:\n  controller: http://127.0.0.1:59811\ntemp_core:\n  port: 59812\n  mixed_port: 59813\nphone:\n  port: 59814\n",
    )
    .unwrap();
    let tun_journal = root.join("data/tun-recovery.json");
    fs::write(
        &tun_journal,
        r#"{"controller":"http://127.0.0.1:59999","enabled":true}"#,
    )
    .unwrap();
    fs::write(
        root.join("data/backups/tx1/apply-journal.json"),
        r#"{"state":"pending"}"#,
    )
    .unwrap();

    let human = cnodes(root, &["recover"]);
    assert_eq!(human.status.code(), Some(10));
    let stderr = String::from_utf8_lossy(&human.stderr);
    assert!(stderr.contains("其他 Clash 控制器"), "{stderr}");
    assert!(stderr.contains("127.0.0.1:59999"), "{stderr}");
    assert!(stderr.contains("未完结的电脑下发事务"), "{stderr}");
    assert!(stderr.contains("建议："), "{stderr}");
    assert!(tun_journal.exists());

    let json_out = cnodes(root, &["recover", "--json"]);
    assert_eq!(json_out.status.code(), Some(10));
    let parsed: serde_json::Value =
        serde_json::from_slice(&json_out.stdout).expect("recover --json 应仅输出单份合法 JSON");
    assert_eq!(parsed["error"]["code"], "recovery_failed");
    assert!(tun_journal.exists());
}
