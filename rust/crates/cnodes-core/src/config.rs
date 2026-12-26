//! 配置加载：`config/settings.yaml` 覆盖内置默认值。
//!
//! 所有相对路径都相对于仓库根目录解析（`CNODES_ROOT`，否则当前工作目录）；
//! 配置文件本身可以用 `CNODES_CONFIG` 环境变量指定。
//! 带凭据的 `settings.yaml` 不应提交或外发。

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde_json::{Map, Value};

use crate::types::Config;
use crate::util::load_yaml;

/// 与 Python `config.DEFAULTS` 完全一致的默认配置。
const DEFAULTS_JSON: &str = r#"{
  "ops": {
    "max_age_hours": 30,
    "task_prefix": "cnodes",
    "auto_prune": false,
    "keep_runs": 20,
    "keep_generations": 5,
    "keep_backups": 20
  },
  "paths": {
    "data": "data",
    "output": "output/shadowrocket",
    "coretest": "coretest",
    "backup": ""
  },
  "clash": {
    "exe": "C:\\Program Files\\Clash Verge\\verge-mihomo.exe",
    "controller": "http://127.0.0.1:9097",
    "secret": "",
    "subscription": "",
    "profile": "",
    "runtime": "",
    "test_url": "https://www.gstatic.com/generate_204",
    "tun": true
  },
  "temp_core": {
    "port": 9099,
    "secret": "",
    "switch_wait_ms": 300,
    "mixed_port": 7893,
    "routing_mode": "auto"
  },
  "geo": {
    "online_fallback": false
  },
  "network": {
    "proxy": "http://127.0.0.1:7897",
    "control_target": "1.2.3.4:443",
    "control_min_ms": 1500,
    "fetch_proxy_first": true,
    "bypass_mode": "disable_tun",
    "bind_interface": "",
    "bind_ip": ""
  },
  "fetch": {
    "backoff": false,
    "outage_guard": false,
    "outage_retries": 0,
    "outage_retry_delay_secs": 30,
    "total_timeout_ms": 0,
    "workers": 6,
    "timeout": 15,
    "max_download_bytes": 8388608,
    "max_decoded_bytes": 16777216
  },
  "scan": {
    "quality_budget": false,
    "max_profiles": 6144,
    "max_profiles_per_endpoint": 4,
    "tcp_workers": 200,
    "tcp_timeout": 2.2,
    "handshake_workers": 80,
    "refine_workers": 24,
    "exit_workers": 6,
    "exit_concurrency": 24,
    "retry_exit": true,
    "delay_timeout": 6000,
    "refine_rounds": 2
  },
  "verify": {
    "workers": 6,
    "concurrency": 16,
    "retry_transport": true,
    "max_ms": 4000,
    "top_extra": 14,
    "require": {
      "gstatic": 204,
      "google": 204,
      "cf": 200
    }
  },
  "pc": {
    "recheck_workers": 4,
    "max_bases": 4,
    "base_max_ms": 3500,
    "keep_base_max_ms": 800,
    "direct_max_ms": 4000,
    "direct_per_region": 3,
    "regions": ["US", "JP", "HK", "NL", "RO", "DE"],
    "group_regions": ["US", "JP", "HK"],
    "group_main": "🚀 精选节点",
    "group_auto": "⚡ 自动优选",
    "group_base": "🧱 链路底座"
  },
  "phone": {
    "port": 59192,
    "host": "auto",
    "token": "",
    "max_per_region": 2,
    "regions": ["HK", "US", "JP"],
    "extra_regions": ["SG", "NL", "DE", "GB", "CH", "CA", "FR", "SE", "FI"],
    "title": "Shadowrocket 节点二维码"
  }
}"#;

/// 内置默认配置树。
pub fn defaults() -> Value {
    serde_json::from_str(DEFAULTS_JSON).expect("内置默认配置必须是合法 JSON")
}

/// 深合并：`over` 覆盖 `base`，两边都是对象时递归。
pub fn deep_merge(base: &Value, over: &Value) -> Value {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out: Map<String, Value> = b.clone();
            for (key, value) in o {
                let merged = match out.get(key) {
                    Some(existing) => deep_merge(existing, value),
                    None => value.clone(),
                };
                out.insert(key.clone(), merged);
            }
            Value::Object(out)
        }
        _ => over.clone(),
    }
}

