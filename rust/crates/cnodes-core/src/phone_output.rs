//! Immutable phone output generations, selected by an atomically replaced pointer.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

const CURRENT: &str = ".cnodes-current";
const GENERATIONS: &str = ".cnodes-generations";
const GENERATION_PREFIX: &str = "generation-";
const TOKEN_FILE: &str = ".cnodes-token";
const MAX_KEPT_GENERATIONS: usize = 5;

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
    prune_old_generations(root, name, MAX_KEPT_GENERATIONS);
    Ok(directory)
}

/// 原子切换指针成功后按修改时间清理过期世代，绝不删除当前活动世代。
fn prune_old_generations(root: &Path, active_name: &str, keep: usize) {
    let versions = root.join(GENERATIONS);
    let Ok(entries) = fs::read_dir(&versions) else {
        return;
    };
    let mut old_dirs: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(GENERATION_PREFIX) || name == active_name {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        old_dirs.push((mtime, name, entry.path()));
    }
    old_dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let keep_others = keep.saturating_sub(1);
    for (_, _, path) in old_dirs.into_iter().skip(keep_others) {
        if let Err(err) = fs::remove_dir_all(&path) {
            crate::util::log(format!(
                "清理过期手机发布世代失败（{}）：{err}",
                path.display()
            ));
        }
    }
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
    name.eq_ignore_ascii_case(CURRENT)
        || name.eq_ignore_ascii_case(GENERATIONS)
        || name.eq_ignore_ascii_case(TOKEN_FILE)
}

/// 仅在交互终端展示完整订阅链接，避免重定向和计划任务日志保存令牌。
pub(crate) fn display_url(url: &str) -> String {
    use std::io::IsTerminal;
    if std::io::stdout().is_terminal() {
        url.to_owned()
    } else {
        redacted_url(url)
    }
}

pub(crate) fn redacted_url(url: &str) -> String {
    match url
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'))
    {
        Some((host, path)) if path.contains('/') => {
            format!(
                "http://{host}/<token>/{}",
                path.rsplit('/').next().unwrap_or_default()
            )
        }
        _ => url.to_owned(),
    }
}

/// 校验手机订阅访问令牌，确保其可安全嵌入 URL 路径段。
pub fn validate_phone_token(token: &str) -> Result<()> {
    if token.is_empty() {
        bail!("phone.token 不能为空");
    }
    if token == "."
        || token.contains("..")
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
    {
        bail!("phone.token 仅允许 ASCII 字母、数字和 - _ . ~，不能为 . 或包含 ..");
    }
    Ok(())
}

/// 解析有效手机订阅令牌；当配置为 `auto` 时使用 `paths.output` 作为令牌文件目录。
pub fn resolve_phone_token(
    cfg: &crate::types::Config,
    create_if_auto: bool,
) -> Result<Option<String>> {
    let dir = cfg.path("paths.output", Some("output/shadowrocket"))?;
    resolve_phone_token_in(cfg, &dir, create_if_auto)
}

