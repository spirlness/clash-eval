//! 免费订阅源下载。源清单格式：名称<TAB>URL，每行一个。
//!
//! 由 U2 实现。

use std::path::Path;

use anyhow::Result;

use crate::types::{Config, FetchStats};

/// 读取源清单。
pub fn load_sources(_path: &Path) -> Vec<(String, String)> {
    unimplemented!()
}

/// 并发下载全部源到 `outdir`；gzip 内容自动解压。
pub fn fetch_all(
    _cfg: &Config,
    _sources: &[(String, String)],
    _outdir: &Path,
    _workers: Option<usize>,
) -> Result<FetchStats> {
    unimplemented!()
}
