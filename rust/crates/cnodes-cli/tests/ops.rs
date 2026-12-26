//! CLI 无人值守闭环测试：失败摘要与 `status --check`。
//!
//! 只使用临时根目录与 127.0.0.1 临时端口；不读真实 settings、不跑网络流水线。

use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use cnodes_core::ops::{self, RunSummary};
use cnodes_core::types::Run;

static MAINTENANCE_TEST: Mutex<()> = Mutex::new(());

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn take(&mut self) -> Child {
        self.0.take().expect("子进程已被移交")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct ServerGuard {
    server: Arc<tiny_http::Server>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_cnodes"))
}

fn runs(cfg_root: &Path) -> Vec<Run> {
    let root = cfg_root.join("data").join("runs");
    let mut runs: Vec<Run> = std::fs::read_dir(&root)
        .expect("读取 runs")
        .flatten()
        .map(|entry| Run { path: entry.path() })
        .collect();
    runs.sort_by(|a, b| b.path.cmp(&a.path));
    runs
}

#[test]
fn fetch_failure_preserves_actual_counts_and_distinguishes_empty_manifest() {
    let _serial = MAINTENANCE_TEST.lock().unwrap_or_else(|e| e.into_inner());
    for (input, failures, message) in [
        (
            "one http://\ntwo https://\nthree http://\n",
            3,
            "全部源下载失败",
        ),
        ("# empty\n", 0, "源清单为空"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("sources.txt");
        std::fs::write(&src, input).unwrap();
        let result = binary()
            .env("CNODES_ROOT", tmp.path())
            .env_remove("CNODES_CONFIG")
            .args(["maintain", "--preview", "--sources"])
            .arg(src)
            .output()
            .unwrap();
        assert!(!result.status.success());
        let run = &runs(tmp.path())[0];
        let summary = ops::read_summary(run).unwrap().unwrap();
        assert_eq!(summary.failed_stage.as_deref(), Some("fetch"));
        assert_eq!(summary.counts.fetched_fail, failures);
        assert!(summary.error.unwrap().contains(message));
        assert!(!run.file("pool.json").exists());
        assert!(!run.file("pc-started").exists());
    }
}

#[test]
fn maintain_failure_writes_failed_summary() {
    let _serial = MAINTENANCE_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("临时目录");
    let missing = tmp.path().join("missing-sources.txt");
    let output = binary()
        .env("CNODES_ROOT", tmp.path())
        .args(["maintain", "--sources"])
        .arg(&missing)
        .output()
        .expect("启动 cnodes");
    assert!(!output.status.success(), "缺少源清单时 maintain 必须失败");

    let runs = runs(tmp.path());
    assert_eq!(runs.len(), 1, "应创建一次运行目录");
    let summary = ops::read_summary(&runs[0])
        .expect("读取摘要")
        .expect("失败也必须写摘要");
    assert_eq!(summary.status, "failed");
    assert_eq!(summary.failed_stage.as_deref(), Some("prepare"));
    assert!(
        summary.error.as_deref().unwrap_or("").contains("源清单"),
        "{:?}",
        summary.error
    );
}

#[test]
fn active_scan_blocks_other_cli_and_failed_tun_restore_is_retried() {
    let _serial = MAINTENANCE_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let conf = root.path().join("settings.yaml");
    std::fs::write(
        &conf,
        format!(
            "schema_version: 2\nclash:\n  controller: http://{}\nnetwork:\n  control_min_ms: 0\n  control_target: 127.0.0.1:1\n",
            server.server_addr()
        ),
    )
    .unwrap();
    let run = root.path().join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::write(run.join("pool.json"), "[]").unwrap();

    let enabled = Arc::new(AtomicBool::new(true));
    let fail_restore = Arc::new(AtomicBool::new(true));
    let (disabled_tx, disabled_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let worker = {
        let server = Arc::clone(&server);
        let enabled = Arc::clone(&enabled);
        let fail_restore = Arc::clone(&fail_restore);
        std::thread::spawn(move || {
            while let Ok(mut request) = server.recv() {
                let path = request.url();
                assert_eq!(path, "/configs");
                if request.method() == &tiny_http::Method::Get {
                    let on = enabled.load(Ordering::SeqCst);
                    request
                        .respond(tiny_http::Response::from_string(format!(
                            r#"{{"tun":{{"enable":{on}}}}}"#
                        )))
                        .unwrap();
                } else {
                    let mut body = String::new();
                    request.as_reader().read_to_string(&mut body).unwrap();
                    let on = body.contains("true");
                    if !on {
                        enabled.store(false, Ordering::SeqCst);
                        disabled_tx.send(()).unwrap();
                        resume_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                    }
                    let status = if on && fail_restore.load(Ordering::SeqCst) {
                        503
                    } else {
                        enabled.store(on, Ordering::SeqCst);
                        204
                    };
                    request.respond(tiny_http::Response::empty(status)).unwrap();
                }
            }
        })
    };
    let mut guard = ServerGuard {
        server: Arc::clone(&server),
        worker: Some(worker),
    };
    let command = || {
        let mut command = binary();
        command
            .env("CNODES_ROOT", root.path())
            .args(["--config"])
            .arg(&conf);
        command
    };
    let mut scan_guard = ChildGuard(Some(
        command()
            .args(["scan", "--no-sub", "--run"])
            .arg(&run)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    for _ in 0..100 {
        if disabled_rx.recv_timeout(Duration::from_millis(100)).is_ok() {
            break;
        }
        if scan_guard.0.as_mut().unwrap().try_wait().unwrap().is_some() {
            let out = scan_guard.take().wait_with_output().unwrap();
            panic!(
                "mock scan exited before TUN change: {}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
    }
    assert!(
        !enabled.load(Ordering::SeqCst),
        "mock controller did not receive request"
    );

    let phone = command()
        .args(["build-phone", "--run"])
        .arg(&run)
        .output()
        .unwrap();
    assert_eq!(phone.status.code(), Some(7));
    assert!(String::from_utf8_lossy(&phone.stdout).contains("另一个 cnodes 进程"));
    assert!(!run.join("logs/build-phone.log").exists());
    let competing = command()
        .args(["build-pc", "--run"])
        .arg(&run)
        .output()
        .unwrap();
    resume_tx.send(()).unwrap();
    assert_eq!(competing.status.code(), Some(7));
    assert!(String::from_utf8_lossy(&competing.stdout).contains("另一个 cnodes 进程"));
    assert!(!run.join("logs/build-pc.log").exists());

    let failed = scan_guard.take().wait_with_output().unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stdout).contains("TUN 恢复失败"));
    let journal = root.path().join("data/tun-recovery.json");
    assert!(journal.is_file());
    assert!(!enabled.load(Ordering::SeqCst));

    fail_restore.store(false, Ordering::SeqCst);
    let retry = command()
        .args(["build-pc", "--run"])
        .arg(&run)
        .output()
        .unwrap();
    assert!(!retry.status.success(), "运行目录故意缺少 verified.json");
    assert!(String::from_utf8_lossy(&retry.stdout).contains("TUN 已恢复"));
    assert!(enabled.load(Ordering::SeqCst));
    assert!(!journal.exists());

    guard.server.unblock();
    guard.worker.take().unwrap().join().unwrap();
}

#[test]
fn scan_aborts_when_control_probe_is_too_fast_and_restores_tun() {
    let _serial = MAINTENANCE_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let probe_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let probe_addr = probe_listener.local_addr().unwrap();
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let conf = root.path().join("settings.yaml");
    std::fs::write(
        &conf,
        format!(
            "schema_version: 2\nclash:\n  controller: http://{}\nnetwork:\n  control_min_ms: 1500\n  control_target: {}\n",
            server.server_addr(),
            probe_addr
        ),
    )
    .unwrap();
    let run = root.path().join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::write(run.join("pool.json"), "[]").unwrap();

    let enabled = Arc::new(AtomicBool::new(true));
    let writes = Arc::new(Mutex::new(Vec::<bool>::new()));
    let worker = {
        let server = Arc::clone(&server);
        let enabled = Arc::clone(&enabled);
        let writes = Arc::clone(&writes);
        std::thread::spawn(move || {
            while let Ok(mut request) = server.recv() {
                assert_eq!(request.url(), "/configs");
                if request.method() == &tiny_http::Method::Get {
                    let on = enabled.load(Ordering::SeqCst);
                    request
                        .respond(tiny_http::Response::from_string(format!(
                            r#"{{"tun":{{"enable":{on}}}}}"#
                        )))
                        .unwrap();
                } else {
                    let mut body = String::new();
                    request.as_reader().read_to_string(&mut body).unwrap();
                    let on = body.contains("true");
                    enabled.store(on, Ordering::SeqCst);
                    writes.lock().unwrap().push(on);
                    request.respond(tiny_http::Response::empty(204)).unwrap();
                }
            }
        })
    };
    let mut guard = ServerGuard {
        server: Arc::clone(&server),
        worker: Some(worker),
    };

    let output = binary()
        .env("CNODES_ROOT", root.path())
        .args(["--config"])
        .arg(&conf)
        .args(["scan", "--no-sub", "--run"])
        .arg(&run)
        .output()
        .unwrap();
    guard.server.unblock();
    guard.worker.take().unwrap().join().unwrap();
    drop(probe_listener);

    assert!(!output.status.success(), "控制探测过快时必须中止扫描");
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("控制探测过快") || combined.contains("已中止"),
        "输出应指出控制探测过快中止：{combined}"
    );
    assert_eq!(*writes.lock().unwrap(), vec![false, true]);
    assert!(enabled.load(Ordering::SeqCst), "中止后必须恢复 TUN 原状态");
    assert!(
        !root.path().join("data/tun-recovery.json").exists(),
        "TUN 恢复成功后应清除 tun-recovery.json"
    );
}

#[test]
fn status_formats_reject_missing_content_even_with_fresh_summary_and_open_port() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听临时端口");
    let port = listener.local_addr().unwrap().port();
    let settings = tmp.path().join("config").join("settings.yaml");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        &settings,
        format!("schema_version: 2\nclash:\n  controller: http://127.0.0.1:1\nops:\n  max_age_hours: 30\nphone:\n  port: {port}\n"),
    )
    .unwrap();

    let run = Run {
        path: tmp.path().join("data").join("runs").join("20260101-0000"),
    };
    std::fs::create_dir_all(run.logs()).unwrap();
    let mut summary = RunSummary::new(&run, true);
    summary.succeed(
        &cnodes_core::types::Config::new(
            cnodes_core::config::defaults(),
            None,
            tmp.path().to_path_buf(),
        ),
        &run,
        true,
    );
    summary.write(&run).expect("写入摘要");

    for extra in [None, Some("--verbose"), Some("--json")] {
        let output = binary()
            .env("CNODES_ROOT", tmp.path())
            .args(["status", "--check"])
            .args(extra)
            .output()
            .unwrap();
        assert!(!output.status.success());
        if extra == Some("--json") {
            assert_eq!(output.status.code(), Some(11));
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap();
            let doc = String::from_utf8(output.stdout).unwrap();
            assert!(doc.contains(r#""healthy":false"#));
            assert!(doc.contains(r#""alerts":3"#));
            assert!(doc.contains(r#""phone_http","controller","subscription""#));
        } else {
            assert!(String::from_utf8_lossy(&output.stdout).contains("手机订阅缺失"));
        }
    }
    drop(listener);
}

#[test]
fn reject_missing_config_invalid_workers_and_conflicting_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        binary()
            .env("CNODES_ROOT", tmp.path())
            .env_remove("CNODES_CONFIG")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(!run(&["--config", "does-not-exist.yaml", "history"])
        .status
        .success());
    assert!(!run(&["maintain", "--preview", "--apply"]).status.success());
    assert!(!run(&["maintain", "--mode", "fastest"]).status.success());
    std::fs::create_dir(tmp.path().join("config")).unwrap();
    for invalid in [
        "schema_version: 2\nverify:\n  workers: 13",
        "schema_version: 2\nscan:\n  exit_workers: 13",
        "schema_version: 2\ntemp_core:\n  mixed_port: 9099",
        "schema_version: 2\nnetwork:\n  fetch_proxy_first: 'false'",
        "schema_version: 2\nscan:\n  tcp_workers: -1",
    ] {
        std::fs::write(tmp.path().join("config/settings.yaml"), invalid).unwrap();
        assert!(!run(&["history"]).status.success(), "{invalid}");
    }
    assert!(!tmp.path().join("data").exists());
}
#[test]
fn read_only_reports_work_without_a_run() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("config")).unwrap();
    std::fs::write(
        tmp.path().join("config/settings.yaml"),
        "schema_version: 2\nclash:\n  controller: http://127.0.0.1:1\nphone:\n  port: 2\n",
    )
    .unwrap();
    for args in [
        &["history", "--last", "2"][..],
        &["sources", "status"],
        &["sources", "report"],
        &["status", "--json"],
    ] {
        let result = binary()
            .env("CNODES_ROOT", tmp.path())
            .env_remove("CNODES_CONFIG")
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success());
        if args[0] == "status" {
            assert!(String::from_utf8_lossy(&result.stdout).contains("\"healthy\":false"))
        }
    }
    assert!(!tmp.path().join("data").exists());
}

#[test]
fn failed_manual_step_is_recorded_without_poisoning_health() {
    let tmp = tempfile::tempdir().unwrap();
    let result = binary()
        .env("CNODES_ROOT", tmp.path())
        .env_remove("CNODES_CONFIG")
        .args(["fetch", "--sources"])
        .arg(tmp.path().join("missing.txt"))
        .output()
        .unwrap();
    assert!(!result.status.success());
    let run = runs(tmp.path()).remove(0);
    let records = ops::manual_records(&run);
    assert_eq!(records[0].name, "fetch");
    assert_eq!(records[0].status, "failed");
    assert!(ops::read_summary(&run).unwrap().is_none());
}

#[test]
fn metrics_and_compare_are_offline_and_redact_secrets() {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["before", "after"] {
        let run = tmp.path().join("data/runs").join(name);
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("verified.json"),r#"[{"server":"private.invalid","port":443,"password":"never-print","_https_ok":true,"_exit":"US"}]"#).unwrap();
        std::fs::write(
            run.join("scan-metrics.json"),
            r#"{"tcp_ms":23,"error":"never-print"}"#,
        )
        .unwrap();
    }
    for args in [
        &["metrics", "--run", "before"][..],
        &["metrics", "--last", "2"],
        &["compare", "--base", "before", "--candidate", "after"],
    ] {
        let result = binary()
            .env_remove("CNODES_CONFIG")
            .env("CNODES_ROOT", tmp.path())
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success());
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(
            text.contains("tcp_ms")
                && !text.contains("never-print")
                && !text.contains("private.invalid")
        );
        if args[0] == "compare" {
            assert!(text.contains("common_passed"))
        }
    }
}

#[test]
fn init_generates_valid_settings_copies_mmdb_and_respects_force() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    std::fs::create_dir_all(&root).unwrap();

    let clash_dir = tmp.path().join("clash-verge");
    std::fs::create_dir_all(clash_dir.join("profiles")).unwrap();
    std::fs::write(
        clash_dir.join("clash-verge.yaml"),
        "external-controller: '127.0.0.1:9097'\nsecret: super-secret-xyz\nmixed-port: 7897\n",
    )
    .unwrap();
    std::fs::write(
        clash_dir.join("profiles.yaml"),
        "current: loc1\nitems:\n  - uid: loc1\n    type: local\n    name: Local\n    file: loc1.yaml\n",
    )
    .unwrap();
    std::fs::write(clash_dir.join("profiles/loc1.yaml"), "proxies: []\n").unwrap();

    // 合成最小合法 Country.mmdb（复用 cnodes-core 测试夹具，避免重复维护二进制编码）。
    std::fs::write(
        clash_dir.join("Country.mmdb"),
        cnodes_core::mmdb::testing::minimal_database(),
    )
    .unwrap();

    let fake_exe = tmp.path().join("verge-mihomo.exe");
    std::fs::write(&fake_exe, b"stub").unwrap();
    let custom_cfg = tmp.path().join("out/settings.yaml");

    let first = binary()
        .env("CNODES_ROOT", &root)
        .env_remove("CNODES_CONFIG")
        .args(["--config"])
        .arg(&custom_cfg)
        .args(["init", "--clash-dir"])
        .arg(&clash_dir)
        .args(["--mihomo"])
        .arg(&fake_exe)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&first.stdout);
    let stderr = String::from_utf8_lossy(&first.stderr);
    assert!(first.status.success(), "init 应成功：{stdout}\n{stderr}");
    assert!(
        !stdout.contains("super-secret-xyz") && !stderr.contains("super-secret-xyz"),
        "输出不得泄露明文 secret"
    );
    assert!(custom_cfg.is_file());
    assert!(root.join("coretest/Country.mmdb").is_file());
    assert!(root.join("data/pc-subscription.yaml").is_file());

    let loaded = cnodes_core::config::load(Some(&custom_cfg)).unwrap();
    let token = loaded.get_str("phone.token", "");
    assert_eq!(token.len(), 32);
    assert!(!stdout.contains(&token), "输出不得泄露明文 phone.token");

    let status = binary()
        .env("CNODES_ROOT", &root)
        .args(["--config"])
        .arg(&custom_cfg)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "生成的配置应可被 status --json 加载"
    );

    // 无 --force 再次运行必须拒绝覆盖
    let second = binary()
        .env("CNODES_ROOT", &root)
        .args(["--config"])
        .arg(&custom_cfg)
        .args(["init", "--clash-dir"])
        .arg(&clash_dir)
        .args(["--mihomo"])
        .arg(&fake_exe)
        .output()
        .unwrap();
    assert!(!second.status.success());

    // 带 --force 应生成 .bak 备份并保留原有 phone.token
    // A remote controller may legitimately share a port number with a local temporary core.
    std::fs::write(
        clash_dir.join("clash-verge.yaml"),
        "external-controller: '192.0.2.10:9099'\nsecret: synthetic-secret\n",
    )
    .unwrap();
    let forced = binary()
        .env("CNODES_ROOT", &root)
        .args(["--config"])
        .arg(&custom_cfg)
        .args(["init", "--force", "--clash-dir"])
        .arg(&clash_dir)
        .args(["--mihomo"])
        .arg(&fake_exe)
        .output()
        .unwrap();
    assert!(forced.status.success());
    assert!(custom_cfg.with_file_name("settings.yaml.bak").is_file());
    let reloaded = cnodes_core::config::load(Some(&custom_cfg)).unwrap();
    assert_eq!(reloaded.get_str("phone.token", ""), token);
    assert_eq!(
        reloaded.get_str("clash.controller", ""),
        "http://192.0.2.10:9099"
    );
    assert_eq!(reloaded.get_str("clash.secret", ""), "synthetic-secret");
    assert!(!reloaded.get_str("clash.runtime", "").is_empty());
}

