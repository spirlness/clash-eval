//! 电脑端下发事务：备份清单、原子落盘、失败回滚与崩溃后恢复。

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use cnodes_domain::util::{read_json, stamp, write_synced};

pub const JOURNAL_NAME: &str = "apply-journal.json";
const VERSION: u64 = 1;

#[derive(Debug)]
pub struct FileBackup {
    pub target: PathBuf,
    pub backup: PathBuf,
    pub existed: bool,
}

/// 一份已持久化的备份事务。未完成的事务留给下次启动恢复。
#[derive(Debug)]
pub struct Transaction {
    directory: PathBuf,
    journal: PathBuf,
    files: Vec<FileBackup>,
    controller: Option<ControllerState>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ControllerState {
    pub endpoint: String,
    pub mode: String,
    pub tun: bool,
    pub global: String,
}

pub type RestoreController<'a> =
    dyn FnMut(&[FileBackup], Option<&ControllerState>) -> Result<()> + 'a;

pub fn recover_pending(parent: &Path, on_restored: &mut RestoreController<'_>) -> Result<()> {
    recover_checked(parent, &mut |_, _| Ok(()), on_restored)
}

pub fn recover_checked(
    parent: &Path,
    check: &mut RestoreController<'_>,
    on_restored: &mut RestoreController<'_>,
) -> Result<()> {
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).with_context(|| format!("读取备份目录 {}", parent.display())),
    };
    let mut journals = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let journal = entry.path().join(JOURNAL_NAME);
        if journal.try_exists()? {
            journals.push(journal);
        }
    }
    // 同一秒内的目录序号没有补零，按数值倒序恢复才能保留最早的基线。
    journals.sort_by(|a, b| {
        journal_order(b)
            .cmp(&journal_order(a))
            .then_with(|| b.cmp(a))
    });
    for journal in journals {
        restore_journal(&journal, check, on_restored)?;
    }
    Ok(())
}

fn journal_order(path: &Path) -> (&str, u32) {
    let name = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    // clash-verge-maint-YYYYMMDD-HHMMSS[-N]，旧格式保留原字典序。
    if let Some((base, suffix)) = name.rsplit_once('-') {
        if base
            .strip_prefix("clash-verge-maint-")
            .is_some_and(|time| time.len() == 15)
        {
            if let Ok(index) = suffix.parse() {
                return (base, index);
            }
        }
    }
    (name, 0)
}

impl Transaction {
    /// 先验证目标，再备份，最后写清单；只有清单落盘后才允许改目标。
    pub fn begin(parent: &Path, targets: &[PathBuf]) -> Result<Self> {
        Self::begin_with_controller(parent, targets, None)
    }

    pub fn begin_with_controller(
        parent: &Path,
        targets: &[PathBuf],
        controller: Option<ControllerState>,
    ) -> Result<Self> {
        let mut unique = std::collections::BTreeSet::new();
        for target in targets {
            if target.file_name().is_none() {
                bail!("下发目标不是文件：{}", target.display());
            }
            if !unique.insert(target.clone()) {
                bail!("下发目标路径重复：{}", target.display());
            }
        }
        let directory = unique_directory(parent)?;
        let journal = directory.join(JOURNAL_NAME);
        let mut files = Vec::new();
        for (index, target) in targets.iter().enumerate() {
            let existed = target.try_exists()?;
            if existed && !target.is_file() {
                bail!("下发目标不是普通文件：{}", target.display());
            }
            let backup = directory.join(format!("{index}-backup"));
            if existed {
                write_synced(&backup, File::open(target)?).with_context(|| {
                    format!("备份失败：{} -> {}", target.display(), backup.display())
                })?;
            }
            files.push(FileBackup {
                target: target.clone(),
                backup,
                existed,
            });
        }
        let transaction = Self {
            directory,
            journal,
            files,
            controller,
        };
        transaction.write_state("pending")?;
        Ok(transaction)
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// 先在同目录完整写好，再替换目标；不允许跨盘 rename。
    pub fn replace(&self, target: &Path, contents: &[u8]) -> Result<()> {
        if !self.files.iter().any(|file| file.target == target) {
            bail!("文件不属于当前下发事务：{}", target.display());
        }
        write_synced(target, contents)
    }

    pub fn commit(&self) -> Result<()> {
        self.write_state("committed")
    }

    pub fn restore(&self, on_restored: &mut RestoreController<'_>) -> Result<()> {
        if read_json(&self.journal, Value::Null)?["state"] != "pending" {
            self.write_state("pending")?;
        }
        restore_and_retire(
            &self.journal,
            &self.files,
            self.controller.as_ref(),
            on_restored,
        )
    }

    fn write_state(&self, state: &str) -> Result<()> {
        write_journal(&self.journal, state, &self.files, self.controller.as_ref())
    }
}

fn unique_directory(parent: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(parent)?;
    let stem = format!("clash-verge-maint-{}", stamp());
    for suffix in 0..1000 {
        let path = if suffix == 0 {
            parent.join(&stem)
        } else {
            parent.join(format!("{stem}-{suffix}"))
        };
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.into()),
        }
    }
    bail!("无法分配唯一备份目录：{}", parent.display())
}

