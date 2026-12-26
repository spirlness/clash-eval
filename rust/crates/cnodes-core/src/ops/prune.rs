use super::*;
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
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
    pub failed: Vec<String>,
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

    pub fn total_failed(&self) -> usize {
        self.runs.failed.len() + self.generations.failed.len() + self.backups.failed.len()
    }
}

/// 跨平台安全清理旧运行目录、手机发布旧版本及已完结（`committed`/`restored`）电脑下发备份。
///
/// 全程不跟随符号链接与 Windows 重解析点（含 NTFS Junction）；对活动版本、最近成功维护、
/// 运行中/损坏摘要、活跃手动阶段（`stage-*.json`）、未过期或损坏检查点、`pending`/异常事务备份
/// （含旧版嵌套运行目录）以及过新目录一律 fail-closed 保留。
pub fn prune(cfg: &Config, args: &PruneArgs) -> Result<PruneReport> {
    let now = SystemTime::now();
    let mut report = PruneReport {
        applied: args.apply,
        runs: prune_runs(cfg, args, now)?,
        generations: prune_generations(cfg, args, now)?,
        backups: prune_backups(cfg, args, now)?,
    };
    if args.apply {
        remove_candidates(&mut report.runs, |_| Ok(false))?;
        if !report.generations.candidates.is_empty() {
            let out = cfg.path("paths.output", Some("output/shadowrocket"))?;
            remove_candidates(&mut report.generations, |path| {
                let active = crate::phone_output::active_dir_canonical(&out)?;
                Ok(is_path_symlink_or_reparse(path) || path.canonicalize()? == active)
            })?;
        }
        remove_candidates(&mut report.backups, |_| Ok(false))?;
    }
    Ok(report)
}

fn remove_candidates(
    cat: &mut PruneCategory,
    is_protected: impl Fn(&Path) -> Result<bool>,
) -> Result<()> {
    for path in &cat.candidates {
        if is_protected(path)? {
            cat.protected += 1;
            continue;
        }
        match fs::remove_dir_all(path) {
            Ok(()) => cat.removed += 1,
            Err(err) => cat.failed.push(format!("{}: {err}", path.display())),
        }
    }
    Ok(())
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT (0x400) 覆盖 NTFS 目录联接（Junction）等重解析点。
        meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn is_path_symlink_or_reparse(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| is_symlink_or_reparse(&meta))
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
    let mut stack = vec![path.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&entry_path) else {
                continue;
            };
            if is_symlink_or_reparse(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry_path);
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// 仅已完结（`committed` 或 `restored`）且清单非链接的事务备份目录允许进入清理队列。
fn is_retired_backup_dir(dir: &Path) -> bool {
    let journal = dir.join(JOURNAL_NAME);
    let Ok(meta) = fs::symlink_metadata(&journal) else {
        return false;
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return false;
    }
    match read_json(&journal, Value::Null) {
        Ok(value) => {
            value.is_object() && matches!(value["state"].as_str(), Some("committed" | "restored"))
        }
        Err(_) => false,
    }
}

fn has_unretired_backup(backup_root: &Path) -> bool {
    let meta = match fs::symlink_metadata(backup_root) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    if is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return true;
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
        if is_symlink_or_reparse(&meta) {
            return true;
        }
        if !meta.is_dir() {
            continue;
        }
        if !is_retired_backup_dir(&path) {
            return true;
        }
    }
    false
}