#[test]
fn scan_interface_bypass_leaves_online_tun_untouched_and_injects_interface_name() {
    let _serial = MAINTENANCE_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();

    // 模拟控制探测目标（代表 127.0.0.1 可达的直连探测目标）
    let probe_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let probe_addr = probe_listener.local_addr().unwrap();
    let probe_stop = Arc::new(AtomicBool::new(false));
    let probe_worker = {
        let stop = Arc::clone(&probe_stop);
        let _ = probe_listener.set_nonblocking(true);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match probe_listener.accept() {
                    Ok((stream, _)) => drop(stream),
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        })
    };

    // 模拟 Clash 控制器：记录收到的所有 PATCH /configs（不得被调用关闭 TUN）
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let patch_requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let worker = {
        let server = Arc::clone(&server);
        let patches = Arc::clone(&patch_requests);
        std::thread::spawn(move || {
            while let Ok(mut req) = server.recv() {
                if req.method() == &tiny_http::Method::Get && req.url() == "/configs" {
                    let _ = req.respond(tiny_http::Response::from_string(
                        r#"{"tun":{"enable":true}}"#,
                    ));
                } else {
                    let mut body = String::new();
                    let _ = req.as_reader().read_to_string(&mut body);
                    patches.lock().unwrap().push(body);
                    let _ = req.respond(tiny_http::Response::empty(204));
                }
            }
        })
    };
    let _srv_guard = ServerGuard {
        server: Arc::clone(&server),
        worker: Some(worker),
    };

    // 假 mihomo 可执行脚本：截获 `-f <config>` 指向的临时配置后立即失败退出
    let captured_cfg = root.path().join("captured-temp-core.yaml");
    #[cfg(windows)]
    let fake_exe = {
        let p = root.path().join("stub-mihomo.cmd");
        let script = format!(
            "@echo off\r\n:loop\r\nif \"%~1\"==\"\" goto done\r\nif \"%~1\"==\"-f\" (\r\n  copy /Y \"%~2\" \"{}\" >nul\r\n  exit /b 1\r\n)\r\nshift\r\ngoto loop\r\n:done\r\nexit /b 1\r\n",
            captured_cfg.display()
        );
        std::fs::write(&p, script).unwrap();
        p
    };
    #[cfg(unix)]
    let fake_exe = {
        use std::os::unix::fs::PermissionsExt;
        let p = root.path().join("stub-mihomo.sh");
        let script = format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-f\" ]; then\n    cp \"$2\" \"{}\"\n    exit 1\n  fi\n  shift\ndone\nexit 1\n",
            captured_cfg.display()
        );
        std::fs::write(&p, script).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };

    let conf = root.path().join("settings.yaml");
    std::fs::write(
        &conf,
        format!(
            "schema_version: 2\nclash:\n  exe: {}\n  controller: http://{}\nnetwork:\n  bypass_mode: interface\n  bind_interface: TestPhysicalNic0\n  bind_ip: 127.0.0.1\n  control_min_ms: 0\n  control_target: {}\n",
            fake_exe.display(),
            server.server_addr(),
            probe_addr
        ),
    )
    .unwrap();

    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    // 写入 1 条 UDP 节点，绕过 TCP 阶段直接触发 TempCore 配置构造并调用 fake mihomo -t
    std::fs::write(
        run.join("pool.json"),
        r#"[{"name":"hy2-test","type":"hysteria2","server":"8.8.4.4","port":4433,"password":"p"}]"#,
    )
    .unwrap();

    let output = binary()
        .env("CNODES_ROOT", root.path())
        .args(["--config"])
        .arg(&conf)
        .args(["scan", "--no-sub", "--bypass", "interface", "--run"])
        .arg(&run)
        .output()
        .unwrap();

    probe_stop.store(true, Ordering::Relaxed);
    let _ = probe_worker.join();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let patches = patch_requests.lock().unwrap().clone();
    assert!(
        patches.is_empty(),
        "interface 旁路模式绝不应发送 PATCH /configs 关闭 TUN：{patches:?}\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        captured_cfg.is_file(),
        "假 mihomo 应收到 TempCore 临时配置文件；stdout={stdout}\nstderr={stderr}"
    );
    let yaml_text = std::fs::read_to_string(&captured_cfg).unwrap();
    let has_iface = yaml_text.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == "interface-name: TestPhysicalNic0"
            || trimmed == "interface-name: 'TestPhysicalNic0'"
            || trimmed == "interface-name: \"TestPhysicalNic0\""
    });
    assert!(
        has_iface,
        "临时内核配置必须注入 interface-name：\n{yaml_text}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn interrupt_reaps_core_during_validation_and_startup() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    let _serial = MAINTENANCE_TEST.lock().unwrap_or_else(|e| e.into_inner());
    for phase in ["validate", "start"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let stub = root.join("mihomo-stub");
        std::fs::write(
            &stub,
            r#"#!/bin/sh
if [ "$1" = "-t" ] && [ "$PHASE" = "start" ]; then
    echo 'test is successful'
    exit 0
fi
echo $$ > "$CNODES_ROOT/core.pid"
exec sleep 15
"#,
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let controller = TcpListener::bind("127.0.0.1:0").unwrap();
        let mixed = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = root.join("settings.yaml");
        std::fs::write(&config, format!(
            "schema_version: 2\nclash:\n  exe: '{}'\n  controller: http://{}\nnetwork:\n  bind_interface: lo\n  bind_ip: 127.0.0.1\n  control_target: {}\n  control_min_ms: 0\ntemp_core:\n  port: {}\n  mixed_port: {}\n",
            stub.display(), probe.local_addr().unwrap(), probe.local_addr().unwrap(),
            controller.local_addr().unwrap().port(), mixed.local_addr().unwrap().port()
        )).unwrap();
        std::fs::write(root.join("pool.json"),
            r#"[{"name":"stub","type":"hysteria2","server":"8.8.4.4","port":4433,"password":"test"}]"#,
        ).unwrap();
        drop((controller, mixed));
        let mut guard = ChildGuard(Some(
            binary()
                .env("CNODES_ROOT", root)
                .env("PHASE", phase)
                .arg("--config")
                .arg(config)
                .args(["scan", "--no-sub", "--bypass", "interface", "--run"])
                .arg(root)
                .spawn()
                .unwrap(),
        ));
        let child = guard.0.as_mut().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let pid = loop {
            if let Some(pid) = std::fs::read_to_string(root.join("core.pid"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
            {
                break pid;
            }
            assert!(
                child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "{phase}: 模拟内核未启动"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        // SAFETY: 只向测试持有的 CLI 子进程发送 SIGINT，不向进程组或模拟内核发送。
        assert_eq!(
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) },
            0
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "{phase}: 中断超时");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !Path::new("/proc").join(pid.to_string()).exists(),
            "{phase}: 内核未回收"
        );
    }
}

#[test]
fn scan_auto_bypass_falls_back_to_disable_tun_when_bypass_probe_is_intercepted() {
    let _serial = MAINTENANCE_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();

    // 第一次探测立即完成。Linux 关闭监听会立即返回 ECONNREFUSED，
    // 用零 backlog 留住第一个未 accept 的连接，使第二次连接等待超时。
    let intercept_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let probe_addr = intercept_listener.local_addr().unwrap();
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: 监听套接字在调用期间保持打开，只调整该测试的回环监听队列。
        assert_eq!(
            unsafe { libc::listen(intercept_listener.as_raw_fd(), 0) },
            0
        );
    }

    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let enabled = Arc::new(AtomicBool::new(true));
    let events = Arc::new(Mutex::new(Vec::<bool>::new()));

    let worker = {
        let server = Arc::clone(&server);
        let enabled = Arc::clone(&enabled);
        let events = Arc::clone(&events);
        let mut listener = Some(intercept_listener);
        std::thread::spawn(move || {
            while let Ok(mut req) = server.recv() {
                if req.method() == &tiny_http::Method::Get && req.url() == "/configs" {
                    let on = enabled.load(Ordering::SeqCst);
                    let _ = req.respond(tiny_http::Response::from_string(format!(
                        r#"{{"tun":{{"enable":{on}}}}}"#
                    )));
                } else if req.method() == &tiny_http::Method::Get {
                    let _ = req.respond(tiny_http::Response::from_string(r#"{"rules":[]}"#));
                } else {
                    let mut body = String::new();
                    let _ = req.as_reader().read_to_string(&mut body);
                    let on = body.contains("true");
                    events.lock().unwrap().push(on);
                    enabled.store(on, Ordering::SeqCst);
                    if !on && !cfg!(target_os = "linux") {
                        drop(listener.take());
                    }
                    let _ = req.respond(tiny_http::Response::empty(204));
                }
            }
        })
    };
    let _srv_guard = ServerGuard {
        server: Arc::clone(&server),
        worker: Some(worker),
    };

    let conf = root.path().join("settings.yaml");
    std::fs::write(
        &conf,
        format!(
            "schema_version: 2\nclash:\n  controller: http://{}\nnetwork:\n  bypass_mode: auto\n  bind_interface: TestNicFallback\n  bind_ip: 127.0.0.1\n  control_min_ms: 1500\n  control_target: {}\n",
            server.server_addr(),
            probe_addr
        ),
    )
    .unwrap();

    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("pool.json"), "[]").unwrap();

    let output = binary()
        .env("CNODES_ROOT", root.path())
        .args(["--config"])
        .arg(&conf)
        .args(["scan", "--no-sub", "--bypass", "auto", "--run"])
        .arg(&run)
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "旁路探测受阻时应自动回退并成功完成 scan：\nstdout={stdout}\nstderr={stderr}"
    );
    let seen = events.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![false, true],
        "回退为 disable_tun 后应先后关闭与恢复 TUN：{seen:?}\nstdout={stdout}"
    );
    assert!(
        stdout.contains("关闭 TUN") || stdout.contains("回退"),
        "应记录降级日志：{stdout}"
    );
}

