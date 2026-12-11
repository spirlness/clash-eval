//! Immutable phone output generations, selected by an atomically replaced pointer.

use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

const CURRENT: &str = ".cnodes-current";
const GENERATIONS: &str = ".cnodes-generations";
const GENERATION_PREFIX: &str = "generation-";

pub(crate) fn stage(root: &Path) -> Result<tempfile::TempDir> {
    let versions = root.join(GENERATIONS);
    fs::create_dir_all(&versions)?;
    if versions.canonicalize()? != root.canonicalize()?.join(GENERATIONS) {
        bail!("手机版本目录必须位于发布根目录内：{}", versions.display());
    }
    Ok(tempfile::Builder::new()
        .prefix(GENERATION_PREFIX)
        .tempdir_in(versions)?)
}

pub(crate) fn publish(root: &Path, staging: tempfile::TempDir) -> Result<PathBuf> {
    for entry in fs::read_dir(staging.path())? {
        OpenOptions::new()
            .write(true)
            .open(entry?.path())?
            .sync_all()?;
    }
    #[cfg(unix)]
    {
        fs::File::open(staging.path())?.sync_all()?;
        fs::File::open(root.join(GENERATIONS))?.sync_all()?;
    }
    let directory = staging.keep();
    let name = directory
        .file_name()
        .and_then(|name| name.to_str())
        .context("手机发布目录缺少版本名")?;
    crate::util::write_synced(&root.join(CURRENT), name.as_bytes())
        .context("更新手机发布指针失败")?;
    Ok(directory)
}

/// Resolve once per HTTP request. Repositories with the old flat layout keep working.
pub fn active_dir(root: &Path) -> Result<PathBuf> {
    let pointer = root.join(CURRENT);
    let name = match fs::read_to_string(&pointer) {
        Ok(name) => name,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(root.to_path_buf()),
        Err(err) => {
            return Err(err).with_context(|| format!("读取手机发布指针 {}", pointer.display()))
        }
    };
    if !name.strip_prefix(GENERATION_PREFIX).is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    }) {
        bail!("手机发布指针格式无效：{}", pointer.display());
    }
    let versions = root.join(GENERATIONS);
    let directory = versions.join(&name);
    if !fs::symlink_metadata(&directory)?.is_dir()
        || directory.canonicalize()? != root.canonicalize()?.join(GENERATIONS).join(&name)
    {
        bail!("手机发布目录无效：{}", directory.display());
    }
    Ok(directory)
}

pub(crate) fn is_private(name: &str) -> bool {
    name.eq_ignore_ascii_case(CURRENT) || name.eq_ignore_ascii_case(GENERATIONS)
}