/// 读取配置；文件不存在时使用默认值。
pub fn load(path: Option<&Path>) -> Result<Config> {
    let root = std::env::var_os("CNODES_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let chosen = match path {
        Some(p) => p.to_path_buf(),
        None => std::env::var_os("CNODES_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("config").join("settings.yaml")),
    };

    if (path.is_some() || std::env::var_os("CNODES_CONFIG").is_some()) && !chosen.is_file() {
        bail!("指定配置文件不存在 {}", chosen.display())
    }
    let mut data = defaults();
    if chosen.exists() {
        let raw = load_yaml(&chosen)?;
        if !raw.is_object() {
            bail!("配置文件格式错误：{}", chosen.display());
        }
        data = deep_merge(&data, &raw);
        let cfg = Config {
            data,
            source: Some(chosen),
            root,
        };
        validate(&cfg)?;
        Ok(cfg)
    } else {
        Ok(Config {
            data,
            source: None,
            root,
        })
    }
}

impl Config {
    /// 点号访问，例如 `cfg.get("clash.exe")`。
    pub fn get(&self, dotted: &str) -> Option<&Value> {
        let mut cur = &self.data;
        for part in dotted.split('.') {
            cur = cur.get(part)?;
        }
        Some(cur)
    }

    pub fn get_str(&self, dotted: &str, default: &str) -> String {
        match self.get(dotted) {
            Some(Value::Null) | None => default.to_string(),
            Some(value) => value_to_string(value),
        }
    }

    pub fn get_i64(&self, dotted: &str, default: i64) -> i64 {
        match self.get(dotted) {
            Some(value) => value_to_i64(value).unwrap_or(default),
            None => default,
        }
    }

    pub fn get_f64(&self, dotted: &str, default: f64) -> f64 {
        match self.get(dotted) {
            Some(value) => value_to_f64(value).unwrap_or(default),
            None => default,
        }
    }

    /// 与 Python 的 `bool(value)` 一致：非空字符串/非零数字/非空容器为真。
    pub fn get_bool(&self, dotted: &str, default: bool) -> bool {
        match self.get(dotted) {
            Some(value) => truthy(value),
            None => default,
        }
    }

    pub fn get_string_list(&self, dotted: &str) -> Vec<String> {
        match self.get(dotted) {
            Some(Value::Array(items)) => items.iter().map(value_to_string).collect(),
            _ => Vec::new(),
        }
    }

    /// 解析路径配置：展开环境变量；相对路径相对仓库根。
    pub fn path(&self, dotted: &str, default: Option<&str>) -> Result<PathBuf> {
        let raw = match self.get(dotted) {
            Some(Value::Null) | None => default
                .map(|s| s.to_string())
                .ok_or_else(|| anyhow::anyhow!("缺少配置项 paths.{dotted}"))?,
            Some(value) => value_to_string(value),
        };
        let expanded = expand_vars(&raw);
        let p = PathBuf::from(expanded);
        Ok(if p.is_absolute() {
            p
        } else {
            self.root.join(p)
        })
    }

    /// 必填字符串配置，缺失或为空时报错。
    pub fn require(&self, dotted: &str) -> Result<String> {
        match self.get(dotted) {
            Some(value) if truthy(value) => Ok(value_to_string(value)),
            _ => bail!("配置缺少 {dotted}，请在 config/settings.yaml 中填写"),
        }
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
pub(crate) struct Concurrency {
    pub scan: ScanSettings,
    pub fetch: FetchSettings,
    pub verify: VerifySettings,
    pub pc: PcSettings,
}
#[derive(serde::Deserialize)]
pub(crate) struct VerifySettings {
    pub workers: u8,
    pub concurrency: usize,
}
#[derive(serde::Deserialize)]
pub(crate) struct PcSettings {
    pub recheck_workers: u8,
}
#[derive(serde::Deserialize)]
pub(crate) struct ScanSettings {
    pub tcp_workers: usize,
    pub handshake_workers: usize,
    pub refine_workers: usize,
    pub exit_workers: i64,
    pub exit_concurrency: usize,
    pub retry_exit: bool,
}
#[derive(serde::Deserialize)]
pub(crate) struct FetchSettings {
    pub workers: usize,
}
impl Config {
    pub(crate) fn concurrency(&self) -> Result<Concurrency> {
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
pub fn validate_bypass_mode(mode: &str) -> Result<()> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "disable_tun" | "off" | "auto" | "interface" | "process" | "process_rule" => Ok(()),
        _ => bail!("network.bypass_mode 仅支持 disable_tun、auto、interface、process"),
    }
}

pub fn validate_routing_mode(mode: &str) -> Result<()> {
    crate::core::RoutingMode::parse(mode).map(drop)
}

pub fn validate(cfg: &Config) -> Result<()> {
    let known = defaults();
    for (section, fields) in known.as_object().unwrap() {
        let actual = cfg
            .get(section)
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow::anyhow!("{section} 应为配置表"))?;
        for (key, value) in actual {
            let dotted = format!("{section}.{key}");
            let Some(default) = fields.get(key) else {
                eprintln!("警告 未识别配置 {dotted}");
                continue;
            };
            let valid = match default {
                Value::Bool(_) => value.is_boolean(),
                Value::String(_) => value.is_string() || (value.is_null() && default == ""),
                Value::Array(_) => value
                    .as_array()
                    .is_some_and(|a| a.iter().all(Value::is_string)),
                Value::Number(_)
                    if matches!(
                        dotted.as_str(),
                        "scan.tcp_timeout" | "network.control_min_ms" | "fetch.timeout"
                    ) =>
                {
                    value.as_f64().is_some_and(|v| {
                        (0.0..=86400000.0).contains(&v) && (v > 0.0 || key == "control_min_ms")
                    })
                }
                Value::Number(_) if key == "top_extra" => value.as_i64().is_some(),
                Value::Number(_) => value.as_u64().is_some_and(|n| n <= i64::MAX as u64),
                _ => value.is_object(),
            };
            if !valid {
                bail!("配置类型或范围错误 {dotted}")
            }
        }
    }
    for key in cfg.data.as_object().unwrap().keys() {
        if known.get(key).is_none() {
            eprintln!("警告 未识别配置组 {key}")
        }
    }
    for (key, max) in [
        ("phone.port", 65535),
        ("temp_core.port", 65535),
        ("temp_core.mixed_port", 65535),
        ("temp_core.switch_wait_ms", 300),
        ("pc.recheck_workers", 16),
        ("verify.workers", 12),
        ("verify.concurrency", 48),
        ("scan.exit_workers", 12),
        ("scan.exit_concurrency", 64),
        ("scan.tcp_workers", 1024),
        ("scan.handshake_workers", 512),
        ("scan.refine_workers", 512),
        ("fetch.workers", 128),
        ("fetch.outage_retry_delay_secs", 600),
        ("ops.max_age_hours", 876000),
        ("scan.delay_timeout", 3600000),
    ] {
        if !(1..=max).contains(&cfg.get_i64(key, 0)) {
            bail!("{key} 应在 1 到 {max} 之间")
        }
    }
    for (key, max) in [
        ("fetch.outage_retries", 10),
        ("ops.keep_runs", 1000),
        ("ops.keep_generations", 100),
        ("ops.keep_backups", 1000),
    ] {
        if !(0..=max).contains(&cfg.get_i64(key, -1)) {
            bail!("{key} 应在 0 到 {max} 之间")
        }
    }
    let limits = cfg.concurrency()?;
    if !(0..=86_400_000).contains(&cfg.get_i64("fetch.total_timeout_ms", 0)) {
        bail!("fetch.total_timeout_ms 应在 0 到 86400000 之间")
    }
    if limits.verify.workers == 0 || limits.pc.recheck_workers == 0 {
        bail!("并发数必须大于零")
    }
    let controller = url::Url::parse(&cfg.get_str("clash.controller", ""))?;
    if !matches!(controller.scheme(), "http" | "https") || controller.host().is_none() {
        bail!("clash.controller 必须为 HTTP(S) 地址")
    }
    let ports = ["temp_core.port", "temp_core.mixed_port", "phone.port"].map(|k| cfg.get_i64(k, 0));
    if ports[0] == ports[1] || ports[1] == ports[2] || ports[0] == ports[2] {
        bail!("临时内核或手机端口冲突")
    }
    if matches!(
        controller.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ) && controller
        .port_or_known_default()
        .is_some_and(|p| ports.contains(&i64::from(p)))
    {
        bail!("端口与 Clash 控制器冲突")
    }
    let phone_token = cfg.get_str("phone.token", "");
    if !phone_token.is_empty() {
        crate::phone_output::validate_phone_token(&phone_token)?;
    }
    validate_bypass_mode(&cfg.get_str("network.bypass_mode", "disable_tun"))?;
    validate_routing_mode(&cfg.get_str("temp_core.routing_mode", "auto"))?;
    let bind_ip = cfg.get_str("network.bind_ip", "");
    let bind_ip = bind_ip.trim();
    if !bind_ip.is_empty() {
        let parsed: std::net::Ipv4Addr = bind_ip
            .parse()
            .map_err(|_| anyhow::anyhow!("network.bind_ip 必须是有效的非 0.0.0.0 IPv4 地址"))?;
        if parsed.is_unspecified() {
            bail!("network.bind_ip 必须是有效的非 0.0.0.0 IPv4 地址");
        }
    }
    let bind_iface = cfg.get_str("network.bind_interface", "");
    if bind_iface.chars().any(|c| c.is_control()) {
        bail!("network.bind_interface 不能包含控制字符或换行符");
    }
    crate::verify::validate_rules(cfg)
}

#[test]
fn template_matches_builtin_defaults() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config/settings.example.yaml");
    let template = load_yaml(&path).unwrap();
    // New installs opt in to persistent credentials. Missing keys in 1.x
    // must stay distinguishable until the legacy service has been migrated.
    let mut expected = defaults();
    assert_eq!(expected["phone"]["token"], "");
    expected["phone"]["token"] = "auto".into();
    assert_eq!(template, expected);
}

#[test]
fn legacy_config_without_switch_wait_ms_loads_and_validates() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("settings.yaml");
    std::fs::write(
        &cfg_path,
        "temp_core:\n  port: 9099\n  mixed_port: 7893\n  secret: ''\n",
    )
    .unwrap();
    let cfg = load(Some(&cfg_path)).unwrap();
    validate(&cfg).unwrap();
    assert_eq!(cfg.get_i64("temp_core.switch_wait_ms", 0), 300);
    assert_eq!(cfg.get_str("temp_core.routing_mode", ""), "auto");
    assert_eq!(cfg.get_i64("scan.exit_concurrency", 0), 24);
    assert_eq!(cfg.get_i64("verify.concurrency", 0), 16);
}