#[test]
fn prune_defaults_to_dry_run_and_apply_protects_pending_state() {
    let _serial = MAINTENANCE_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let cfg_path = root.path().join("config/settings.yaml");
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    // 指向不可达控制器，验证 prune 无需在线 Clash 控制器即可运行。
    std::fs::write(
        &cfg_path,
        "schema_version: 2\nclash:\n  controller: http://127.0.0.1:1\n",
    )
    .unwrap();

    let runs = root.path().join("data/runs");
    let old_failed = runs.join("20260101-0001");
    let last_ok = runs.join("20260101-0002");
    for (dir, status) in [(&old_failed, "failed"), (&last_ok, "success")] {
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        let mut summary = RunSummary::new(&Run { path: dir.clone() }, false);
        summary.status = status.to_string();
        summary.write(&Run { path: dir.clone() }).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }

    let backups = root.path().join("data/backups");
    let b_committed = backups.join("b-committed");
    let b_pending = backups.join("b-pending");
    std::fs::create_dir_all(&b_committed).unwrap();
    std::fs::create_dir_all(&b_pending).unwrap();
    std::fs::write(
        b_committed.join(cnodes_core::transaction::JOURNAL_NAME),
        r#"{"state":"committed"}"#,
    )
    .unwrap();
    std::fs::write(
        b_pending.join(cnodes_core::transaction::JOURNAL_NAME),
        r#"{"state":"pending"}"#,
    )
    .unwrap();

    // 默认 dry-run 不删除任何目录。
    let dry = binary()
        .env("CNODES_ROOT", root.path())
        .args([
            "prune",
            "--keep-runs",
            "0",
            "--keep-backups",
            "0",
            "--min-age-mins",
            "0",
        ])
        .output()
        .unwrap();
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(dry.status.success(), "dry-run 应成功：{dry_out}");
    assert!(dry_out.contains("预览（未删除）"), "{dry_out}");
    assert!(dry_out.contains("附加 --apply 执行"), "{dry_out}");
    assert!(old_failed.exists() && b_committed.exists());

    // --apply 仅删除过期失败运行与已提交备份，保护最近成功运行与 pending 备份。
    let applied = binary()
        .env("CNODES_ROOT", root.path())
        .args([
            "prune",
            "--apply",
            "--keep-runs",
            "0",
            "--keep-backups",
            "0",
            "--min-age-mins",
            "0",
        ])
        .output()
        .unwrap();
    let applied_out = String::from_utf8_lossy(&applied.stdout);
    assert!(applied.status.success(), "--apply 应成功：{applied_out}");
    assert!(applied_out.contains("已清理"), "{applied_out}");
    assert!(!old_failed.exists());
    assert!(last_ok.exists());
    assert!(!b_committed.exists());
    assert!(b_pending.exists());
}