// 仅用于发现存储损坏。旧版清单没有摘要，仍需通过路径及配置校验。
fn backup_digest(path: &Path) -> Result<String> {
    use ring::digest::{Context as Digest, SHA256};
    use std::io::Read;
    let mut file = File::open(path)?;
    let mut hash = Digest::new(&SHA256);
    let mut chunk = [0u8; 16384];
    loop {
        let size = file.read(&mut chunk)?;
        if size == 0 {
            break;
        }
        hash.update(&chunk[..size]);
    }
    Ok(hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn write_journal(
    path: &Path,
    state: &str,
    files: &[FileBackup],
    controller: Option<&ControllerState>,
) -> Result<()> {
    let mut value = json!({
        "version": VERSION,
        "state": state,
        "controller": controller,
        "files": files.iter().map(|file| json!({
            "target": file.target.to_string_lossy(),
            "backup": file.backup.to_string_lossy(),
            "existed": file.existed,
        })).collect::<Vec<_>>(),
    });
    if state == "pending" {
        for (idx, file) in files.iter().enumerate() {
            if file.existed {
                value["files"][idx]["sha256"] = backup_digest(&file.backup)?.into();
            }
        }
    }
    write_synced(path, serde_json::to_vec_pretty(&value)?.as_slice())
}

fn restore_journal(
    path: &Path,
    check: &mut RestoreController<'_>,
    on_restored: &mut RestoreController<'_>,
) -> Result<()> {
    let value = read_json(path, Value::Null)
        .with_context(|| format!("读取下发事务失败：{}", path.display()))?;
    if value["version"].as_u64() != Some(VERSION) {
        bail!("不支持的下发事务版本：{}", path.display());
    }
    if value["state"] != "pending" {
        return Ok(());
    }
    let entries = value["files"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("下发事务缺少 files：{}", path.display()))?;
    let dir = path.parent().context("缺少事务目录")?.canonicalize()?;
    let mut files = Vec::new();
    for entry in entries {
        let target = required_path(entry, "target", path)?;
        let backup = required_path(entry, "backup", path)?;
        if !target.is_absolute() || !backup.is_absolute() {
            bail!("下发事务必须使用绝对路径：{}", path.display());
        }
        let existed = entry["existed"]
            .as_bool()
            .ok_or_else(|| anyhow::anyhow!("下发事务缺少 existed：{}", path.display()))?;
        let expected = dir.join(format!("{}-backup", files.len()));
        if backup.parent().context("缺少备份目录")?.canonicalize()? != dir
            || backup.file_name() != expected.file_name()
        {
            bail!("备份不属于当前事务：{}", backup.display());
        }
        if existed {
            if !fs::symlink_metadata(&backup)?.is_file() || backup.canonicalize()? != expected {
                bail!("备份不是独立的普通文件：{}", backup.display());
            }
            let digest = backup_digest(&backup).context("备份不可读")?;
            if entry
                .get("sha256")
                .is_some_and(|saved| saved.as_str() != Some(&digest))
            {
                bail!(
                    "备份内容校验失败：{}（请保留备份目录勿删除，按 docs/RUNBOOK.md#下发与回滚 手工核对原配置）",
                    backup.display()
                );
            }
        } else if entry.get("sha256").is_some() || backup.try_exists()? {
            bail!("备份存在状态与清单不一致");
        }
        files.push(FileBackup {
            target,
            backup,
            existed,
        });
    }
    let controller: Option<ControllerState> =
        serde_json::from_value(value["controller"].clone())
            .with_context(|| format!("解析控制器恢复状态 {}", path.display()))?;
    check(&files, controller.as_ref())?;
    restore_and_retire(path, &files, controller.as_ref(), on_restored)
}

fn restore_and_retire(
    path: &Path,
    files: &[FileBackup],
    controller: Option<&ControllerState>,
    on_restored: &mut RestoreController<'_>,
) -> Result<()> {
    restore_files(files).with_context(|| format!("恢复未完成下发失败：{}", path.display()))?;
    on_restored(files, controller).with_context(|| {
        format!(
            "文件已恢复，但控制器重载失败：{}（请启动或检查 Clash 控制器后重新运行 `cnodes recover` 完成清理）",
            path.display()
        )
    })?;
    write_journal(path, "restored", files, controller)
}

fn required_path(entry: &Value, key: &str, journal: &Path) -> Result<PathBuf> {
    let text = entry[key]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| anyhow::anyhow!("下发事务缺少 {key}：{}", journal.display()))?;
    Ok(PathBuf::from(text))
}

fn restore_files(files: &[FileBackup]) -> Result<()> {
    let mut errors = Vec::new();
    for file in files {
        let result = if file.existed {
            File::open(&file.backup)
                .map_err(anyhow::Error::from)
                .and_then(|backup| write_synced(&file.target, backup))
        } else {
            match fs::remove_file(&file.target) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err.into()),
            }
        };
        if let Err(error) = result {
            errors.push(format!("{}: {error}", file.target.display()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("回滚未完全成功：{}", errors.join("；"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_journal_restores_existing_and_removes_new_files() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let parent = tmp.path().join("backups");
        let subscription = tmp.path().join("subscription.yaml");
        let profile = tmp.path().join("profile.yaml");
        let runtime = tmp.path().join("runtime.yaml");
        std::fs::write(&subscription, b"subscription-old").unwrap();
        std::fs::write(&profile, b"profile-old").unwrap();

        let transaction = Transaction::begin(
            &parent,
            &[subscription.clone(), profile.clone(), runtime.clone()],
        )
        .expect("创建事务");
        transaction
            .replace(&subscription, b"subscription-new")
            .unwrap();
        transaction.replace(&profile, b"profile-new").unwrap();
        transaction.replace(&runtime, b"runtime-new").unwrap();
        recover_pending(&parent, &mut |_, _| Ok(())).expect("下次启动应恢复未完成事务");
        assert_eq!(std::fs::read(&subscription).unwrap(), b"subscription-old");
        assert_eq!(std::fs::read(&profile).unwrap(), b"profile-old");
        assert!(!runtime.exists(), "原本不存在的文件必须被删除");
    }

    #[test]
    fn commit_keeps_new_files_and_retires_journal() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let parent = tmp.path().join("backups");
        let target = tmp.path().join("subscription.yaml");
        std::fs::write(&target, b"old").unwrap();

        let transaction =
            Transaction::begin(&parent, std::slice::from_ref(&target)).expect("创建事务");
        let directory = transaction.directory().to_path_buf();
        transaction.replace(&target, b"new").unwrap();
        transaction.commit().expect("提交事务");

        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        recover_pending(&parent, &mut |_, _| Ok(())).expect("已提交事务不应再次恢复");
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        let journal = directory.join(JOURNAL_NAME);
        let value = read_json(&journal, Value::Null).unwrap();
        assert_eq!(value["state"], "committed");
    }

    #[test]
    fn same_basename_targets_get_distinct_backups() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let parent = tmp.path().join("backups");
        let first = tmp.path().join("a/subscription.yaml");
        let second = tmp.path().join("b/subscription.yaml");
        std::fs::create_dir_all(first.parent().unwrap()).unwrap();
        std::fs::create_dir_all(second.parent().unwrap()).unwrap();
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&second, b"second").unwrap();

        let transaction =
            Transaction::begin(&parent, &[first.clone(), second.clone()]).expect("创建事务");
        let backups: std::collections::BTreeSet<_> = std::fs::read_dir(transaction.directory())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().contains("backup"))
            .collect();
        assert_eq!(backups.len(), 2, "同名文件必须使用不同备份名");
        transaction.restore(&mut |_, _| Ok(())).expect("回滚");
    }

    #[test]
    fn recovery_retries_controller_reload_before_retiring_journal() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let parent = tmp.path().join("backups");
        let subscription = tmp.path().join("subscription.yaml");
        let runtime = tmp.path().join("runtime.yaml");
        std::fs::write(&subscription, b"old-sub").unwrap();
        std::fs::write(&runtime, b"old-runtime").unwrap();

        let transaction =
            Transaction::begin(&parent, &[subscription.clone(), runtime.clone()]).unwrap();
        let directory = transaction.directory().to_path_buf();
        transaction.replace(&subscription, b"new-sub").unwrap();
        transaction.replace(&runtime, b"new-runtime").unwrap();
        let err = transaction
            .restore(&mut |_, _| bail!("controller down"))
            .expect_err("控制器重载失败时恢复不能算完成");
        assert!(err.to_string().contains("控制器重载失败"), "{err}");
        let journal = directory.join(JOURNAL_NAME);
        assert_eq!(
            read_json(&journal, Value::Null).unwrap()["state"],
            "pending",
            "控制器未恢复前必须保留事务供下次重试"
        );

        let mut reloaded = Vec::new();
        recover_pending(&parent, &mut |files, _| {
            reloaded = files
                .iter()
                .map(|file| (file.target.clone(), file.existed))
                .collect();
            Ok(())
        })
        .expect("控制器恢复后应完成事务");
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded.iter().all(|(_, existed)| *existed));
        assert_eq!(
            read_json(&journal, Value::Null).unwrap()["state"],
            "restored"
        );
    }

    #[test]
    fn duplicate_targets_are_rejected_before_backup() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let target = tmp.path().join("subscription.yaml");
        std::fs::write(&target, b"old").unwrap();
        let err = Transaction::begin(&tmp.path().join("backups"), &[target.clone(), target])
            .expect_err("重复目标必须拒绝");
        assert!(err.to_string().contains("重复"), "{err}");
    }

    #[test]
    fn recovery_orders_same_second_suffixes_numerically() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let target = tmp.path().join("sub.yaml");
        let parent = tmp.path().join("backups");
        std::fs::write(&target, b"v2")?;
        for (suffix, old) in [(9, "v0"), (10, "v1")] {
            let dir = parent.join(format!("clash-verge-maint-20261223-123456-{suffix}"));
            std::fs::create_dir_all(&dir)?;
            let backup = dir.join("0-backup");
            std::fs::write(&backup, old)?;
            let file = FileBackup {
                target: target.clone(),
                backup,
                existed: true,
            };
            write_journal(&dir.join(JOURNAL_NAME), "pending", &[file], None)?;
        }
        let mut states = Vec::new();
        recover_pending(&parent, &mut |_, _| {
            states.push(std::fs::read_to_string(&target)?);
            Ok(())
        })?;
        assert_eq!(states, ["v1", "v0"]);
        Ok(())
    }

    #[test]
    fn recover_pending_restores_multiple_journals_in_reverse_order() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let parent = tmp.path().join("backups");
        let target = tmp.path().join("sub.yaml");
        std::fs::write(&target, b"v0").unwrap();
        let tx1 = Transaction::begin(&parent, std::slice::from_ref(&target)).unwrap();
        tx1.replace(&target, b"v1").unwrap();
        // 保持 tx1 处于 pending，再构造一笔更晚的 pending 事务 tx2。
        let tx2 = Transaction::begin(&parent, std::slice::from_ref(&target)).unwrap();
        tx2.replace(&target, b"v2").unwrap();
        drop(tx1);
        drop(tx2);

        recover_pending(&parent, &mut |_, _| Ok(())).expect("应逆序恢复全部事务");
        assert_eq!(std::fs::read(&target).unwrap(), b"v0");
    }
}
