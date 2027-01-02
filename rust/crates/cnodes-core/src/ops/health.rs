use super::*;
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
    match crate::build_pc::pending_state(cfg)? {
        crate::build_pc::PendingApplyState::Clean => {}
        crate::build_pc::PendingApplyState::Pending(n) => {
            report.alerts.push(format!(
                "存在 {n} 笔待恢复电脑下发事务（请先停止调度/守护并执行 cnodes recover）"
            ));
        }
        crate::build_pc::PendingApplyState::Corrupted(_) => {
            report.alerts.push(
                "存在损坏的待恢复电脑下发事务清单（请勿删除备份目录，停止调度并按 docs/RUNBOOK.md 人工核查）"
                    .to_owned(),
            );
        }
    }
    if cfg
        .path("paths.data", None)?
        .join("tun-recovery.json")
        .try_exists()?
    {
        report
            .alerts
            .push("存在待恢复 TUN 状态（请确认 Clash 客户端运行后执行 cnodes recover）".to_owned());
    }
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
        if summary.preview {
            continue;
        }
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
        if latest.status == "running" {
            report.alerts.push(format!(
                "维护进行中或中断，阶段 {}",
                latest.current_stage.as_deref().unwrap_or("切换中")
            ));
        }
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
