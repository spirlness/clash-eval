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
    pub settings: crate::schema::Settings,
    pub source: Option<PathBuf>,
    pub root: PathBuf,
}

impl Config {
    pub fn new(data: Value, source: Option<PathBuf>, root: PathBuf) -> Self {
        let mut full = data.clone();
        if let Some(obj) = full.as_object_mut() {
            obj.insert(
                "schema_version".into(),
                Value::Number(crate::schema::CURRENT_SCHEMA_VERSION.into()),
            );
        }
        let settings = crate::schema::Settings::from_json_merged(full.clone()).unwrap_or_default();
        Self {
            data: full,
            settings,
            source,
            root,
        }
    }

    pub fn from_settings(
        settings: crate::schema::Settings,
        source: Option<PathBuf>,
        root: PathBuf,
    ) -> Self {
        let mut value = serde_json::to_value(&settings).expect("settings serialize");
        if let Some(obj) = value.as_object_mut() {
            obj.remove("schema_version");
        }
        Self {
            data: value,
            settings,
            source,
            root,
        }
    }

    pub fn sync_data(&mut self) {
        self.data = serde_json::to_value(&self.settings).expect("settings serialize");
        if let Some(obj) = self.data.as_object_mut() {
            obj.remove("schema_version");
        }
    }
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

use anyhow::{bail, Result};

impl Config {
    pub fn get_value(&self, dotted: &str) -> Option<Value> {
        let mut val = serde_json::to_value(&self.settings).expect("settings serialize");
        if let Some(obj) = val.as_object_mut() {
            obj.remove("schema_version");
        }
        let merged = overlay_data_diff(&val, &self.data);
        let mut cur = &merged;
        for part in dotted.split('.') {
            cur = cur.get(part)?;
        }
        Some(cur.clone())
    }

    pub fn get_str(&self, dotted: &str, default: &str) -> String {
        match self.get_value(dotted) {
            Some(Value::Null) | None => default.to_string(),
            Some(value) => value_to_string(&value),
        }
    }

    pub fn get_i64(&self, dotted: &str, default: i64) -> i64 {
        match self.get_value(dotted) {
            Some(value) => value_to_i64(&value).unwrap_or(default),
            None => default,
        }
    }

    pub fn get_f64(&self, dotted: &str, default: f64) -> f64 {
        match self.get_value(dotted) {
            Some(value) => value_to_f64(&value).unwrap_or(default),
            None => default,
        }
    }

    pub fn get_bool(&self, dotted: &str, default: bool) -> bool {
        match self.get_value(dotted) {
            Some(value) => truthy(&value),
            None => default,
        }
    }

    pub fn get_string_list(&self, dotted: &str) -> Vec<String> {
        match self.get_value(dotted) {
            Some(Value::Array(items)) => items.iter().map(value_to_string).collect(),
            _ => Vec::new(),
        }
    }

    pub fn path(&self, dotted: &str, default: Option<&str>) -> Result<PathBuf> {
        let raw = match self.get_value(dotted) {
            Some(Value::Null) | None => default
                .map(|s| s.to_string())
                .ok_or_else(|| anyhow::anyhow!("缺少配置项 paths.{dotted}"))?,
            Some(value) => value_to_string(&value),
        };
        let expanded = expand_vars(&raw);
        let p = PathBuf::from(expanded);
        Ok(if p.is_absolute() {
            p
        } else {
            self.root.join(p)
        })
    }

    pub fn require(&self, dotted: &str) -> Result<String> {
        match self.get_value(dotted) {
            Some(value) if truthy(&value) => Ok(value_to_string(&value)),
            _ => bail!("配置缺少 {dotted}，请在 config/settings.yaml 中填写"),
        }
    }
}

fn overlay_data_diff(base: &Value, over: &Value) -> Value {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out = b.clone();
            for (k, v) in o {
                if let Some(bv) = b.get(k) {
                    out.insert(k.clone(), overlay_data_diff(bv, v));
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            Value::Object(out)
        }
        _ => over.clone(),
    }
}

/// Python 真值语义。
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        other => other.to_string(),
    }
}

fn value_to_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| s.trim().parse::<f64>().ok().map(|f| f as i64)),
        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
        _ => None,
    }
}

fn value_to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// 展开 `%NAME%` 与 `$NAME` / `${NAME}` 形式的环境变量。
pub fn expand_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' {
            if let Some(end) = chars[i + 1..].iter().position(|c| *c == '%') {
                let name: String = chars[i + 1..i + 1 + end].iter().collect();
                if let Some(value) = std::env::var_os(&name) {
                    out.push_str(&value.to_string_lossy());
                    i += end + 2;
                    continue;
                }
            }
        } else if chars[i] == '$' {
            let (name, consumed) = if chars.get(i + 1) == Some(&'{') {
                match chars[i + 2..].iter().position(|c| *c == '}') {
                    Some(end) => (
                        chars[i + 2..i + 2 + end].iter().collect::<String>(),
                        end + 3,
                    ),
                    None => (String::new(), 1),
                }
            } else {
                let mut j = i + 1;
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                (chars[i + 1..j].iter().collect::<String>(), j - i)
            };
            if !name.is_empty() {
                if let Some(value) = std::env::var_os(&name) {
                    out.push_str(&value.to_string_lossy());
                    i += consumed;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[derive(serde::Deserialize)]
pub struct Concurrency {
    pub scan: ScanSettings,
    pub fetch: FetchSettings,
    pub verify: VerifySettings,
    pub pc: PcSettings,
}
#[derive(serde::Deserialize)]
pub struct VerifySettings {
    pub workers: u8,
    pub concurrency: usize,
}
#[derive(serde::Deserialize)]
pub struct PcSettings {
    pub recheck_workers: u8,
}
#[derive(serde::Deserialize)]
pub struct ScanSettings {
    pub tcp_workers: usize,
    pub handshake_workers: usize,
    pub refine_workers: usize,
    pub exit_workers: i64,
    pub exit_concurrency: usize,
    pub retry_exit: bool,
}
#[derive(serde::Deserialize)]
pub struct FetchSettings {
    pub workers: usize,
}
impl Config {
    pub fn concurrency(&self) -> Result<Concurrency> {
        Ok(<Concurrency as serde::Deserialize>::deserialize(
            &self.data,
        )?)
    }

    /// 显式关闭订阅下载退避、故障熔断、断网重试与共享超时，强制完整尝试所有源。
    pub fn disable_fetch_guards(&mut self) {
        self.data["fetch"]["backoff"] = false.into();
        self.data["fetch"]["outage_guard"] = false.into();
        self.data["fetch"]["outage_retries"] = 0.into();
        self.data["fetch"]["total_timeout_ms"] = 0.into();
    }
}
