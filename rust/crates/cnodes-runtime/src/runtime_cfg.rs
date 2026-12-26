use anyhow::{bail, Result};
pub use cnodes_domain::schema::deep_merge;
use serde_json::Value;
pub fn defaults() -> Value {
    cnodes_domain::schema::Settings::default().snapshot()
}

pub fn validate_bypass_mode(mode: &str) -> Result<()> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "disable_tun" | "off" | "auto" | "interface" | "process" | "process_rule" => Ok(()),
        _ => bail!("network.bypass_mode invalid"),
    }
}

pub fn validate_routing_mode(mode: &str) -> Result<()> {
    crate::core::RoutingMode::parse(mode).map(drop)
}

pub fn validate(cfg: &cnodes_domain::types::Config) -> Result<()> {
    cnodes_domain::validation::validate(cfg)
}
pub fn expand_vars(raw: &str) -> String {
    cnodes_domain::types::expand_vars(raw)
}
