//! Read-only legacy retirement and rollback rehearsal.

use std::path::Path;

use serde_json::{json, Value};

use crate::{types::Config, util};

fn pending_in_backups(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let journal = path.join("apply-journal.json");
        if journal.is_file() {
            if let Ok(doc) = util::read_json(&journal, Value::Null) {
                let state = doc.get("state").and_then(Value::as_str).unwrap_or("");
                if state != "committed" && state != "restored" {
                    found.push(path.display().to_string());
                }
            } else {
                found.push(path.display().to_string());
            }
        }
        if path.join("backups").is_dir() {
            found.extend(pending_in_backups(&path.join("backups")));
        }
    }
    found
}

pub fn inspect_legacy_retirement(root: &Path, cfg: &Config) -> Value {
    let data = cfg
        .path("paths.data", Some("data"))
        .unwrap_or_else(|_| root.join("data"));
    let mut reasons = Vec::new();
    let tun_pending = data.join("tun-recovery.json").is_file();
    if tun_pending {
        reasons.push("存在未清除的 tun-recovery.json".to_string());
    }
    let mut pending_backups = pending_in_backups(&data.join("backups"));
    if let Ok(extra) = cfg.path("paths.backup", None) {
        if !extra.as_os_str().is_empty() {
            pending_backups.extend(pending_in_backups(&extra));
        }
    }
    if !pending_backups.is_empty() {
        reasons.push("存在未完结或状态异常的电脑下发事务".to_string());
    }
    let task_prefix = cfg.get_str("ops.task_prefix", "cnodes");
    json!({
        "root": root.display().to_string(),
        "safe_to_retire": reasons.is_empty(),
        "tun_recovery_pending": tun_pending,
        "pending_transaction_dirs_count": pending_backups.len(),
        "scheduled_tasks_to_review": [format!("{task_prefix}-maintain"), format!("{task_prefix}-serve")],
        "checks": [
            "导出计划任务定义并禁用自动触发",
            "确认旧版守护与订阅进程已退出",
            "核对所有备份目录中的 apply-journal.json 为 committed 或 restored",
            "确认工作站 TUN 状态与旧版 tunn-recovery.json 一致"
        ],
        "rollback_steps": [
            "停止新版守护并恢复新版未完成事务",
            "核对控制器与订阅文件状态",
            "重新启用原任务定义（若原配置为匿名，须用已迁移令牌的 1.x 服务）"
        ],
        "reasons": reasons,
    })
}