/// 递归扫描运行目录树（含旧版嵌套运行目录与 `backup/` 子目录），
/// 发现任意未完结、损坏、缺失清单或含链接的事务备份即 fail-closed 保护该运行。
fn has_unretired_backup_in_tree(run_dir: &Path) -> bool {
    let mut stack = vec![run_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let journal = dir.join(JOURNAL_NAME);
        match fs::symlink_metadata(&journal) {
            Ok(_) => {
                if !is_retired_backup_dir(&dir) {
                    return true;
                }
                continue;
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => return true,
        }
        if dir.file_name().is_some_and(|n| n == "backup") && has_unretired_backup(&dir) {
            return true;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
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
            if is_symlink_or_reparse(&meta) {
                if path.file_name().is_some_and(|n| n == "backup") {
                    return true;
                }
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    false
}

fn checkpoint_active(run: &Run) -> bool {
    let cp_path = run.file("checkpoint.json");
    let meta = match fs::symlink_metadata(&cp_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return true;
    }
    let Ok(value) = read_json(&cp_path, Value::Null) else {
        return true;
    };
    let Some(created) = value.get("created").and_then(Value::as_i64) else {
        return true;
    };
    let age = chrono::Utc::now().timestamp().saturating_sub(created);
    // 含时钟轻微回拨（age < 0）在内均按未过期保护，避免误删刚创建的检查点。
    age <= 3600
}

/// 保护正在运行或刚写入的手动分步命令（`stage-*.json`）与近期 `logs/maintain.log` 活动。
fn has_active_or_recent_activity(run: &Run, now: SystemTime, min_age_secs: u64) -> bool {
    let Ok(entries) = fs::read_dir(&run.path) else {
        return true;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !(name_str.starts_with("stage-") && name_str.ends_with(".json")) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return true;
        };
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            return true;
        }
        if !is_old_enough(meta.modified().ok(), now, min_age_secs) {
            return true;
        }
        let Ok(value) = read_json(&path, Value::Null) else {
            return true;
        };
        if value["status"] == "running" {
            return true;
        }
    }

    let maintain_log = run.log_path("maintain");
    match fs::symlink_metadata(&maintain_log) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta)
                || !is_old_enough(meta.modified().ok(), now, min_age_secs)
            {
                return true;
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(_) => return true,
    }
    false
}

fn summary_is_protected(run: &Run, now: SystemTime, min_age_secs: u64) -> bool {
    let path = run.file(SUMMARY_FILE);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return true;
    }
    if !is_old_enough(meta.modified().ok(), now, min_age_secs) {
        return true;
    }
    match read_summary(run) {
        Ok(Some(summary)) => summary.status == "running",
        Ok(None) => false,
        Err(_) => true,
    }
}

fn prune_runs(cfg: &Config, args: &PruneArgs, now: SystemTime) -> Result<PruneCategory> {
    let mut cat = PruneCategory::default();
    let runs = list_runs(cfg);
    let latest_success = runs.iter().find_map(|run| {
        if is_path_symlink_or_reparse(&run.path) {
            return None;
        }
        let summary_path = run.file(SUMMARY_FILE);
        if is_path_symlink_or_reparse(&summary_path) {
            return None;
        }
        let summary = read_summary(run).ok()??;
        (summary.is_success() && !summary.preview).then(|| run.path.clone())
    });

    for run in &runs {
        if is_path_symlink_or_reparse(&run.path) {
            cat.protected += 1;
            continue;
        }
        if cat.kept < args.keep_runs {
            cat.kept += 1;
            continue;
        }
        let is_latest_success = latest_success.as_deref() == Some(run.path.as_path());
        let dir_old = is_old_enough(path_mtime(&run.path), now, args.min_age_secs);
        if is_latest_success
            || !dir_old
            || summary_is_protected(run, now, args.min_age_secs)
            || checkpoint_active(run)
            || has_active_or_recent_activity(run, now, args.min_age_secs)
            || has_unretired_backup_in_tree(&run.path)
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
    let versions_meta = match fs::symlink_metadata(&versions_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(cat),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("读取手机版本目录失败：{}", versions_dir.display()))
        }
    };
    if is_symlink_or_reparse(&versions_meta) {
        cat.protected += 1;
        return Ok(cat);
    }
    let active = crate::phone_output::active_dir_canonical(&out)?;

    let mut entries: Vec<(Option<SystemTime>, PathBuf)> = Vec::new();
    for entry in fs::read_dir(&versions_dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            cat.protected += 1;
            continue;
        }
        if !meta.is_dir() {
            continue;
        }
        let is_gen = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(crate::phone_output::is_generation_name);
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
        let Ok(canon) = path.canonicalize() else {
            cat.protected += 1;
            continue;
        };
        if canon == active {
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

fn backup_roots(cfg: &Config) -> Result<(Vec<PathBuf>, usize)> {
    let mut raw_roots = vec![cfg.path("paths.data", Some("data"))?.join("backups")];
    let custom = cfg.get_str("paths.backup", "");
    if !custom.trim().is_empty() {
        raw_roots.push(cfg.path("paths.backup", None)?);
    }
    let mut seen = BTreeSet::new();
    let mut roots = Vec::new();
    let mut protected_roots = 0usize;
    for root in raw_roots {
        let meta = match fs::symlink_metadata(&root) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                protected_roots += 1;
                continue;
            }
        };
        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
            protected_roots += 1;
            continue;
        }
        let canon = root.canonicalize().unwrap_or_else(|_| root.clone());
        if seen.insert(canon) {
            roots.push(root);
        }
    }
    Ok((roots, protected_roots))
}

