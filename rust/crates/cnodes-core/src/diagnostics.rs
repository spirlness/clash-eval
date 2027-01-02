//! Only allowlisted fields cross the reporting boundary. Never render parser errors.
use crate::{config, schema::Settings};
use anyhow::Result;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

fn local(path: &Path) -> bool {
    for part in path.components() {
        if matches!(part, Component::ParentDir) {
            return false;
        }
        #[cfg(windows)]
        if let Component::Prefix(p) = part {
            use std::path::Prefix;
            if !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
                return false;
            }
        }
    }
    // Inspect parents first, before traversing a junction.
    for p in path
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter(|p| !p.as_os_str().is_empty())
    {
        match p.symlink_metadata() {
            Ok(m) => {
                if m.is_symlink() {
                    return false;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if m.file_attributes() & 0x400 != 0 {
                        return false;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
    }
    true
}

fn read(path: &Path) -> std::result::Result<Vec<u8>, &'static str> {
    const LIMIT: u64 = 1024 * 1024;
    if !local(path) {
        return Err("blocked");
    }
    let m = path.metadata().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "missing"
        } else {
            "unreadable"
        }
    })?;
    if !m.is_file() || m.len() > LIMIT {
        return Err("unsupported");
    }
    let mut buf = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(LIMIT + 1).read_to_end(&mut buf))
        .map_err(|_| "unreadable")?;
    if buf.len() as u64 > LIMIT {
        return Err("unsupported");
    }
    Ok(buf)
}

fn latest(dir: &Path) -> Value {
    if !local(dir) {
        return json!({"state":"blocked"});
    }
    let Some((_, path)) = fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .take(4096)
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if !local(&path) {
                return None;
            }
            let m = path.metadata().ok()?;
            m.is_dir()
                .then(|| (m.created().or_else(|_| m.modified()).ok(), path))
        })
        .max()
    else {
        return json!({"state":"unavailable"});
    };
    let bytes = match read(&path.join("summary.json")) {
        Ok(b) => b,
        Err(code) => return json!({"state":code}),
    };
    let Ok(s) = serde_json::from_slice::<Value>(&bytes) else {
        return json!({"state":"invalid"});
    };
    let phase = s["failed_stage"]
        .as_str()
        .or_else(|| s["stages"].as_array()?.last()?["name"].as_str());
    let stage = [
        "candidates",
        "recover",
        "prepare",
        "direct_prepare",
        "fetch",
        "pool",
        "geo",
        "scan",
        "verify",
        "phone",
        "pc",
        "direct_restore",
    ]
    .into_iter()
    .find(|v| Some(*v) == phase)
    .unwrap_or("unknown");
    let count = |key: &str| s["counts"][key].as_u64().filter(|n| *n <= 10_000_000);
    let status = match s["status"].as_str() {
        Some("success") => "success",
        Some("failed") => "failed",
        Some("running") => "running",
        _ => "unknown",
    };
    json!({"state": status, "stage": stage, "scanned": count("scanned"), "verified": count("verified")})
}

fn collect(root: &Path, path: &Path) -> Value {
    let mut schema = None;
    let result = read(path).and_then(|bytes| {
        let yaml: serde_yaml_ng::Value =
            serde_yaml_ng::from_slice(&bytes).map_err(|_| "invalid_yaml")?;
        schema = yaml["schema_version"]
            .as_u64()
            .filter(|n| matches!(n, 1 | 2));
        let settings = Settings::from_yaml(yaml).map_err(|_| "invalid_schema")?;
        config::checked(settings, None, root.to_owned()).map_err(|_| "invalid_config")
    });
    let cfg = result.as_ref().ok();
    let exe = cfg.map(|c| match crate::core::inspect_exe(c) {
        crate::core::ExeStatus::Found(p) => local(&p) && crate::core::is_executable_file(&p),
        _ => false,
    });
    const MAX_MMDB_BYTES: u64 = 64 * 1024 * 1024;
    let mmdb = cfg
        .and_then(|c| c.path("paths.coretest", None).ok())
        .unwrap_or_else(|| root.join("coretest"))
        .join("Country.mmdb");
    let mmdb_present = local(&mmdb)
        && mmdb
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= MAX_MMDB_BYTES)
        && crate::mmdb::CountryDb::open(&mmdb).is_ok();
    let runs = cfg
        .map(crate::state::runs_root)
        .unwrap_or_else(|| root.join("data/runs"));
    json!({
        "schema_version": 1,
        "version": env!("CARGO_PKG_VERSION"),
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "config_schema": schema,
        "config_state": result.as_ref().err().copied().unwrap_or("valid"),
        "mihomo_present": exe,
        "mmdb_present": mmdb_present,
        "latest": latest(&runs)
    })
}

pub fn run(config: Option<&Path>, json: bool, output: Option<&Path>) -> Result<()> {
    let root = std::env::var_os("CNODES_ROOT")
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir()?);
    let path = config
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CNODES_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| root.join("config").join("settings.yaml"));
    let r = collect(&root, &path);
    let body = if json {
        serde_json::to_string_pretty(&r)?
    } else {
        format!("cnodes {} | {} {} | report v1\nConfig {} (schema {})\nmihomo {} | MMDB {}\nLatest {}\n提交前请复核 / Review before sharing.",
            env!("CARGO_PKG_VERSION"),std::env::consts::OS,std::env::consts::ARCH,r["config_state"],r["config_schema"],r["mihomo_present"],r["mmdb_present"],r["latest"])
    };
    if let Some(path) = output {
        anyhow::ensure!(local(path), "blocked");
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut f = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(f, "{body}")?;
        f.flush()?;
        f.persist_noclobber(path)?;
    } else {
        writeln!(std::io::stdout().lock(), "{body}")?;
    }
    Ok(())
}
