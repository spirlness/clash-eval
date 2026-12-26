use crate::types::Config;
use anyhow::{bail, Result};

pub fn validate(cfg: &Config) -> Result<()> {
    let ports = [
        cfg.get_i64("temp_core.port", 0),
        cfg.get_i64("temp_core.mixed_port", 0),
        cfg.get_i64("phone.port", 0),
    ];
    if ports.iter().any(|p| !(1..=65535).contains(p)) {
        bail!("端口超出范围");
    }
    if ports[0] == ports[1] || ports[1] == ports[2] || ports[0] == ports[2] {
        bail!("端口冲突");
    }
    let u = url::Url::parse(&cfg.get_str("clash.controller", ""))?;
    if !matches!(u.scheme(), "http" | "https") || u.host().is_none() {
        bail!("控制器地址无效");
    }
    let tok = cfg.get_str("phone.token", "");
    if !tok.is_empty() && tok != "auto" {
        validate_phone_token(&tok)?;
    }
    Ok(())
}

pub fn validate_phone_token(raw: &str) -> Result<()> {
    if raw.is_empty()
        || raw == "."
        || raw.contains("..")
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
    {
        bail!("无效 phone.token 手机令牌");
    }
    Ok(())
}
