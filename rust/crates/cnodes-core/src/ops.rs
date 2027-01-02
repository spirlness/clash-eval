//! 无人值守运维：维护运行摘要与健康检查。

#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::list_runs;
use crate::types::{Config, Run};
use crate::util::write_json;

pub const SUMMARY_FILE: &str = "summary.json";
const VERSION: u32 = 1;
fn first_attempt() -> u32 {
    1
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SummaryCounts {
    pub fetched_ok: usize,
    pub fetched_fail: usize,
    pub fetch_skipped: usize,
    pub fetched_bytes: u64,
    pub pool_new: usize,
    pub pool_union: usize,
    pub scanned: usize,
    pub verified: usize,
    pub https_ok: usize,
    pub phone_nodes: usize,
    pub online_nodes: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageRecord {
    #[serde(default = "first_attempt")]
    pub attempt: u32,
    pub name: String,
    pub status: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 每次 `maintain` 的最终结果；只记录计数、阶段和错误，不含节点凭据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    #[serde(default = "first_attempt")]
    pub attempt: u32,
    #[serde(default)]
    pub attempt_ms: u64,
    #[serde(default)]
    pub work_ms: u64,
    #[serde(skip)]
    clock: Option<Instant>,
    #[serde(skip)]
    prior_ms: u64,
    pub version: u32,
    pub run: String,
    pub status: String,
    pub apply: bool,
    pub pc_applied: bool,
    #[serde(default)]
    pub phone_published: Option<bool>,
    #[serde(default)]
    pub preview: bool,
    #[serde(default)]
    pub mode: Option<crate::pipeline::Mode>,
    #[serde(default)]
    pub current_stage: Option<String>,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub stages: Vec<StageRecord>,
    #[serde(default)]
    pub counts: SummaryCounts,
}

impl RunSummary {
    pub fn new(run: &Run, apply: bool) -> Self {
        Self {
            version: VERSION,
            attempt: 1,
            attempt_ms: 0,
            work_ms: 0,
            clock: Some(Instant::now()),
            prior_ms: 0,
            run: run.name(),
            status: "running".to_string(),
            apply,
            pc_applied: false,
            phone_published: None,
            preview: false,
            mode: None,
            current_stage: None,
            started_at: crate::util::now_rfc3339(),
            finished_at: None,
            duration_ms: 0,
            failed_stage: None,
            error: None,
            stages: Vec::new(),
            counts: SummaryCounts::default(),
        }
    }

    /// 续跑继承前序工作时间，排除两次执行之间的等待。
    pub(crate) fn resume_after(&mut self, previous: &Self) {
        self.attempt = previous.attempt.saturating_add(1);
        // For an interrupted or legacy run only completed stages are known.
        let known = previous
            .stages
            .iter()
            .filter(|s| s.attempt == previous.attempt)
            .fold(0u64, |a, s| a.saturating_add(s.duration_ms));
        self.prior_ms = previous
            .work_ms
            .saturating_sub(previous.attempt_ms)
            .saturating_add(previous.attempt_ms.max(known));
        self.work_ms = self.prior_ms;
    }
    pub fn stage<T>(
        &mut self,
        run: &Run,
        name: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.current_stage = Some(name.to_owned());
        self.write(run)?;
        let started = Instant::now();
        match action() {
            Ok(value) => {
                self.stages.push(StageRecord {
                    attempt: self.attempt,
                    name: name.to_string(),
                    status: "success".to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: None,
                });
                self.current_stage = None;
                if name == "phone" {
                    self.phone_published = Some(!self.preview);
                }
                if name == "pc" {
                    self.pc_applied = self.apply;
                }
                self.write(run)?;
                Ok(value)
            }
            Err(err) => {
                self.stages.push(StageRecord {
                    attempt: self.attempt,
                    name: name.to_string(),
                    status: "failed".to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(format!("{err:#}")),
                });
                self.failed_stage = Some(name.to_string());
                self.finish(run, "failed", Some(format!("{err:#}")), false);
                Err(err)
            }
        }
    }

    pub fn succeed(&mut self, cfg: &Config, run: &Run, pc_applied: bool) {
        self.finish(run, "success", None, pc_applied);
        self.counts.online_nodes = if pc_applied { online_nodes(cfg) } else { None };
    }

    pub fn finish(&mut self, _run: &Run, status: &str, error: Option<String>, pc_applied: bool) {
        self.current_stage = None;
        self.status = status.to_string();
        self.error = error;
        self.pc_applied |= pc_applied;
        self.finished_at = Some(crate::util::now_rfc3339());
        self.duration_ms = elapsed_since(&self.started_at);
        if let Some(clock) = self.clock {
            self.attempt_ms = clock.elapsed().as_millis() as u64;
            self.work_ms = self.prior_ms.saturating_add(self.attempt_ms);
        }
        // 已完成阶段的计数由流水线直接维护。异常收尾不读取可能不完整的中间产物。
    }

    pub fn write(&self, run: &Run) -> Result<()> {
        write_json(&run.file(SUMMARY_FILE), &serde_json::to_value(self)?)?;
        Ok(())
    }

    pub fn is_success(&self) -> bool {
        self.status == "success"
    }

    pub fn age(&self) -> Option<Duration> {
        let finished = self.finished_at.as_deref()?;
        let ts: jiff::Timestamp = finished.parse().ok()?;
        let delta = jiff::Timestamp::now().duration_since(ts);
        if delta.is_negative() {
            return None;
        }
        Duration::try_from(delta).ok()
    }
}

pub fn summary_path(run: &Run) -> PathBuf {
    run.file(SUMMARY_FILE)
}

pub fn read_summary(run: &Run) -> Result<Option<RunSummary>> {
    let path = summary_path(run);
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("读取运行摘要失败：{}", path.display()))?;
    let summary = serde_json::from_str(&text)
        .with_context(|| format!("解析运行摘要失败：{}", path.display()))?;
    Ok(Some(summary))
}

mod health;
pub use health::{health, HealthReport};
mod prune;
pub use prune::{prune, PruneArgs, PruneCategory, PruneReport};

fn elapsed_since(started_at: &str) -> u64 {
    let Ok(ts) = started_at.parse::<jiff::Timestamp>() else {
        return 0;
    };
    let delta = jiff::Timestamp::now().duration_since(ts);
    if delta.is_negative() {
        return 0;
    }
    Duration::try_from(delta)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn online_nodes(cfg: &Config) -> Option<usize> {
    let path = cfg.path("clash.subscription", None).ok()?;
    let data = crate::util::load_yaml(&path).ok()?;
    data.get("proxies").and_then(Value::as_array).map(Vec::len)
}

/// 每个手动命令独立写入，避免覆盖无人值守维护的健康状态。
pub fn manual_stage(run: &Run, name: &str, action: impl FnOnce() -> Result<()>) -> Result<()> {
    let path = run.file(&format!("stage-{name}.json"));
    let mut record = StageRecord {
        attempt: 1,
        name: name.to_owned(),
        status: "running".into(),
        duration_ms: 0,
        error: None,
    };
    write_json(&path, &record)?;
    let start = Instant::now();
    let result = action();
    record.status = if result.is_ok() { "success" } else { "failed" }.into();
    record.duration_ms = start.elapsed().as_millis() as u64;
    let saved = write_json(&path, &record);
    if !summary_path(run).exists() {
        crate::metrics::persist(run);
    }
    result?;
    saved.map(drop)
}
pub fn manual_records(run: &Run) -> Vec<StageRecord> {
    [
        "fetch",
        "pool",
        "geo",
        "scan",
        "verify",
        "build-phone",
        "build-pc",
    ]
    .iter()
    .filter_map(|name| {
        let bytes = std::fs::read(run.file(&format!("stage-{name}.json"))).ok()?;
        serde_json::from_slice(&bytes).ok()
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;

    fn test_config(root: &Path) -> Config {
        Config {
            data: crate::config::defaults(),
            source: None,
            root: root.to_path_buf(),
        }
    }

    fn run_named(cfg: &Config, name: &str) -> Run {
        let run = Run {
            path: cfg.root.join("data").join("runs").join(name),
        };
        std::fs::create_dir_all(run.logs()).unwrap();
        run
    }

    fn summarize(run: &Run, status: &str, age_hours: i64, pc_applied: bool) -> RunSummary {
        let mut summary = RunSummary::new(run, pc_applied);
        summary.status = status.to_string();
        summary.pc_applied = pc_applied;
        summary.finished_at = Some(crate::util::rfc3339_local(
            &jiff::ZonedDateTime::now()
                .checked_sub(jiff::SignedDuration::from_hours(age_hours))
                .unwrap(),
        ));
        if status == "failed" {
            summary.failed_stage = Some("verify".to_string());
            summary.error = Some("test failure".to_string());
        }
        summary.write(run).unwrap();
        summary
    }

    #[test]
    fn stage_failure_records_stage_and_final_state() {
        let tmp = tempfile::tempdir().unwrap();
        let run = Run {
            path: tmp.path().to_path_buf(),
        };
        let mut summary = RunSummary::new(&run, false);
        let err = summary
            .stage(&run, "scan", || -> Result<()> { bail!("scan boom") })
            .expect_err("阶段应返回错误");
        assert!(err.to_string().contains("scan boom"));
        assert_eq!(summary.status, "failed");
        assert_eq!(summary.failed_stage.as_deref(), Some("scan"));
        assert_eq!(summary.stages.len(), 1);
        assert_eq!(summary.stages[0].status, "failed");
        assert!(summary.finished_at.is_some());
    }

    #[test]
    fn summary_written_by_removed_subs_check_stage_still_loads() {
        let json = r#"{
            "version": 1,
            "run": "20260101-1200",
            "status": "success",
            "apply": false,
            "pc_applied": false,
            "started_at": "2026-01-01T12:00:00+08:00",
            "duration_ms": 1,
            "stages": [],
            "counts": {
                "fetched_ok": 1,
                "fetched_fail": 0,
                "fetched_bytes": 10,
                "pool_new": 1,
                "pool_union": 2,
                "subs_check_nodes": 3,
                "scanned": 1,
                "verified": 1,
                "https_ok": 1,
                "phone_nodes": 1
            }
        }"#;
        let summary: RunSummary = serde_json::from_str(json).expect("旧摘要应能反序列化");
        assert_eq!(summary.counts.pool_union, 2);
    }

    #[test]
    fn fresh_applied_summary_is_healthy() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        let run = run_named(&cfg, "20260101-1200");
        summarize(&run, "success", 1, true);

        let report = health(&cfg, true).unwrap();
        assert!(report.healthy(), "{:?}", report.alerts);
        assert_eq!(report.last_success.unwrap().0, "20260101-1200");
    }

    #[test]
    fn failed_latest_and_stale_success_raise_alerts() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = test_config(tmp.path());
        cfg.data["ops"]["max_age_hours"] = serde_json::json!(1);
        let old = run_named(&cfg, "20260101-1200");
        summarize(&old, "success", 2, true);
        let latest = run_named(&cfg, "20260102-1200");
        summarize(&latest, "failed", 0, false);

        let report = health(&cfg, true).unwrap();
        assert!(!report.healthy());
        let alerts = report.alerts.join("\n");
        assert!(alerts.contains("最近一次维护失败"), "{alerts}");
        assert!(alerts.contains("最近成功维护已"), "{alerts}");
        assert_eq!(report.latest.unwrap().0, "20260102-1200");
        assert_eq!(report.last_success.unwrap().0, "20260101-1200");
    }

    #[test]
    fn phone_only_success_is_healthy() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        let run = run_named(&cfg, "20260101-1200");
        summarize(&run, "success", 1, false);

        let report = health(&cfg, true).unwrap();
        assert!(report.healthy(), "{:?}", report.alerts);
        assert!(!report.last_success.unwrap().1.pc_applied);
    }

    #[test]
    fn service_down_raises_alert() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        let run = run_named(&cfg, "20260101-1200");
        summarize(&run, "success", 1, false);

        let report = health(&cfg, false).unwrap();
        let alerts = report.alerts.join("\n");
        assert!(alerts.contains("手机订阅服务未监听"), "{alerts}");
    }

    #[test]
    fn interrupted_maintain_without_summary_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        let success = run_named(&cfg, "20260101-1200");
        summarize(&success, "success", 1, true);
        let interrupted = run_named(&cfg, "20260102-1200");
        std::fs::write(interrupted.log_path("maintain"), b"started").unwrap();

        let report = health(&cfg, true).unwrap();
        assert!(
            report
                .alerts
                .iter()
                .any(|alert| alert.contains("没有完成摘要")),
            "{:?}",
            report.alerts
        );
    }

    #[test]
    fn legacy_attempts_do_not_count_resume_idle_time() {
        let root = tempfile::tempdir().unwrap();
        let run = run_named(&test_config(root.path()), "retry");
        let mut prior = RunSummary::new(&run, false);
        prior.duration_ms = 3600000;
        prior.stages.push(
            serde_json::from_value(serde_json::json!({
                "name":"verify","status":"failed","duration_ms":500
            }))
            .unwrap(),
        );
        let mut next = RunSummary::new(&run, false);
        next.resume_after(&prior);
        assert_eq!((next.attempt, next.work_ms), (2, 500));
    }
    #[test]
    fn no_success_summary_is_an_alert() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        let report = health(&cfg, true).unwrap();
        assert!(report.last_success.is_none());
        assert!(
            report
                .alerts
                .iter()
                .any(|alert| alert.contains("没有成功的维护摘要")),
            "{:?}",
            report.alerts
        );
    }
}
