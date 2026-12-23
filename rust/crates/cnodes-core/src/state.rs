//! 运行目录（`data/runs/<时间戳>`）的创建与查找。

use std::path::PathBuf;

use anyhow::{bail, Result};

use crate::types::{Config, Run};
use crate::util::now_tag;

impl Run {
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    pub fn logs(&self) -> PathBuf {
        self.path.join("logs")
    }

    pub fn log_path(&self, command: &str) -> PathBuf {
        self.logs().join(format!("{command}.log"))
    }
}

pub fn runs_root(cfg: &Config) -> PathBuf {
    cfg.path("paths.data", Some("data"))
        .unwrap_or_else(|_| cfg.root.join("data"))
        .join("runs")
}

/// 全部运行目录，按创建时间倒序。自定义名称不影响运行顺序。
pub fn list_runs(cfg: &Config) -> Vec<Run> {
    let root = runs_root(cfg);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut runs: Vec<_> = entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let metadata = path.metadata().ok()?;
            if !metadata.is_dir() {
                return None;
            }
            let timestamp = metadata.created().or_else(|_| metadata.modified()).ok();
            Some((timestamp, Run { path }))
        })
        .collect();
    runs.sort_unstable_by(|(a_time, a_run), (b_time, b_run)| {
        b_time.cmp(a_time).then_with(|| b_run.path.cmp(&a_run.path))
    });
    runs.into_iter().map(|(_, run)| run).collect()
}

/// 校验显式运行目录标签必须为单个普通路径组件，禁止路径穿越或绝对路径。
fn validate_run_tag(tag: &str) -> Result<()> {
    use std::path::{Component, Path};
    if tag.is_empty() || tag.contains(['/', '\\', '\0']) {
        bail!("无效运行目录标签：{tag}");
    }
    let mut comps = Path::new(tag).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => bail!("无效运行目录标签：{tag}"),
    }
}

/// 新建运行目录；同名时追加 `-2`、`-3`……
pub fn new_run(cfg: &Config, tag: Option<&str>) -> Result<Run> {
    let root = runs_root(cfg);
    std::fs::create_dir_all(&root)?;
    let name = match tag {
        Some(raw) => {
            validate_run_tag(raw)?;
            raw.to_string()
        }
        None => now_tag(),
    };
    let mut path = root.join(&name);
    let mut n = 2;
    loop {
        match std::fs::create_dir(&path) {
            Ok(()) => break,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                path = root.join(format!("{name}-{n}"));
                n += 1;
            }
            Err(err) => return Err(err.into()),
        }
    }
    std::fs::create_dir(path.join("logs"))?;
    Ok(Run { path })
}

/// 取指定运行目录，默认最近一次。
pub fn get_run(cfg: &Config, name: Option<&str>) -> Result<Run> {
    if let Some(name) = name {
        let direct = PathBuf::from(name);
        if direct.exists() {
            return Ok(Run { path: direct });
        }
        let under_root = runs_root(cfg).join(name);
        if under_root.exists() {
            return Ok(Run { path: under_root });
        }
        bail!("找不到运行目录：{name}");
    }
    let runs = list_runs(cfg);
    match runs.into_iter().next() {
        Some(run) => Ok(run),
        None => bail!("还没有任何运行目录，请先执行 `cnodes.cmd fetch`"),
    }
}

/// 在所有运行目录中查找最新的指定文件。
pub fn latest_file(cfg: &Config, filename: &str, run_name: Option<&str>) -> Result<PathBuf> {
    if let Some(name) = run_name {
        let path = get_run(cfg, Some(name))?.file(filename);
        if !path.exists() {
            bail!("运行目录中缺少 {filename}");
        }
        return Ok(path);
    }
    for run in list_runs(cfg) {
        let path = run.file(filename);
        if path.exists() {
            return Ok(path);
        }
    }
    bail!("所有运行目录中都找不到 {filename}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn latest_run_is_selected_by_creation_time_even_after_a_custom_run() {
        let root = tempfile::tempdir().unwrap();
        let cfg = Config {
            data: crate::config::defaults(),
            source: None,
            root: root.path().to_path_buf(),
        };

        let manual = new_run(&cfg, Some("manual-check")).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let scheduled = new_run(&cfg, None).unwrap();

        assert_eq!(get_run(&cfg, None).unwrap().path, scheduled.path);
        assert_eq!(
            get_run(&cfg, Some("manual-check")).unwrap().path,
            manual.path
        );
    }

    #[test]
    fn new_run_rejects_traversal_and_nested_tags() {
        let root = tempfile::tempdir().unwrap();
        let cfg = Config {
            data: crate::config::defaults(),
            source: None,
            root: root.path().to_path_buf(),
        };
        for bad in ["", ".", "..", "../escape", "a/b", "a\\b", "a\0b"] {
            assert!(new_run(&cfg, Some(bad)).is_err(), "should reject {bad:?}");
        }
        if cfg!(windows) {
            assert!(new_run(&cfg, Some("C:\\temp")).is_err());
        }
    }
}
