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
            "clash:\n  controller: http://{}\nnetwork:\n  control_min_ms: 0\n  control_target: 127.0.0.1:1\n",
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

    let competing = command()
        .args(["build-pc", "--run"])
        .arg(&run)
        .output()
        .unwrap();
    resume_tx.send(()).unwrap();
    assert!(!competing.status.success());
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
            "clash:\n  controller: http://{}\nnetwork:\n  control_min_ms: 1500\n  control_target: {}\n",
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
fn status_check_passes_for_fresh_applied_summary_and_serving_port() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听临时端口");
    let port = listener.local_addr().unwrap().port();
    let settings = tmp.path().join("config").join("settings.yaml");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        &settings,
        format!("clash:\n  controller: http://127.0.0.1:1\nops:\n  max_age_hours: 30\nphone:\n  port: {port}\n"),
    )
    .unwrap();

    let run = Run {
        path: tmp.path().join("data").join("runs").join("20260101-0000"),
    };
    std::fs::create_dir_all(run.logs()).unwrap();
    let mut summary = RunSummary::new(&run, true);
    summary.succeed(
        &cnodes_core::types::Config {
            data: cnodes_core::config::defaults(),
            source: None,
            root: tmp.path().to_path_buf(),
        },
        &run,
        true,
    );
    summary.write(&run).expect("写入摘要");

    let output = binary()
        .env("CNODES_ROOT", tmp.path())
        .args(["status", "--check"])
        .output()
        .expect("启动 cnodes");
    assert!(
        output.status.success(),
        "status --check 应成功：stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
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
        "verify:\n  workers: 7",
        "temp_core:\n  mixed_port: 9099",
        "network:\n  fetch_proxy_first: 'false'",
        "scan:\n  tcp_workers: -1",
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
        "clash:\n  controller: http://127.0.0.1:1\nphone:\n  port: 2\n",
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
