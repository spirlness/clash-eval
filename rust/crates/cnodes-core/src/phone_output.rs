//! Immutable phone output generations, selected by an atomically replaced pointer.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

const CURRENT: &str = ".cnodes-current";
const GENERATIONS: &str = ".cnodes-generations";
const GENERATION_PREFIX: &str = "generation-";
const STAGING_PREFIX: &str = "staging-";
const TOKEN_FILE: &str = ".cnodes-token";

pub(crate) fn stage(root: &Path) -> Result<tempfile::TempDir> {
    let versions = root.join(GENERATIONS);
    fs::create_dir_all(&versions)?;
    if versions.canonicalize()? != root.canonicalize()?.join(GENERATIONS) {
        bail!("手机版本目录必须位于发布根目录内：{}", versions.display());
    }
    Ok(tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .rand_bytes(16)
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
    }
    let suffix = staging
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(STAGING_PREFIX))
        .context("手机发布目录缺少版本名")?;
    let name = format!("{GENERATION_PREFIX}{suffix}");
    let directory = root.join(GENERATIONS).join(&name);
    anyhow::ensure!(!directory.try_exists()?, "手机发布版本已存在");
    fs::rename(staging.path(), &directory).context("提交手机发布目录失败")?;
    let _ = staging.keep();
    #[cfg(unix)]
    fs::File::open(root.join(GENERATIONS))?.sync_all()?;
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

pub(crate) fn is_generation_name(name: &str) -> bool {
    name.starts_with(GENERATION_PREFIX)
}

pub(crate) fn active_dir_canonical(root: &Path) -> Result<PathBuf> {
    active_dir(root)?
        .canonicalize()
        .context("无法解析活动手机发布目录")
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

/// Called only after binding the requested socket, before accepting any requests.
pub(crate) fn migrate_anonymous(
    old: &crate::types::Config,
    effective: &crate::types::Config,
    root: &Path,
    args: &crate::types::ServeArgs,
    token: &str,
) -> Result<()> {
    use crate::util::{load_yaml, write_synced, yaml_text};
    // Never write a temporary --dir/--port override back to settings.
    let _ = args;
    let source = old.source.as_ref();
    let mut update = None;
    if let Some(path) = source {
        let path = path.canonicalize()?;
        anyhow::ensure!(
            !path.starts_with(root.canonicalize()?),
            "配置不能放在订阅目录内"
        );
        let original = fs::read(&path)?;
        let mut doc = load_yaml(&path)?;
        anyhow::ensure!(
            doc.get("phone")
                .and_then(|v| v.get("token"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                == old.get_str("phone.token", ""),
            "服务配置已改变，请重新启动"
        );
        let mut backup = path.as_os_str().to_owned();
        backup.push(".pre-token.bak");
        let backup = PathBuf::from(backup);
        if !backup.try_exists()? {
            let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("配置目录无效")?)?;
            tmp.write_all(&original)?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(&backup)?;
        }
        anyhow::ensure!(
            fs::read(&backup)? == original,
            "已有不同的令牌迁移备份，请核对配置"
        );
        doc["phone"]["token"] = "auto".into();
        update = Some((path, original, yaml_text(&doc)?));
    }
    // Retrying after interruption reuses the same token and the original backup.
    crate::build_phone::refresh_subscription(effective, root, token)?;
    if let Some((path, original, updated)) = update {
        anyhow::ensure!(fs::read(&path)? == original, "迁移时配置已改变");
        write_synced(&path, updated.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;
    use crate::types::Config;

    #[test]
    fn migration_backs_up_and_refreshes_active_subscription() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("phone");
        fs::create_dir(&root)?;
        let path = temp.path().join("settings.yaml");
        let doc = "schema_version: 2\nphone:\n  token: ''\n  host: 127.0.0.1\n";
        fs::write(&path, doc)?;
        let old = config::load(Some(&path))?;
        let mut effective = old.clone();
        effective.data["phone"]["token"] = "auto".into();
        let tok = resolve_phone_token_in(&effective, &root, true)?.unwrap();
        let args = crate::types::ServeArgs::default();
        let sub = root.join("shadowrocket-sub.txt");
        fs::write(&sub, "!bad")?;
        assert!(migrate_anonymous(&old, &effective, &root, &args, &tok).is_err());
        assert_eq!(fs::read_to_string(&path)?, doc);
        assert_eq!(active_dir(&root)?, root);
        use base64::Engine;
        fs::write(
            &sub,
            base64::engine::general_purpose::STANDARD.encode("ss://fixture.invalid"),
        )?;
        fs::write(root.join("clash.yaml"), "proxies: []")?;
        migrate_anonymous(&old, &effective, &root, &args, &tok)?;
        let loaded = config::load(Some(&path))?;
        assert_eq!(loaded.get_str("phone.token", ""), "auto");
        assert_eq!(
            fs::read_to_string(temp.path().join("settings.yaml.pre-token.bak"))?,
            doc
        );
        assert_eq!(
            resolve_phone_token_in(&loaded, &root, true)?.as_deref(),
            Some(tok.as_str())
        );
        let dir = active_dir(&root)?;
        let url = crate::build_phone::sub_url_with_token(&loaded, Some(&tok));
        assert!(fs::read_to_string(dir.join("index.html"))?.contains(&url));
        let expected = crate::build_phone::qr_png(&url)?;
        assert_eq!(fs::read(dir.join("00-subscription.png"))?, expected);
        let mut zip = zip::ZipArchive::new(fs::File::open(dir.join("shadowrocket-qr.zip"))?)?;
        let mut png = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name("00-subscription.png")?, &mut png)?;
        assert_eq!(png, expected);
        assert_eq!(fs::read_to_string(dir.join("clash.yaml"))?, "proxies: []");
        Ok(())
    }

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
                settings: crate::schema::Settings::default(),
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
            settings: crate::schema::Settings::default(),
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
        let mut cfg = Config::new(config::defaults(), None, root.path().into());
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
    fn publish_preserves_other_builds_and_previous_generations() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paused = stage(root.path())?;
        fs::write(paused.path().join("index.html"), "paused")?;
        let mut published = Vec::new();
        for i in 0..7 {
            let staging = stage(root.path())?;
            fs::write(staging.path().join("index.html"), format!("v{i}"))?;
            let dir = publish(root.path(), staging)?;
            assert_eq!(active_dir(root.path())?, dir);
            published.push(dir);
        }
        let resumed = publish(root.path(), paused)?;
        assert_eq!(active_dir(root.path())?, resumed);
        assert_eq!(fs::read_to_string(resumed.join("index.html"))?, "paused");
        for (i, dir) in published.iter().enumerate() {
            assert_eq!(fs::read_to_string(dir.join("index.html"))?, format!("v{i}"));
        }
        Ok(())
    }
}
