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

/// 全部运行目录，按名称倒序（最新在前）。
pub fn list_runs(cfg: &Config) -> Vec<Run> {
    let root = runs_root(cfg);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut runs: Vec<Run> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| Run { path: entry.path() })
        .collect();
    runs.sort_by(|a, b| b.path.cmp(&a.path));
    runs
}

/// 新建运行目录；同名时追加 `-2`、`-3`……
pub fn new_run(cfg: &Config, tag: Option<&str>) -> Result<Run> {
    let root = runs_root(cfg);
    std::fs::create_dir_all(&root)?;
    let name = tag.map(|s| s.to_string()).unwrap_or_else(now_tag);
    let mut path = root.join(&name);
    let mut n = 2;
    while path.exists() {
        path = root.join(format!("{name}-{n}"));
        n += 1;
    }
    std::fs::create_dir_all(path.join("logs"))?;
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
        None => bail!("还没有任何运行目录，请先执行 `python -m cnodes fetch`"),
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
