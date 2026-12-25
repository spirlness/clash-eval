//! 共享类型：节点、配置、运行目录与各子命令参数。
//!
//! 这些类型由 foundation 固定，各功能单元只消费、不修改。

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Map, Value};

/// 一个节点：与 mihomo `proxies` 项一致，另可带 `_` 前缀的流水线元数据。
///
/// 用有序 map 保留字段插入顺序，行为与 Python `dict` 对齐。
pub type Node = Map<String, Value>;

/// 配置对象。`data` 是深合并后的完整配置树，`root` 是仓库根目录。
#[derive(Debug, Clone)]
pub struct Config {
    pub data: Value,
    pub source: Option<PathBuf>,
    pub root: PathBuf,
}

/// 一次运行目录（`data/runs/<YYYYMMDD-HHMM>/`）。
#[derive(Debug, Clone)]
pub struct Run {
    pub path: PathBuf,
}

// ---------------------------------------------------------------------------
// 子命令参数（与 Python argparse 的 Namespace 一一对应）
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
pub struct FetchArgs {
    pub run: Option<String>,
    pub sources: Option<String>,
    pub workers: Option<usize>,
}

#[derive(Debug, Default, Clone)]
pub struct PoolArgs {
    pub run: Option<String>,
    pub dir: Option<String>,
    pub base: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct GeoArgs {
    pub run: Option<String>,
    pub country: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ScanArgs {
    pub run: Option<String>,
    pub country: Option<String>,
    pub all: bool,
    pub no_sub: bool,
    pub limit: usize,
    pub bypass: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct VerifyArgs {
    pub run: Option<String>,
    pub limit: usize,
    pub diagnostics: bool,
    pub bypass: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct BuildPcArgs {
    pub run: Option<String>,
    pub apply: bool,
    pub no_prune: bool,
}

#[derive(Debug, Default, Clone)]
pub struct BuildPhoneArgs {
    pub run: Option<String>,
    pub out: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ServeArgs {
    pub port: Option<u16>,
    pub bind: Option<String>,
    pub dir: Option<String>,
    pub token: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct StatusArgs {
    pub check: bool,
}

#[derive(Debug, Default, Clone)]
pub struct MaintainArgs {
    pub throughput: bool,
    pub sources: Option<String>,
    pub apply: bool,
    pub run: Option<String>,
    pub bypass: Option<String>,
    pub min_interval_mins: u64,
}

#[derive(Debug, Default, Clone)]
pub struct InitArgs {
    pub force: bool,
    pub dry_run: bool,
    pub clash_dir: Option<PathBuf>,
    pub mihomo: Option<PathBuf>,
    pub mmdb: Option<PathBuf>,
}

#[derive(Debug, Default, Clone)]
pub struct DaemonArgs {
    pub serve: ServeArgs,
    pub interval_hours: Option<f64>,
    pub daily_at: Option<String>,
    pub run_on_start: bool,
    pub no_initial_run: bool,
    pub apply: bool,
    pub throughput: bool,
    pub mode: String,
    pub bypass: Option<String>,
    pub sources: Option<String>,
    pub max_runs: Option<usize>,
}

// ---------------------------------------------------------------------------
// 各模块返回的统计/结果类型
// ---------------------------------------------------------------------------

/// `parsing::parse_dir` 的统计。
#[derive(Debug, Default, Clone)]
pub struct ParseStats {
    pub files: usize,
    pub empty: usize,
    pub nodes: usize,
}

/// `sources::fetch_all` 的统计。
#[derive(Debug, Default, Clone)]
pub struct FetchStats {
    pub ok: usize,
    pub fail: usize,
    pub bytes: u64,
    pub errors: Vec<String>,
}

/// `pool::run` 的统计，字段与 `pool-stats.json` 对齐。
#[derive(Debug, Default, Clone)]
pub struct PoolInfo {
    pub files: usize,
    pub raw: usize,
    pub valid: usize,
    pub unique: usize,
    pub base: usize,
    pub new: usize,
    pub union: usize,
    pub types: BTreeMap<String, usize>,
}

/// `geo::run` 的统计。
#[derive(Debug, Default, Clone)]
pub struct GeoInfo {
    pub geo: BTreeMap<String, usize>,
    pub country: String,
}

/// 手机端选中节点：节点、标签、出口国。
#[derive(Debug, Clone)]
pub struct PhonePick {
    pub node: Node,
    pub label: String,
    pub cc: String,
}

/// `select::compose_pc` / `build_pc::build` 的统计。
#[derive(Debug, Default, Clone)]
pub struct PcInfo {
    pub surv: usize,
    pub bases: Vec<String>,
    pub new_bases: Vec<String>,
    pub dropped: Vec<String>,
    pub new_direct: Vec<String>,
    pub counts: BTreeMap<String, usize>,
    pub total: usize,
}

/// 手机端产物条目。
#[derive(Debug, Clone)]
pub struct PhoneItem {
    pub label: String,
    /// 协议类型（Python 里的 `type`）。
    pub kind: String,
    pub uri: String,
    pub desc: String,
    pub png: Option<PathBuf>,
}
