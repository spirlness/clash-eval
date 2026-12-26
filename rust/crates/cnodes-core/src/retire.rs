//! Read-only legacy retirement and rollback rehearsal.

use std::path::Path;

use serde_json::{json, Value};

use crate::{types::Config, util};

fn inspect(cfg: &Config) -> anyhow::Result<(bool, Vec<String>)> {
    let tun = cfg
        .path("paths.data", Some("data"))?
        .join("tun-recovery.json")
        .try_exists()?;
    let mut pending = Vec::new();
    for parent in crate::build_pc::backup_parents(cfg)? {
        if !parent.try_exists()? {
            continue;
        }
        for entry in std::fs::read_dir(parent)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            anyhow::ensure!(!ty.is_symlink(), "备份目录含链接");
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                anyhow::ensure!(
                    entry.metadata()?.file_attributes() & 0x400 == 0,
                    "备份目录含重解析点"
                );
            }
            if !ty.is_dir() {
                continue;
            }
            let journal = entry.path().join(crate::transaction::JOURNAL_NAME);
            if journal.try_exists()?
                && !matches!(
                    util::read_json(&journal, Value::Null)?["state"].as_str(),
                    Some("committed" | "restored")
                )
            {
                pending.push(entry.path().display().to_string());
            }
        }
    }
    Ok((tun, pending))
}

pub fn inspect_legacy_retirement(root: &Path, cfg: &Config) -> Value {
    let mut cfg = cfg.clone();
    cfg.root = root.into();
    let mut reasons = Vec::new();
    let (tun_pending, pending_backups) = match inspect(&cfg) {
        Ok(v) => v,
        Err(e) => {
            reasons.push(format!("无法核实恢复状态：{e}"));
            (false, Vec::new())
        }
    };
    if !root.is_dir() {
        reasons.push("旧版根目录不存在或不可读".into());
    }
    if tun_pending {
        reasons.push("存在未清除的 tun-recovery.json".to_string());
    }
    if !pending_backups.is_empty() {
        reasons.push("存在未完结或状态异常的电脑下发事务".to_string());
    }
    let task_prefix = cfg.get_str("ops.task_prefix", "cnodes");
    json!({
        "root": root.display().to_string(),
        "safe_to_retire": reasons.is_empty(),
        "tun_recovery_pending": tun_pending,
        "pending_transaction_dirs":pending_backups,"pending_transaction_dirs_count": pending_backups.len(),
        "scheduled_tasks_to_review": [format!("{task_prefix}-maintain"), format!("{task_prefix}-serve")],
        "checks": [
            "导出计划任务定义并禁用自动触发",
            "确认旧版守护与订阅进程已退出",
            "核对所有备份目录中的 apply-journal.json 为 committed 或 restored",
            "确认工作站 TUN 状态与旧版 tun-recovery.json 一致"
        ],
        "rollback_steps": [
            "停止新版守护并恢复新版未完成事务",
            "核对控制器与订阅文件状态",
            "重新启用原任务定义（若原配置为匿名，须用已迁移令牌的 1.x 服务）"
        ],
        "reasons": reasons,
    })
}