fn prune_backups(cfg: &Config, args: &PruneArgs, now: SystemTime) -> Result<PruneCategory> {
    let mut cat = PruneCategory::default();
    let (roots, protected_roots) = backup_roots(cfg)?;
    cat.protected += protected_roots;
    let mut entries: Vec<(Option<SystemTime>, PathBuf)> = Vec::new();
    for root in roots {
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if is_symlink_or_reparse(&meta) {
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
        if !is_retired_backup_dir(&path) {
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
            settings: crate::schema::Settings::default(),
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
    fn unpublished_build_is_never_a_prune_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_cfg(tmp.path());
        let out = tmp.path().join("output/shadowrocket");
        let staged = crate::phone_output::stage(&out).unwrap();
        let active =
            crate::phone_output::publish(&out, crate::phone_output::stage(&out).unwrap()).unwrap();
        let args = PruneArgs {
            keep_generations: 1,
            min_age_secs: 0,
            apply: true,
            ..Default::default()
        };
        let result = prune(&cfg, &args).unwrap();
        assert!(result.generations.candidates.is_empty());
        assert!(staged.path().is_dir());
        assert_eq!(crate::phone_output::active_dir(&out).unwrap(), active);
        let published = crate::phone_output::publish(&out, staged).unwrap();
        assert_eq!(crate::phone_output::active_dir(&out).unwrap(), published);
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

        // PC backups (both committed and restored are retired and eligible after keep_backups).
        let backups = tmp.path().join("data/backups");
        let b_restored_oldest = make_backup(&backups, "b0-restored", Some("restored"));
        std::thread::sleep(Duration::from_millis(20));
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
        assert_eq!(
            dry.backups.candidates,
            vec![b_committed_old.clone(), b_restored_oldest.clone()]
        );
        assert_eq!(dry.backups.kept, 1);
        assert_eq!(dry.backups.protected, 2);
        assert!(old_failed.path.exists());
        assert!(g_old.exists());
        assert!(b_committed_old.exists());
        assert!(b_restored_oldest.exists());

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
        assert_eq!(applied.total_failed(), 0);
        assert_eq!(applied.runs.removed, 1);
        assert_eq!(applied.generations.removed, 2);
        assert_eq!(applied.backups.removed, 2);

        assert!(!old_failed.path.exists());
        assert!(last_ok.path.exists());
        assert!(running.path.exists());
        assert!(active_cp.path.exists());
        assert!(bad_cp.path.exists());
        assert!(pending_bak_run.path.exists());

        assert!(!g_old.exists());
        assert!(!g_mid.exists());
        assert!(g_active.exists());

        assert!(!b_restored_oldest.exists());
        assert!(!b_committed_old.exists());
        assert!(b_committed_new.exists());
        assert!(b_pending.exists());
        assert!(b_missing_journal.exists());
    }

    #[test]
    fn prune_protects_nested_pending_backups_running_manual_stages_preview_and_corrupt_summary() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = test_cfg(tmp.path());

        // 真实成功运行早于预览成功运行，预览不能顶替真实最近成功维护的保护位。
        let real_ok = make_run(&cfg, "r1-real-ok", "success", b"ok");
        std::thread::sleep(Duration::from_millis(20));
        let preview_ok = Run {
            path: tmp.path().join("data/runs/r2-preview-ok"),
        };
        fs::create_dir_all(preview_ok.logs()).unwrap();
        let mut prev_summary = RunSummary::new(&preview_ok, false);
        prev_summary.status = "success".to_string();
        prev_summary.preview = true;
        prev_summary.write(&preview_ok).unwrap();
        std::thread::sleep(Duration::from_millis(20));

        // 损坏 summary.json 必须保留。
        let corrupt_summary = Run {
            path: tmp.path().join("data/runs/r3-corrupt-summary"),
        };
        fs::create_dir_all(corrupt_summary.logs()).unwrap();
        fs::write(corrupt_summary.file(SUMMARY_FILE), b"{broken").unwrap();
        std::thread::sleep(Duration::from_millis(20));

        // 正在运行的手动 stage-*.json 必须保留（无 summary.json）。
        let manual_running = Run {
            path: tmp.path().join("data/runs/r4-manual-running"),
        };
        fs::create_dir_all(manual_running.logs()).unwrap();
        write_json(
            &manual_running.file("stage-pool.json"),
            &serde_json::json!({"name": "pool", "status": "running", "duration_ms": 0}),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));

        // 旧版嵌套运行目录深处含 pending 事务备份必须保留。
        let nested_pending = make_run(&cfg, "r5-nested-pending", "failed", b"x");
        make_backup(
            &nested_pending.path.join("legacy/sub/backup"),
            "tx-deep",
            Some("pending"),
        );
        std::thread::sleep(Duration::from_millis(20));

        // 含未来时间戳或极端负时间戳的检查点（时钟回拨 / 损坏值）不溢出且安全保留。
        let skew_cp = make_run(&cfg, "r6-future-cp", "failed", b"x");
        write_json(
            &skew_cp.file("checkpoint.json"),
            &serde_json::json!({"created": chrono::Utc::now().timestamp() + 120}),
        )
        .unwrap();
        let min_cp = make_run(&cfg, "r7-min-cp", "failed", b"x");
        write_json(
            &min_cp.file("checkpoint.json"),
            &serde_json::json!({"created": i64::MIN}),
        )
        .unwrap();

        // 自定义 paths.backup 与默认 data/backups 去重并独立清理。
        let custom_bak = tmp.path().join("custom-backups");
        cfg.data["paths"]["backup"] = serde_json::json!(custom_bak.to_string_lossy().to_string());
        let custom_old = make_backup(&custom_bak, "cb1-old", Some("committed"));
        std::thread::sleep(Duration::from_millis(20));
        let default_new = make_backup(
            &tmp.path().join("data/backups"),
            "db1-new",
            Some("committed"),
        );

        let report = prune(
            &cfg,
            &PruneArgs {
                keep_runs: 0,
                keep_generations: 0,
                keep_backups: 1,
                apply: true,
                min_age_secs: 0,
            },
        )
        .unwrap();

        assert_eq!(report.total_failed(), 0);
        // preview_ok 与极端过期时间戳的 min_cp 允许删除，其余 5 个必须保留。
        assert!(!preview_ok.path.exists());
        assert!(!min_cp.path.exists());
        assert!(real_ok.path.exists());
        assert!(corrupt_summary.path.exists());
        assert!(manual_running.path.exists());
        assert!(nested_pending.path.exists());
        assert!(skew_cp.path.exists());

        // 备份合并计数：保留最新 default_new，删除较旧 custom_old。
        assert!(!custom_old.exists());
        assert!(default_new.exists());
    }

    #[cfg(unix)]
    #[test]
    fn prune_skips_symlinks_without_consuming_keep_quota() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_cfg(tmp.path());

        let outside = tmp.path().join("outside-target");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("precious.txt"), b"keep-me").unwrap();

        let real_old = make_run(&cfg, "r1-real-old", "failed", b"a");
        std::thread::sleep(Duration::from_millis(20));
        let real_new = make_run(&cfg, "r2-real-new", "failed", b"b");
        std::thread::sleep(Duration::from_millis(20));
        // 新于 real_new 的符号链接运行目录不能占用 keep_runs=1 名额，也不能删除外部目标。
        let sym_run = tmp.path().join("data/runs/r3-symlink");
        symlink(&outside, &sym_run).unwrap();

        let report = prune(
            &cfg,
            &PruneArgs {
                keep_runs: 1,
                keep_generations: 0,
                keep_backups: 0,
                apply: true,
                min_age_secs: 0,
            },
        )
        .unwrap();

        assert_eq!(report.runs.protected, 1);
        assert_eq!(report.runs.kept, 1);
        assert_eq!(report.runs.removed, 1);
        assert!(!real_old.path.exists());
        assert!(real_new.path.exists());
        assert!(sym_run.symlink_metadata().is_ok());
        assert!(outside.join("precious.txt").is_file());
    }
}