#[test]
fn status_reports_sanitized_daemon_snapshot_in_text_and_json() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config/settings.yaml");
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::write(
        &cfg_path,
        "schema_version: 2\nclash:\n  controller: http://127.0.0.1:1\nphone:\n  port: 2\n",
    )
    .unwrap();
    let ops_dir = tmp.path().join("data/ops");
    std::fs::create_dir_all(&ops_dir).unwrap();
    // 使用大 PID 模拟已异常退出（未写 state=stopped）的守护快照。
    std::fs::write(
        ops_dir.join("daemon-status.json"),
        r#"{
            "state": "sleeping",
            "pid": 999999999,
            "schedule": "every 6h",
            "runs_completed": 4,
            "runs_failed": 1,
            "last_status": "error",
            "last_run_at": "2026-12-24T00:00:00Z",
            "next_run_at": "2026-12-24T06:00:00Z",
            "sub_url": "http://127.0.0.1:59192/TOPSECRET/shadowrocket-sub.txt",
            "last_error": "TOPSECRET_ERR"
        }"#,
    )
    .unwrap();

    let text = binary()
        .env("CNODES_ROOT", tmp.path())
        .env_remove("CNODES_CONFIG")
        .args(["status"])
        .output()
        .unwrap();
    assert!(text.status.success());
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("守护进程：state=sleeping"), "{stdout}");
    assert!(stdout.contains("最近=error"), "{stdout}");
    assert!(stdout.contains("快照陈旧"), "{stdout}");
    assert!(!stdout.contains("TOPSECRET"), "{stdout}");

    let json_out = binary()
        .env("CNODES_ROOT", tmp.path())
        .env_remove("CNODES_CONFIG")
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(json_out.status.success());
    let raw = String::from_utf8(json_out.stdout).unwrap();
    assert!(!raw.contains("TOPSECRET"), "{raw}");
    assert!(raw.contains(r#""state":"sleeping""#), "{raw}");
    assert!(raw.contains(r#""last_status":"error""#), "{raw}");
    assert!(raw.contains(r#""alive":false"#), "{raw}");
    assert!(!raw.contains("sub_url"), "{raw}");
    assert!(!raw.contains("last_error"), "{raw}");
}
