//! 无人值守运维：维护运行摘要与健康检查。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::list_runs;
use crate::types::{Config, Run};
use crate::util::{read_json, write_json};

pub const SUMMARY_FILE: &str = "summary.json";
const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SummaryCounts {
    pub fetched_ok: usize,
    pub fetched_fail: usize,
    pub fetched_bytes: u64,
    pub pool_new: usize,
    pub pool_union: usize,
    pub subs_check_nodes: usize,
    pub scanned: usize,
    pub verified: usize,
    pub https_ok: usize,
    pub phone_nodes: usize,
    pub online_nodes: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageRecord {
    pub name: String,
    pub status: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 每次 `maintain` 的最终结果；只记录计数、阶段和错误，不含节点凭据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    pub version: u32,
    pub run: String,
    pub status: String,
    pub apply: bool,
    pub pc_applied: bool,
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
            run: run.name(),
            status: "running".to_string(),
            apply,
            pc_applied: false,
            started_at: Local::now().to_rfc3339(),
            finished_at: None,
            duration_ms: 0,
            failed_stage: None,
            error: None,
            stages: Vec::new(),
            counts: SummaryCounts::default(),
        }
    }

    /// 执行一个阶段并记录成功/失败；失败摘要由调用方统一落盘。
    pub fn stage<T>(
        &mut self,
        run: &Run,
        name: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let started = Instant::now();
        match action() {
            Ok(value) => {
                self.stages.push(StageRecord {
                    name: name.to_string(),
                    status: "success".to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: None,
                });
                Ok(value)
            }
            Err(err) => {
                self.stages.push(StageRecord {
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

    /// 执行一个可选阶段：失败只记为 warning，不改变整体 success/failed。
    ///
    /// 用于 subs-check 这类「有更好、没有也能继续」的候选增强阶段。
    pub fn stage_best_effort<T>(
        &mut self,
        run: &Run,
        name: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Option<T> {
        let started = Instant::now();
        match action() {
            Ok(value) => {
                self.stages.push(StageRecord {
                    name: name.to_string(),
                    status: "success".to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: None,
                });
                Some(value)
            }
            Err(err) => {
                let error = format!("{err:#}");
                self.stages.push(StageRecord {
                    name: name.to_string(),
                    status: "warning".to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(error.clone()),
                });
                crate::util::log(format!(
                    "!! 可选阶段 {name} 失败（运行 {}，继续）：{error}",
                    run.name()
                ));
                None
            }
        }
    }

    pub fn succeed(&mut self, cfg: &Config, run: &Run, pc_applied: bool) {
        self.finish(run, "success", None, pc_applied);
        self.counts.online_nodes = if pc_applied { online_nodes(cfg) } else { None };
    }

    pub fn finish(&mut self, run: &Run, status: &str, error: Option<String>, pc_applied: bool) {
        self.status = status.to_string();
        self.error = error;
        self.pc_applied = pc_applied;
        self.finished_at = Some(Local::now().to_rfc3339());
        self.duration_ms = elapsed_since(&self.started_at);
        self.counts.pool_new = number(&run.file("pool-stats.json"), "new");
        self.counts.pool_union = number(&run.file("pool-stats.json"), "union");
        self.counts.scanned = array_len(&run.file("scan.json"));
        self.counts.verified = array_len(&run.file("verified.json"));
        self.counts.https_ok = read_json(&run.file("verified.json"), Value::Null)
            .ok()
            .and_then(|value| value.as_array().map(|items| items.to_vec()))
            .map(|items| {
                items
                    .iter()
                    .filter(|node| node.get("_https_ok").and_then(Value::as_bool) == Some(true))
                    .count()
            })
            .unwrap_or(0);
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
        let finished = DateTime::parse_from_rfc3339(finished).ok()?;
        Local::now()
            .signed_duration_since(finished.with_timezone(&Local))
            .to_std()
            .ok()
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

#[derive(Debug, Default)]
pub struct HealthReport {
    pub latest: Option<(String, RunSummary)>,
    pub last_success: Option<(String, RunSummary)>,
    pub alerts: Vec<String>,
}

impl HealthReport {
    pub fn healthy(&self) -> bool {
        self.alerts.is_empty()
    }
}

/// 只读健康判定；端口监听状态由调用方探测后传入，便于离线测试。
pub fn health(cfg: &Config, phone_listening: bool) -> Result<HealthReport> {
    let runs = list_runs(cfg);
    let mut report = HealthReport::default();
    let mut newer_without_summary = Vec::new();
    for run in &runs {
        let summary = match read_summary(run) {
            Ok(Some(summary)) => summary,
            Ok(None) => {
                if run.log_path("maintain").exists() {
                    newer_without_summary.push(run.name());
                }
                continue;
            }
            Err(err) => {
                report
                    .alerts
                    .push(format!("运行 {} 摘要损坏：{err:#}", run.name()));
                continue;
            }
        };
        if report.latest.is_none() {
            report.latest = Some((run.name(), summary.clone()));
        }
        if summary.is_success() {
            report.last_success = Some((run.name(), summary));
            break;
        }
    }

    let max_age = cfg.get_i64("ops.max_age_hours", 30).max(1) as u64;
    match report.last_success.as_ref() {
        None => report
            .alerts
            .push("没有成功的维护摘要，无法确认流水线近期运行".to_string()),
        Some((_, summary)) => {
            if let Some(age) = summary.age() {
                if age > Duration::from_secs(max_age * 3600) {
                    report.alerts.push(format!(
                        "最近成功维护已 {} 小时（上限 {} 小时）",
                        age.as_secs() / 3600,
                        max_age
                    ));
                }
            } else {
                report
                    .alerts
                    .push("最近成功维护摘要缺少可解析的完成时间".to_string());
            }
        }
    }
    if let Some((_, latest)) = report.latest.as_ref() {
        if latest.status == "failed" {
            report.alerts.push(format!(
                "最近一次维护失败于 {}：{}",
                latest.failed_stage.as_deref().unwrap_or("未知阶段"),
                latest.error.as_deref().unwrap_or("无错误信息")
            ));
        }
    }
    if let Some(name) = newer_without_summary.first() {
        report.alerts.push(format!(
            "运行 {name} 有 maintain 日志但没有完成摘要（可能被中断）"
        ));
    }
    if !phone_listening {
        let port = cfg.get_i64("phone.port", 59192);
        report.alerts.push(format!(
            "手机订阅服务未监听端口 {port}（可安装 serve 计划任务）"
        ));
    }
    Ok(report)
}

fn elapsed_since(started_at: &str) -> u64 {
    DateTime::parse_from_rfc3339(started_at)
        .ok()
        .and_then(|started| {
            Local::now()
                .signed_duration_since(started.with_timezone(&Local))
                .to_std()
                .ok()
        })
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn number(path: &Path, key: &str) -> usize {
    read_json(path, Value::Null)
        .ok()
        .and_then(|value| value.get(key).and_then(Value::as_u64))
        .unwrap_or(0) as usize
}

fn array_len(path: &Path) -> usize {
    read_json(path, Value::Null)
        .ok()
        .and_then(|value| value.as_array().map(Vec::len))
        .unwrap_or(0)
}

fn online_nodes(cfg: &Config) -> Option<usize> {
    let path = cfg.path("clash.subscription", None).ok()?;
    let data = crate::util::load_yaml(&path).ok()?;
    data.get("proxies").and_then(Value::as_array).map(Vec::len)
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
        summary.finished_at =
            Some((Local::now() - chrono::Duration::hours(age_hours)).to_rfc3339());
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
    fn best_effort_stage_warns_without_failing_summary() {
        let tmp = tempfile::tempdir().unwrap();
        let run = Run {
            path: tmp.path().to_path_buf(),
        };
        let mut summary = RunSummary::new(&run, false);
        let value = summary.stage_best_effort(&run, "subs_check", || -> Result<usize> {
            bail!("subs-check boom")
        });
        assert!(value.is_none());
        assert_eq!(summary.status, "running");
        assert!(summary.failed_stage.is_none());
        assert_eq!(summary.stages.len(), 1);
        assert_eq!(summary.stages[0].status, "warning");
        assert!(summary.stages[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("subs-check boom"));
    }

    #[test]
    fn old_summary_without_new_counts_still_loads() {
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
                "scanned": 1,
                "verified": 1,
                "https_ok": 1,
                "phone_nodes": 1
            }
        }"#;
        let summary: RunSummary = serde_json::from_str(json).expect("旧摘要应能反序列化");
        assert_eq!(summary.counts.subs_check_nodes, 0);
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
