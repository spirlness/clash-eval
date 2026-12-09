//! CLI 无人值守闭环测试：失败摘要与 `status --check`。
//!
//! 只使用临时根目录与 127.0.0.1 临时端口；不读真实 settings、不跑网络流水线。

use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

use cnodes_core::ops::{self, RunSummary};
use cnodes_core::types::Run;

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
fn status_check_passes_for_fresh_applied_summary_and_serving_port() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听临时端口");
    let port = listener.local_addr().unwrap().port();
    let settings = tmp.path().join("config").join("settings.yaml");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        &settings,
        format!("ops:\n  max_age_hours: 30\nphone:\n  port: {port}\n"),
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
