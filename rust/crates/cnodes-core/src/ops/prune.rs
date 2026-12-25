use super::*;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use crate::transaction::JOURNAL_NAME;
use crate::util::read_json;

/// 磁盘保留与清理参数；默认仅预览（`apply = false`），不删除任何文件。
#[derive(Debug, Clone)]
pub struct PruneArgs {
    pub keep_runs: usize,
    pub keep_generations: usize,
    pub keep_backups: usize,
    pub apply: bool,
    pub min_age_secs: u64,
}

impl Default for PruneArgs {
    fn default() -> Self {
        Self {
            keep_runs: 20,
            keep_generations: 5,
            keep_backups: 20,
            apply: false,
            min_age_secs: 600,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct PruneCategory {
    pub kept: usize,
    pub protected: usize,
    pub candidates: Vec<PathBuf>,
    pub removed: usize,
    pub bytes: u64,
}

#[derive(Debug, Default, Clone)]
pub struct PruneReport {
    pub applied: bool,
    pub runs: PruneCategory,
    pub generations: PruneCategory,
    pub backups: PruneCategory,
}

impl PruneReport {
    pub fn total_candidates(&self) -> usize {
        self.runs.candidates.len()
            + self.generations.candidates.len()
            + self.backups.candidates.len()
    }

    pub fn total_bytes(&self) -> u64 {
        self.runs.bytes + self.generations.bytes + self.backups.bytes
    }
}

/// 跨平台安全清理旧运行目录、手机发布旧版本及已提交的电脑下发备份。
///
/// 全程不跟随符号链接；对活动版本、最近成功维护、未完成/损坏的检查点、
/// 非 `committed` 事务备份以及过新目录一律 fail-closed 保留。
pub fn prune(cfg: &Config, args: &PruneArgs) -> Result<PruneReport> {
    let now = SystemTime::now();
    let mut report = PruneReport {
        applied: args.apply,
        runs: prune_runs(cfg, args, now)?,
        generations: prune_generations(cfg, args, now)?,
        backups: prune_backups(cfg, args, now)?,
    };
    if args.apply {
        for cat in [
            &mut report.runs,
            &mut report.generations,
            &mut report.backups,
        ] {
            for path in &cat.candidates {
                fs::remove_dir_all(path)
                    .with_context(|| format!("删除过期目录失败：{}", path.display()))?;
                cat.removed += 1;
            }
        }
    }
    Ok(report)
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn is_old_enough(mtime: Option<SystemTime>, now: SystemTime, min_age_secs: u64) -> bool {
    let Some(modified) = mtime else {
        return false;
    };
    let Ok(age) = now.duration_since(modified) else {
        return false;
    };
    age.as_secs() >= min_age_secs
}

fn path_mtime(path: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(path).ok()?.modified().ok()
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            total = total.saturating_add(dir_size(&entry.path()));
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn has_uncommitted_backup(backup_root: &Path) -> bool {
    if !backup_root.exists() {
        return false;
    }
    let Ok(entries) = fs::read_dir(backup_root) else {
        return true;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return true;
        };
        if meta.file_type().is_symlink() {
            return true;
        }
        if !meta.is_dir() {
            continue;
        }
        if !is_committed_backup_dir(&path) {
            return true;
        }
    }
    false
}

fn is_committed_backup_dir(dir: &Path) -> bool {
    let journal = dir.join(JOURNAL_NAME);
    if is_symlink(&journal) {
        return false;
    }
    match read_json(&journal, Value::Null) {
        Ok(value) => value.is_object() && value["state"] == "committed",
        Err(_) => false,
    }
}

fn checkpoint_active(run: &Run) -> bool {
    let cp_path = run.file("checkpoint.json");
    if !cp_path.exists() {
        return false;
    }
    let Ok(value) = read_json(&cp_path, Value::Null) else {
        return true;
    };
    let Some(created) = value.get("created").and_then(Value::as_i64) else {
        return true;
    };
    let age = chrono::Utc::now().timestamp() - created;
    (0..=3600).contains(&age)
}

fn prune_runs(cfg: &Config, args: &PruneArgs, now: SystemTime) -> Result<PruneCategory> {
    let mut cat = PruneCategory::default();
    let runs = list_runs(cfg);
    let latest_success = runs.iter().find_map(|run| {
        let summary = read_summary(run).ok()??;
        (summary.is_success() && !summary.preview).then(|| run.path.clone())
    });

    for (idx, run) in runs.iter().enumerate() {
        if is_symlink(&run.path) {
            cat.protected += 1;
            continue;
        }
        if idx < args.keep_runs {
            cat.kept += 1;
            continue;
        }
        let is_latest_success = latest_success.as_deref() == Some(run.path.as_path());
        let dir_old = is_old_enough(path_mtime(&run.path), now, args.min_age_secs);
        let summary_path = run.file(SUMMARY_FILE);
        let summary_old = !summary_path.exists()
            || is_old_enough(path_mtime(&summary_path), now, args.min_age_secs);
        let is_running = matches!(read_summary(run), Ok(Some(s)) if s.status == "running");
        let summary_unreadable = read_summary(run).is_err();
        if is_latest_success
            || !dir_old
            || !summary_old
            || is_running
            || summary_unreadable
            || checkpoint_active(run)
            || has_uncommitted_backup(&run.path.join("backup"))
        {
            cat.protected += 1;
            continue;
        }
        cat.bytes = cat.bytes.saturating_add(dir_size(&run.path));
        cat.candidates.push(run.path.clone());
    }
    Ok(cat)
}

fn prune_generations(cfg: &Config, args: &PruneArgs, now: SystemTime) -> Result<PruneCategory> {
    let mut cat = PruneCategory::default();
    let out = cfg.path("paths.output", Some("output/shadowrocket"))?;
    let versions_dir = out.join(".cnodes-generations");
    if !versions_dir.exists() {
        return Ok(cat);
    }
    if is_symlink(&versions_dir) {
        cat.protected += 1;
        return Ok(cat);
    }
    let active = crate::phone_output::active_dir(&out)?
        .canonicalize()
        .context("无法解析活动手机发布目录")?;

    let mut entries: Vec<(Option<SystemTime>, PathBuf)> = Vec::new();
    for entry in fs::read_dir(&versions_dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            cat.protected += 1;
            continue;
        }
        if !meta.is_dir() {
            continue;
        }
        let is_gen = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("generation-"));
        if !is_gen {
            continue;
        }
        entries.push((meta.modified().ok(), path));
    }
    entries.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let active_in_gens = entries
        .iter()
        .any(|(_, p)| p.canonicalize().ok().as_deref() == Some(active.as_path()));
    let keep_others = if active_in_gens {
        args.keep_generations.saturating_sub(1)
    } else {
        args.keep_generations
    };

    for (mtime, path) in entries {
        if path.canonicalize().ok().as_deref() == Some(active.as_path()) {
            cat.protected += 1;
            continue;
        }
        if cat.kept < keep_others {
            cat.kept += 1;
            continue;
        }
        if !is_old_enough(mtime, now, args.min_age_secs) {
            cat.protected += 1;
            continue;
        }
        cat.bytes = cat.bytes.saturating_add(dir_size(&path));
        cat.candidates.push(path);
    }
    Ok(cat)
}

fn backup_roots(cfg: &Config) -> Result<Vec<PathBuf>> {
    let mut raw_roots = vec![cfg.path("paths.data", Some("data"))?.join("backups")];
    let custom = cfg.get_str("paths.backup", "");
    if !custom.trim().is_empty() {
        raw_roots.push(cfg.path("paths.backup", None)?);
    }
    let mut seen = BTreeSet::new();
    let mut roots = Vec::new();
    for root in raw_roots {
        if !root.exists() || is_symlink(&root) {
            continue;
        }
        let canon = root.canonicalize().unwrap_or_else(|_| root.clone());
        if seen.insert(canon) {
            roots.push(root);
        }
    }
    Ok(roots)
}

fn prune_backups(cfg: &Config, args: &PruneArgs, now: SystemTime) -> Result<PruneCategory> {
    let mut cat = PruneCategory::default();
    let mut entries: Vec<(Option<SystemTime>, PathBuf)> = Vec::new();
    for root in backup_roots(cfg)? {
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                cat.protected += 1;
                continue;
            }
            if !meta.is_dir() {
                continue;
            }
            entries.push((meta.modified().ok(), path));
        }
    }
    entries.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    for (mtime, path) in entries {
        if !is_committed_backup_dir(&path) {
            cat.protected += 1;
            continue;
        }
        if cat.kept < args.keep_backups {
            cat.kept += 1;
            continue;
        }
        if !is_old_enough(mtime, now, args.min_age_secs) {
            cat.protected += 1;
            continue;
        }
        cat.bytes = cat.bytes.saturating_add(dir_size(&path));
        cat.candidates.push(path);
    }
    Ok(cat)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg(root: &Path) -> Config {
        Config {
            data: crate::config::defaults(),
            source: None,
            root: root.to_path_buf(),
        }
    }

