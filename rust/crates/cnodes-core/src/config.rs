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
    "token": "auto",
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
        if raw.get("schema_version").is_some() {
            let settings = crate::schema::Settings::load(&chosen)?;
            let cfg = Config::from_settings(settings, Some(chosen), root);
            validate(&cfg)?;
            return Ok(cfg);
        }
        data = deep_merge(&data, &raw);
        let settings = crate::schema::Settings::from_json_merged(serde_json::json!({
            "schema_version": 2,
            "ops": data["ops"], "paths": data["paths"], "clash": data["clash"],
            "temp_core": data["temp_core"], "geo": data["geo"], "network": data["network"],
            "fetch": data["fetch"], "scan": data["scan"], "verify": data["verify"],
            "pc": data["pc"], "phone": data["phone"]
        }))?;
        let cfg = Config::from_settings(settings, Some(chosen), root);
        validate(&cfg)?;
        Ok(cfg)
    } else {
        Ok(Config::from_settings(
            crate::schema::Settings::default(),
            None,
            root,
        ))
    }
}

/// Strict v2 production loader. Unversioned 1.x files must be migrated first.
pub fn load_strict_v2(path: Option<&Path>) -> Result<Config> {
    let root = std::env::var_os("CNODES_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let cfg = load(path)?;
    let explicit = path.is_some() || std::env::var_os("CNODES_CONFIG").is_some();
    let source = cfg.source.clone();
    if let Some(src) = &source {
        let raw = load_yaml(src)?;
        if raw.get("schema_version").and_then(Value::as_u64)
            != Some(u64::from(crate::schema::CURRENT_SCHEMA_VERSION))
        {
            bail!(
                "配置文件 {} 缺少 schema_version: 2；v2 要求先执行 `cnodes config migrate --apply --config <路径>`",
                src.display()
            );
        }
        // Ensure all typed values and raw map are identical.
        let mut data = defaults();
        data = deep_merge(&data, &serde_json::to_value(&cfg.settings)?);
        if let Some(obj) = data.as_object_mut() {
            obj.remove("schema_version");
        }
        return Ok(Config::from_settings(
            cfg.settings.clone(),
            Some(src.clone()),
            cfg.root.clone(),
        ));
    }
    if explicit {
        bail!("配置文件不存在，请执行 `cnodes init` 或 `cnodes config migrate`");
    }
    // Default file absent (e.g. ad-hoc `daemon --token ...`): use versioned defaults.
    Ok(Config::from_settings(
        crate::schema::Settings::default(),
        None,
        root,
    ))
}

pub fn migrate_legacy_file(path: &Path, apply: bool) -> Result<(PathBuf, String)> {
    use crate::schema::Settings;
    let raw = load_yaml(path)?;
    if raw.get("schema_version").and_then(Value::as_u64) == Some(2) {
        Settings::load(path)?;
        let s = Settings::load(path)?;
        let mut value = serde_json::to_value(&s)?;
        value["schema_version"] = Value::Number(2.into());
        let text = crate::util::yaml_text(&value)?;
        return Ok((path.to_path_buf(), text));
    }
    let merged = deep_merge(&defaults(), &raw);
    let settings: Settings = serde_json::from_value(serde_json::json!({
        "schema_version": 2,
        "ops": merged["ops"], "paths": merged["paths"], "clash": merged["clash"],
        "temp_core": merged["temp_core"], "geo": merged["geo"], "network": merged["network"],
        "fetch": merged["fetch"], "scan": merged["scan"], "verify": merged["verify"],
        "pc": merged["pc"], "phone": merged["phone"]
    }))?;
    settings.validate()?;
    let mut out = serde_json::to_value(&settings)?;
    out["schema_version"] = Value::Number(2.into());
    let text = crate::util::yaml_text(&out)?;
    if apply {
        let mut backup = path.as_os_str().to_owned();
        backup.push(".v1.bak");
        let backup = PathBuf::from(backup);
        let original = std::fs::read(path)?;
        if !backup.try_exists()? {
            std::fs::write(&backup, &original)?;
        }
        crate::util::write_synced(path, text.as_bytes())?;
    }
    Ok((path.to_path_buf(), text))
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
            .get_value(section)
            .and_then(|v| v.as_object().cloned())
            .ok_or_else(|| anyhow::anyhow!("{section} 应为配置表"))?;
        for (key, value) in &actual {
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
    assert_eq!(expected["phone"]["token"], "auto");
    expected["schema_version"] = serde_json::json!(2);
    assert_eq!(template, expected);
}

#[test]
fn legacy_config_without_switch_wait_ms_loads_and_validates() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("settings.yaml");
    std::fs::write(
        &cfg_path,
        "schema_version: 2\ntemp_core:\n  port: 9099\n  mixed_port: 7893\n  secret: ''\n",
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
    let base = || Config::new(defaults(), None, ".".into());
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
    let base = || Config::new(defaults(), None, ".".into());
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
    let base = || Config::new(defaults(), None, ".".into());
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

pub use crate::types::{
    expand_vars, truthy, Concurrency, FetchSettings, PcSettings, ScanSettings, VerifySettings,
};

#[cfg(test)]
mod typed_loader_tests {
    use super::*;
    use crate::retire::inspect_legacy_retirement;

    #[test]
    fn production_loader_enforces_schema_v2_and_rejects_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.yaml");
        std::fs::write(
            &path,
            "phone:\n  port: 59871\ntemp_core:\n  port: 59872\n  mixed_port: 59873\n",
        )
        .unwrap();
        let cfg = load(Some(&path)).unwrap();
        assert_eq!(cfg.get_i64("phone.port", 0), 59871);
        assert_eq!(cfg.get_str("phone.token", ""), "auto");

        std::fs::write(&path, "phone:\n  unknown_key: 1\n").unwrap();
        assert!(load(Some(&path)).is_err());

        std::fs::write(
            &path,
            "phone:\n  port: 59871\ntemp_core:\n  port: 59872\n  mixed_port: 59873\n",
        )
        .unwrap();
        assert!(
            load(Some(&path)).is_ok(),
            "1.x unversioned files stay compatible"
        );
    }

    #[test]
    fn retire_check_blocks_pending_transaction_and_allows_clean_tree() {
        let dir = tempfile::tempdir().unwrap();
        let mut data = defaults();
        data["paths"]["data"] = serde_json::json!(dir.path().to_string_lossy());
        let cfg = Config {
            data,
            source: None,
            root: dir.path().to_path_buf(),
            settings: crate::schema::Settings::default(),
        };
        assert_eq!(
            inspect_legacy_retirement(dir.path(), &cfg)["safe_to_retire"],
            true
        );
        let b = dir.path().join("backups/b1");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("apply-journal.json"), "{\"state\":\"pending\"}").unwrap();
        let report = inspect_legacy_retirement(dir.path(), &cfg);
        assert_eq!(report["safe_to_retire"], false);
        assert_eq!(report["pending_transaction_dirs_count"], 1);
    }
}