#[test]
fn invalid_routing_mode_and_direct_concurrency_are_rejected() {
    let base = || Config {
        data: defaults(),
        source: None,
        root: ".".into(),
    };
    let mut cfg = base();
    cfg.data["temp_core"]["routing_mode"] = serde_json::json!("bogus");
    assert!(validate(&cfg)
        .unwrap_err()
        .to_string()
        .contains("routing_mode"));

    for (section, key, bad) in [
        ("scan", "exit_concurrency", 0),
        ("scan", "exit_concurrency", 65),
        ("verify", "concurrency", 0),
        ("verify", "concurrency", 49),
    ] {
        let mut cfg = base();
        cfg.data[section][key] = serde_json::json!(bad);
        assert!(validate(&cfg).is_err(), "{section}.{key}={bad} 应被拒绝");
    }
}

#[test]
fn fetch_total_timeout_ms_rejects_negative_and_overflow_and_guards_reset() {
    let base = || Config {
        data: defaults(),
        source: None,
        root: ".".into(),
    };
    for bad in [-1, -100, 86_400_001] {
        let mut cfg = base();
        cfg.data["fetch"]["total_timeout_ms"] = serde_json::json!(bad);
        assert!(
            validate(&cfg).is_err(),
            "fetch.total_timeout_ms={bad} 应被拒绝"
        );
    }
    for ok in [0, 500, 86_400_000] {
        let mut cfg = base();
        cfg.data["fetch"]["total_timeout_ms"] = serde_json::json!(ok);
        assert!(
            validate(&cfg).is_ok(),
            "fetch.total_timeout_ms={ok} 应被允许"
        );
    }
    let mut cfg = base();
    cfg.data["fetch"]["backoff"] = serde_json::json!(true);
    cfg.data["fetch"]["outage_guard"] = serde_json::json!(true);
    cfg.data["fetch"]["outage_retries"] = serde_json::json!(2);
    cfg.data["fetch"]["total_timeout_ms"] = serde_json::json!(1500);
    cfg.disable_fetch_guards();
    assert!(!cfg.get_bool("fetch.backoff", true));
    assert!(!cfg.get_bool("fetch.outage_guard", true));
    assert_eq!(cfg.get_i64("fetch.outage_retries", 1), 0);
    assert_eq!(cfg.get_i64("fetch.total_timeout_ms", 1), 0);
}