    fn make_run(cfg: &Config, name: &str, status: &str, payload: &[u8]) -> Run {
        let run = Run {
            path: cfg.root.join("data/runs").join(name),
        };
        fs::create_dir_all(run.logs()).unwrap();
        fs::write(run.file("payload.bin"), payload).unwrap();
        let mut summary = RunSummary::new(&run, false);
        summary.status = status.to_string();
        summary.write(&run).unwrap();
        run
    }

    fn make_backup(root: &Path, name: &str, state: Option<&str>) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("old.yaml"), b"backup-bytes").unwrap();
        if let Some(st) = state {
            write_json(&dir.join(JOURNAL_NAME), &serde_json::json!({"state": st})).unwrap();
        }
        dir
    }

    #[test]
    fn prune_dry_run_and_apply_respect_safety_protections() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_cfg(tmp.path());

        let old_failed = make_run(&cfg, "r1-old-failed", "failed", &[1u8; 64]);
        std::thread::sleep(Duration::from_millis(20));
        let last_ok = make_run(&cfg, "r2-last-ok", "success", &[2u8; 32]);
        std::thread::sleep(Duration::from_millis(20));
        let running = make_run(&cfg, "r3-running", "running", &[3u8; 16]);
        std::thread::sleep(Duration::from_millis(20));
        let active_cp = make_run(&cfg, "r4-active-cp", "failed", &[4u8; 16]);
        write_json(
            &active_cp.file("checkpoint.json"),
            &serde_json::json!({"created": chrono::Utc::now().timestamp()}),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let bad_cp = make_run(&cfg, "r5-bad-cp", "failed", &[5u8; 16]);
        fs::write(bad_cp.file("checkpoint.json"), b"{broken").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let pending_bak_run = make_run(&cfg, "r6-pending-bak", "failed", &[6u8; 16]);
        make_backup(&pending_bak_run.path.join("backup"), "tx1", Some("pending"));

        // Phone generations
        let out_dir = tmp.path().join("output/shadowrocket");
        let gens = out_dir.join(".cnodes-generations");
        fs::create_dir_all(&gens).unwrap();
        let g_old = gens.join("generation-old1");
        let g_mid = gens.join("generation-mid2");
        let g_active = gens.join("generation-act3");
        for g in [&g_old, &g_mid, &g_active] {
            fs::create_dir_all(g).unwrap();
            fs::write(g.join("sub.txt"), b"data").unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        fs::write(out_dir.join(".cnodes-current"), "generation-act3").unwrap();

        // PC backups
        let backups = tmp.path().join("data/backups");
        let b_committed_old = make_backup(&backups, "b1-old", Some("committed"));
        std::thread::sleep(Duration::from_millis(20));
        let b_committed_new = make_backup(&backups, "b2-new", Some("committed"));
        let b_pending = make_backup(&backups, "b3-pending", Some("pending"));
        let b_missing_journal = make_backup(&backups, "b4-nojournal", None);

        // Dry-run with min_age_secs=0 reports candidates without deleting.
        let dry = prune(
            &cfg,
            &PruneArgs {
                keep_runs: 0,
                keep_generations: 1,
                keep_backups: 1,
                apply: false,
                min_age_secs: 0,
            },
        )
        .unwrap();
        assert!(!dry.applied);
        assert_eq!(dry.runs.candidates, vec![old_failed.path.clone()]);
        assert_eq!(dry.runs.protected, 5);
        assert_eq!(
            dry.generations.candidates,
            vec![g_mid.clone(), g_old.clone()]
        );
        assert_eq!(dry.generations.protected, 1);
        assert_eq!(dry.backups.candidates, vec![b_committed_old.clone()]);
        assert_eq!(dry.backups.kept, 1);
        assert_eq!(dry.backups.protected, 2);
        assert!(old_failed.path.exists());
        assert!(g_old.exists());
        assert!(b_committed_old.exists());

        // Fresh guard protects everything when min_age_secs=600.
        let guarded = prune(
            &cfg,
            &PruneArgs {
                keep_runs: 0,
                keep_generations: 0,
                keep_backups: 0,
                apply: true,
                min_age_secs: 600,
            },
        )
        .unwrap();
        assert_eq!(guarded.total_candidates(), 0);
        assert!(old_failed.path.exists());
        assert!(g_old.exists());
        assert!(b_committed_old.exists());

        // Apply with min_age_secs=0 deletes only eligible items.
        let applied = prune(
            &cfg,
            &PruneArgs {
                keep_runs: 0,
                keep_generations: 1,
                keep_backups: 1,
                apply: true,
                min_age_secs: 0,
            },
        )
        .unwrap();
        assert!(applied.applied);
        assert_eq!(applied.runs.removed, 1);
        assert_eq!(applied.generations.removed, 2);
        assert_eq!(applied.backups.removed, 1);

        assert!(!old_failed.path.exists());
        assert!(last_ok.path.exists());
        assert!(running.path.exists());
        assert!(active_cp.path.exists());
        assert!(bad_cp.path.exists());
        assert!(pending_bak_run.path.exists());

        assert!(!g_old.exists());
        assert!(!g_mid.exists());
        assert!(g_active.exists());

        assert!(!b_committed_old.exists());
        assert!(b_committed_new.exists());
        assert!(b_pending.exists());
        assert!(b_missing_journal.exists());
    }
}
