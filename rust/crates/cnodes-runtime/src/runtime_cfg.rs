use anyhow::{bail, Result};
use serde_json::{Map, Value};

pub const DEFAULTS_JSON: &str = include_str!("defaults.json");

pub fn defaults() -> Value {
    serde_json::from_str(DEFAULTS_JSON).expect("defaults json")
}

pub fn deep_merge(base: &Value, over: &Value) -> Value {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out: Map<String, Value> = b.clone();
            for (k, v) in o {
                let merged = match out.get(k) {
                    Some(e) => deep_merge(e, v),
                    None => v.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        _ => over.clone(),
    }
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