#[test]
fn auto_prune_and_outage_retry_ranges_are_validated() {
    let base = || Config {
        data: defaults(),
        source: None,
        root: ".".into(),
    };
    for (section, key, bad) in [
        ("fetch", "outage_retries", -1),
        ("fetch", "outage_retries", 11),
        ("fetch", "outage_retry_delay_secs", 0),
        ("fetch", "outage_retry_delay_secs", 601),
        ("ops", "keep_runs", -1),
        ("ops", "keep_runs", 1001),
        ("ops", "keep_generations", -1),
        ("ops", "keep_generations", 101),
        ("ops", "keep_backups", -1),
        ("ops", "keep_backups", 1001),
    ] {
        let mut cfg = base();
        cfg.data[section][key] = serde_json::json!(bad);
        assert!(validate(&cfg).is_err(), "{section}.{key}={bad} 应被拒绝");
    }
    for (section, key, ok) in [
        ("fetch", "outage_retries", 0),
        ("fetch", "outage_retries", 10),
        ("fetch", "outage_retry_delay_secs", 1),
        ("fetch", "outage_retry_delay_secs", 600),
        ("ops", "keep_runs", 0),
        ("ops", "keep_runs", 1000),
        ("ops", "keep_generations", 0),
        ("ops", "keep_generations", 100),
        ("ops", "keep_backups", 0),
        ("ops", "keep_backups", 1000),
    ] {
        let mut cfg = base();
        cfg.data[section][key] = serde_json::json!(ok);
        assert!(validate(&cfg).is_ok(), "{section}.{key}={ok} 应被允许");
    }
}
