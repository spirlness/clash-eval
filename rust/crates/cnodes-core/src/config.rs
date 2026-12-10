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
    "task_prefix": "cnodes"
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
    "secret": "x",
    "mixed_port": 7893
  },
  "network": {
    "proxy": "http://127.0.0.1:7897",
    "control_target": "1.2.3.4:443",
    "control_min_ms": 1500,
    "fetch_proxy_first": true
  },
  "fetch": {
    "workers": 6,
    "timeout": 30
  },
  "subs_check": {
    "enabled": false,
    "exe": "",
    "workdir": "",
    "timeout_seconds": 900,
    "concurrent": 50,
    "success_limit": 300,
    "node_types": ["ss", "vmess", "vless", "trojan", "hysteria2", "tuic"],
    "check_timeout_ms": 5000,
    "alive_test_url": "https://www.gstatic.com/generate_204",
    "listen_port": 18199,
    "sub_urls_concurrent": 20,
    "sub_urls_retry": 1
  },
  "scan": {
    "tcp_workers": 200,
    "tcp_timeout": 2.2,
    "handshake_workers": 80,
    "refine_workers": 24,
    "delay_timeout": 6000,
    "refine_rounds": 2
  },
  "verify": {
    "max_ms": 4000,
    "top_extra": 14,
    "require": {
      "gstatic": 204,
      "google": 204,
      "cf": 200
    }
  },
  "pc": {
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

    let mut data = defaults();
    if chosen.exists() {
        let raw = load_yaml(&chosen)?;
        if !raw.is_object() {
            bail!("配置文件格式错误：{}", chosen.display());
        }
        data = deep_merge(&data, &raw);
        Ok(Config {
            data,
            source: Some(chosen),
            root,
        })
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
