//! Versioned strong-typed settings for the v2 configuration contract.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CURRENT_SCHEMA_VERSION: u32 = 2;

use crate::validation::validate_phone_token as validate_token;

pub fn deep_merge(base: &Value, over: &Value) -> Value {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out = b.clone();
            for (k, v) in o {
                let merged = match out.get(k) {
                    Some(existing) => deep_merge(existing, v),
                    None => v.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        _ => over.clone(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub schema_version: u32,
    pub ops: Ops,
    pub paths: Paths,
    pub clash: Clash,
    pub temp_core: TempCore,
    pub geo: Geo,
    pub network: Network,
    pub fetch: Fetch,
    pub scan: Scan,
    pub verify: Verify,
    pub pc: Pc,
    pub phone: Phone,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Ops {
    pub max_age_hours: u64,
    pub task_prefix: String,
    pub auto_prune: bool,
    pub keep_runs: u64,
    pub keep_generations: u64,
    pub keep_backups: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    pub data: String,
    pub output: String,
    pub coretest: String,
    pub backup: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Clash {
    pub exe: String,
    pub controller: String,
    pub secret: String,
    pub subscription: String,
    pub profile: String,
    pub runtime: String,
    pub test_url: String,
    pub tun: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TempCore {
    pub port: u16,
    pub secret: String,
    pub switch_wait_ms: u64,
    pub mixed_port: u16,
    pub routing_mode: RoutingMode,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RoutingMode {
    Auto,
    Direct,
    Global,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Geo {
    pub online_fallback: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Network {
    pub proxy: String,
    pub control_target: String,
    pub control_min_ms: f64,
    pub fetch_proxy_first: bool,
    pub bypass_mode: BypassMode,
    pub bind_interface: String,
    pub bind_ip: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BypassMode {
    #[serde(alias = "off")]
    DisableTun,
    Auto,
    Interface,
    #[serde(alias = "process_rule")]
    Process,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Fetch {
    pub backoff: bool,
    pub outage_guard: bool,
    pub outage_retries: u32,
    pub outage_retry_delay_secs: u64,
    pub total_timeout_ms: u64,
    pub workers: usize,
    pub timeout: f64,
    pub max_download_bytes: u64,
    pub max_decoded_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Scan {
    pub quality_budget: bool,
    pub max_profiles: usize,
    pub max_profiles_per_endpoint: usize,
    pub tcp_workers: usize,
    pub tcp_timeout: f64,
    pub handshake_workers: usize,
    pub refine_workers: usize,
    pub exit_workers: usize,
    pub exit_concurrency: usize,
    pub retry_exit: bool,
    pub delay_timeout: u64,
    pub refine_rounds: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Verify {
    pub workers: usize,
    pub concurrency: usize,
    pub retry_transport: bool,
    pub max_ms: u64,
    pub top_extra: i64,
    pub require: BTreeMap<String, u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Pc {
    pub recheck_workers: usize,
    pub max_bases: usize,
    pub base_max_ms: u64,
    pub keep_base_max_ms: u64,
    pub direct_max_ms: u64,
    pub direct_per_region: usize,
    pub regions: Vec<String>,
    pub group_regions: Vec<String>,
    pub group_main: String,
    pub group_auto: String,
    pub group_base: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Phone {
    pub port: u16,
    pub host: String,
    pub token: String,
    pub max_per_region: usize,
    pub regions: Vec<String>,
    pub extra_regions: Vec<String>,
    pub title: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            ops: Ops {
                max_age_hours: 30,
                task_prefix: "cnodes".into(),
                auto_prune: false,
                keep_runs: 20,
                keep_generations: 5,
                keep_backups: 20,
            },
            paths: Paths {
                data: "data".into(),
                output: "output/shadowrocket".into(),
                coretest: "coretest".into(),
                backup: String::new(),
            },
            clash: Clash {
                exe: r"C:\Program Files\Clash Verge\verge-mihomo.exe".into(),
                controller: "http://127.0.0.1:9097".into(),
                secret: String::new(),
                subscription: String::new(),
                profile: String::new(),
                runtime: String::new(),
                test_url: "https://www.gstatic.com/generate_204".into(),
                tun: true,
            },
            temp_core: TempCore {
                port: 9099,
                secret: String::new(),
                switch_wait_ms: 300,
                mixed_port: 7893,
                routing_mode: RoutingMode::Auto,
            },
            geo: Geo {
                online_fallback: false,
            },
            network: Network {
                proxy: "http://127.0.0.1:7897".into(),
                control_target: "1.2.3.4:443".into(),
                control_min_ms: 1500.0,
                fetch_proxy_first: true,
                bypass_mode: BypassMode::DisableTun,
                bind_interface: String::new(),
                bind_ip: String::new(),
            },
            fetch: Fetch {
                backoff: false,
                outage_guard: false,
                outage_retries: 0,
                outage_retry_delay_secs: 30,
                total_timeout_ms: 0,
                workers: 6,
                timeout: 15.0,
                max_download_bytes: 8_388_608,
                max_decoded_bytes: 16_777_216,
            },
            scan: Scan {
                quality_budget: false,
                max_profiles: 6144,
                max_profiles_per_endpoint: 4,
                tcp_workers: 200,
                tcp_timeout: 2.2,
                handshake_workers: 80,
                refine_workers: 24,
                exit_workers: 6,
                exit_concurrency: 24,
                retry_exit: true,
                delay_timeout: 6000,
                refine_rounds: 2,
            },
            verify: Verify {
                workers: 6,
                concurrency: 16,
                retry_transport: true,
                max_ms: 4000,
                top_extra: 14,
                require: BTreeMap::from([
                    ("cf".into(), 200),
                    ("google".into(), 204),
                    ("gstatic".into(), 204),
                ]),
            },
            pc: Pc {
                recheck_workers: 4,
                max_bases: 4,
                base_max_ms: 3500,
                keep_base_max_ms: 800,
                direct_max_ms: 4000,
                direct_per_region: 3,
                regions: ["US", "JP", "HK", "NL", "RO", "DE"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                group_regions: ["US", "JP", "HK"].into_iter().map(str::to_owned).collect(),
                group_main: "🚀 精选节点".into(),
                group_auto: "⚡ 自动优选".into(),
                group_base: "🧱 链路底座".into(),
            },
            phone: Phone {
                port: 59192,
                host: "auto".into(),
                token: "auto".into(),
                max_per_region: 2,
                regions: ["HK", "US", "JP"].into_iter().map(str::to_owned).collect(),
                extra_regions: ["SG", "NL", "DE", "GB", "CH", "CA", "FR", "SE", "FI"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                title: "Shadowrocket 节点二维码".into(),
            },
        }
    }
}

impl Settings {
    pub fn snapshot(&self) -> Value {
        let mut v = serde_json::to_value(self).expect("settings serialize");
        v.as_object_mut().unwrap().remove("schema_version");
        v
    }
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("读取配置 {}", path.display()))?;
        let value: serde_yaml_ng::Value =
            serde_yaml_ng::from_slice(&bytes).context("配置文件 YAML 语法错误")?;
        Self::from_yaml(value)
    }

    pub fn from_yaml(value: serde_yaml_ng::Value) -> Result<Self> {
        Self::from_json(serde_json::to_value(value)?)
    }

    pub fn from_json(json: Value) -> Result<Self> {
        let version = json
            .get("schema_version")
            .and_then(Value::as_u64)
            .context(
                "缺少整数 schema_version（旧版 1.x 配置请先执行 cnodes config migrate 预览，再加 --apply 迁移）",
            )?;
        if version != u64::from(CURRENT_SCHEMA_VERSION) {
            if version == 1 {
                bail!(
                    "不支持的 schema_version 1（当前支持 {CURRENT_SCHEMA_VERSION}；请执行 cnodes config migrate --apply 迁移并保留 .v1.bak 备份）"
                );
            } else if version > u64::from(CURRENT_SCHEMA_VERSION) {
                bail!(
                    "不支持的 schema_version {version}（当前支持 {CURRENT_SCHEMA_VERSION}；当前 cnodes 版本较旧，请升级程序或按 docs/UPGRADE.md 回退）"
                );
            } else {
                bail!("不支持的 schema_version {version}（当前支持 {CURRENT_SCHEMA_VERSION}）");
            }
        }
        Self::from_json_merged(json)
    }

    pub fn from_json_merged(json: Value) -> Result<Self> {
        let base = serde_json::to_value(Self::default())?;
        let json = deep_merge(&base, &json);
        let settings: Self =
            serde_json::from_value(json).context("配置字段类型错误或包含未知字段")?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            bail!("schema_version 必须为 {CURRENT_SCHEMA_VERSION}");
        }
        if !(1..=64).contains(&self.fetch.workers)
            || !(1..=1024).contains(&self.scan.tcp_workers)
            || !(1..=12).contains(&self.verify.workers)
            || !(1..=48).contains(&self.verify.concurrency)
            || !(1..=64).contains(&self.scan.exit_concurrency)
            || !(1..=12).contains(&self.scan.exit_workers)
        {
            bail!("并发配置超出允许范围");
        }
        if self.fetch.max_download_bytes == 0 {
            bail!("下载上限必须大于零");
        }
        if self.fetch.outage_retries > 10 {
            bail!("fetch.outage_retries 不能超过 10");
        }
        if self.fetch.total_timeout_ms > 86_400_000 {
            bail!("fetch.total_timeout_ms 超出范围");
        }
        if self.fetch.timeout <= 0.0 || self.fetch.timeout > 86_400.0 {
            bail!("fetch.timeout 应在 0 到 86400 秒之间");
        }
        if self.network.control_min_ms < 0.0 || self.network.control_min_ms > 86_400_000.0 {
            bail!("network.control_min_ms 超出范围");
        }
        if self.verify.top_extra < 0 {
            bail!("verify.top_extra 不能为负数");
        }
        let controller =
            url::Url::parse(&self.clash.controller).context("clash.controller 不是有效 URL")?;
        if !matches!(controller.scheme(), "http" | "https") || controller.host().is_none() {
            bail!("clash.controller 必须为 HTTP(S) 地址");
        }
        let ports = [
            self.temp_core.port,
            self.temp_core.mixed_port,
            self.phone.port,
        ];
        if ports[0] == 0 || ports[1] == 0 || ports[2] == 0 {
            bail!("端口不能为 0");
        }
        if ports[0] == ports[1] || ports[1] == ports[2] || ports[0] == ports[2] {
            bail!("临时内核或手机端口冲突");
        }
        if matches!(
            controller.host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]")
        ) && controller
            .port_or_known_default()
            .is_some_and(|p| ports.contains(&p))
        {
            bail!("端口与 Clash 控制器冲突");
        }
        if !self.phone.token.is_empty() && self.phone.token != "auto" {
            validate_token(&self.phone.token)?;
        }
        if !self.network.bind_ip.trim().is_empty() {
            let ip: std::net::Ipv4Addr = self
                .network
                .bind_ip
                .trim()
                .parse()
                .context("network.bind_ip 必须是有效 IPv4 地址")?;
            if ip.is_unspecified() {
                bail!("network.bind_ip 不能是 0.0.0.0");
            }
        }
        if self.network.bind_interface.chars().any(char::is_control) {
            bail!("network.bind_interface 不能包含控制字符");
        }
        if self.verify.require.is_empty() {
            bail!("verify.require 不能为空");
        }
        if self.pc.regions.is_empty() || self.phone.regions.is_empty() {
            bail!("pc.regions 和 phone.regions 不能为空");
        }
        Ok(())
    }

    pub fn resolve_path(&self, root: &Path, relative: &str) -> PathBuf {
        let path = Path::new(relative);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml_value(settings: &Settings) -> serde_yaml_ng::Value {
        let json = serde_json::to_value(settings).unwrap();
        serde_yaml_ng::to_value(json).unwrap()
    }

    #[test]
    fn defaults_round_trip_and_pass_validation() {
        let defaults = Settings::default();
        defaults.validate().unwrap();
        let loaded = Settings::from_yaml(yaml_value(&defaults)).unwrap();
        assert_eq!(loaded, defaults);
    }

    #[test]
    fn rejects_legacy_unversioned_unknown_and_wrong_type_settings() {
        let mut legacy = yaml_value(&Settings::default());
        legacy["schema_version"] = serde_yaml_ng::Value::Null;
        let mut map = match legacy {
            serde_yaml_ng::Value::Mapping(mut m) => {
                m.remove(serde_yaml_ng::Value::String("schema_version".into()));
                serde_yaml_ng::Value::Mapping(m)
            }
            other => other,
        };
        assert!(Settings::from_yaml(map.clone())
            .unwrap_err()
            .to_string()
            .contains("schema_version"));
        if let serde_yaml_ng::Value::Mapping(m) = &mut map {
            m.insert(
                serde_yaml_ng::Value::String("schema_version".into()),
                serde_yaml_ng::Value::Number(1.into()),
            );
        }
        assert!(Settings::from_yaml(map).is_err());

        let mut unknown = serde_json::to_value(Settings::default()).unwrap();
        unknown["phone"]["typo"] = serde_json::json!(1);
        let yaml: serde_yaml_ng::Value = serde_yaml_ng::to_value(unknown).unwrap();
        assert!(Settings::from_yaml(yaml).is_err());

        let mut wrong = serde_json::to_value(Settings::default()).unwrap();
        wrong["phone"]["port"] = serde_json::json!("59192");
        let yaml: serde_yaml_ng::Value = serde_yaml_ng::to_value(wrong).unwrap();
        assert!(Settings::from_yaml(yaml).is_err());
    }

    #[test]
    fn rejects_port_collisions_and_bad_tokens() {
        let mut s = Settings::default();
        s.phone.port = s.temp_core.port;
        assert!(s.validate().is_err());
        s.phone.port = 59192;
        s.phone.token = "bad token".into();
        assert!(s.validate().is_err());
    }

    #[test]
    fn schema_version_errors_guide_migration_or_upgrade() {
        let mut base = serde_json::to_value(Settings::default()).unwrap();
        base.as_object_mut().unwrap().remove("schema_version");
        let missing = Settings::from_json(base.clone()).unwrap_err().to_string();
        assert!(
            missing.contains("schema_version") && missing.contains("config migrate"),
            "{missing}"
        );

        base["schema_version"] = serde_json::json!(1);
        let v1 = Settings::from_json(base.clone()).unwrap_err().to_string();
        assert!(
            v1.contains("schema_version 1") && v1.contains("config migrate"),
            "{v1}"
        );

        base["schema_version"] = serde_json::json!(3);
        let v3 = Settings::from_json(base).unwrap_err().to_string();
        assert!(
            v3.contains("schema_version 3") && v3.contains("UPGRADE.md"),
            "{v3}"
        );
    }
}