/// 在指定发布根目录下解析手机订阅令牌（支持 `""` / `"auto"` / 显式令牌）。
pub fn resolve_phone_token_in(
    cfg: &crate::types::Config,
    output_dir: &Path,
    create_if_auto: bool,
) -> Result<Option<String>> {
    let raw = cfg.get_str("phone.token", "");
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.eq_ignore_ascii_case("auto") {
        let token_path = output_dir.join(TOKEN_FILE);
        match fs::read_to_string(&token_path) {
            Ok(existing) => {
                let trimmed = existing.trim().to_string();
                validate_phone_token(&trimmed)
                    .with_context(|| format!("无效的令牌文件 {}", token_path.display()))?;
                return Ok(Some(trimmed));
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                if !create_if_auto {
                    return Ok(None);
                }
                fs::create_dir_all(output_dir)?;
                let generated = crate::util::random_hex_token(16)?;
                // 同目录先完整写入，再以不覆盖方式发布。竞争失败者读取胜方的值。
                let mut tmp = tempfile::NamedTempFile::new_in(output_dir)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    tmp.as_file()
                        .set_permissions(fs::Permissions::from_mode(0o600))?;
                }
                tmp.write_all(generated.as_bytes())?;
                tmp.as_file().sync_all()?;
                match tmp.persist_noclobber(&token_path) {
                    Ok(_) => return Ok(Some(generated)),
                    Err(e)
                        if e.error.kind() == ErrorKind::AlreadyExists
                            || token_path.try_exists()? =>
                    {
                        let winner = fs::read_to_string(&token_path)?;
                        validate_phone_token(winner.trim())?;
                        return Ok(Some(winner.trim().to_owned()));
                    }
                    Err(e) => return Err(e.error).context("写入手机订阅令牌失败"),
                }
            }
            Err(err) => {
                return Err(err).with_context(|| format!("读取令牌文件 {}", token_path.display()));
            }
        }
    }
    validate_phone_token(&raw)?;
    Ok(Some(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;
    use crate::types::Config;

    #[test]
    fn token_is_one_url_safe_path_segment() {
        for raw in [
            "bad?query",
            "bad#fragment",
            "%2F",
            "a/b",
            "a\\b",
            ".",
            "..",
            "a..b",
            "中文",
            " x",
            "x ",
            " ",
        ] {
            assert!(validate_phone_token(raw).is_err());
            let mut data = config::defaults();
            data["phone"]["token"] = serde_json::json!(raw);
            let cfg = Config {
                data,
                source: None,
                root: ".".into(),
            };
            assert!(config::validate(&cfg).is_err());
        }
        assert!(validate_phone_token("Az09._~-").is_ok());
    }

    #[test]
    fn auto_phone_token_is_persisted_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let mut data = config::defaults();
        data["phone"]["token"] = serde_json::json!("auto");
        let cfg = Config {
            data,
            source: None,
            root: dir.path().to_path_buf(),
        };
        assert_eq!(
            resolve_phone_token_in(&cfg, dir.path(), false).unwrap(),
            None
        );
        let first = resolve_phone_token_in(&cfg, dir.path(), true)
            .unwrap()
            .expect("应生成随机令牌");
        assert_eq!(first.len(), 32);
        let second = resolve_phone_token_in(&cfg, dir.path(), false)
            .unwrap()
            .expect("应复用已持久化令牌");
        assert_eq!(first, second);
        assert!(is_private(TOKEN_FILE));
    }

    #[test]
    fn concurrent_first_use_returns_only_the_persisted_token() {
        let root = tempfile::tempdir().unwrap();
        let mut cfg = Config {
            data: config::defaults(),
            root: root.path().into(),
            source: None,
        };
        cfg.data["phone"]["token"] = "auto".into();
        for i in 0..12 {
            let dir = root.path().join(i.to_string());
            let barrier = std::sync::Barrier::new(4);
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..4)
                    .map(|_| {
                        scope.spawn(|| {
                            barrier.wait();
                            resolve_phone_token_in(&cfg, &dir, true).unwrap().unwrap()
                        })
                    })
                    .collect();
                for h in handles {
                    let token = h.join().unwrap();
                    assert!(fs::read_to_string(dir.join(TOKEN_FILE)).unwrap() == token);
                }
            });
        }
    }

    #[test]
    fn publish_prunes_old_generations_and_keeps_active() {
        let root = tempfile::tempdir().unwrap();
        let mut last = PathBuf::new();
        for i in 0..7 {
            let staging = stage(root.path()).unwrap();
            fs::write(staging.path().join("index.html"), format!("v{i}")).unwrap();
            last = publish(root.path(), staging).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let active = active_dir(root.path()).unwrap();
        assert_eq!(active, last);
        assert_eq!(fs::read_to_string(active.join("index.html")).unwrap(), "v6");
        let count = fs::read_dir(root.path().join(GENERATIONS))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .count();
        assert_eq!(count, MAX_KEPT_GENERATIONS);
    }
}
