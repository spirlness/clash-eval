//! Byte compatibility with the previously frozen JSON inputs and identity ordering.
use anyhow::{Context, Result};
use cnodes_core::util::{value_f64, value_string};
use ring::digest::{digest, SHA256};
use serde_json::{json, Value};
use std::{fmt::Write, fs, path::Path};

pub const LEGACY_EXIT_DIGEST: &str =
    "926df984d8f140e27da12491979ecdd866306395fbea2c35b59355ba2c84592f";
pub const EXIT_DIGEST: &str = "649632d92a91a75715688b98cc6f7f135f1e441d4422cb0ce2f44b200310668e";
pub const EXIT_DIGEST_20261226: &str =
    "5d984acb45df1bb91a9ee81cb785aef742d583f275ede3c22eef70c5a1c490d3";
pub const EXIT_DIGEST_20261228: &str =
    "207080f9c272f699f010cc4e6158475a3deb6e7bfedcd444eb22edf27b6d12c4";
pub fn is_registered_exit_digest(value: &str) -> bool {
    matches!(
        value,
        LEGACY_EXIT_DIGEST | EXIT_DIGEST | EXIT_DIGEST_20261226 | EXIT_DIGEST_20261228
    )
}
pub const SITES: [(&str, u16); 3] = [("gstatic", 204), ("google", 204), ("cf", 200)];

pub fn read(path: impl AsRef<Path>) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub fn nodes(path: impl AsRef<Path>) -> Result<Vec<Value>> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

pub fn sha(bytes: &[u8]) -> String {
    hex(digest(&SHA256, bytes).as_ref())
}

pub fn country(node: &Value) -> Option<&str> {
    node["_exit"]
        .as_str()
        .filter(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_uppercase()))
}

pub fn endpoint(node: &Value) -> Option<(String, i64)> {
    let server = node
        .get("server")
        .map(value_string)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if server.is_empty() {
        return None;
    }
    let port = value_f64(&node["port"])
        .filter(|p| p.is_finite())
        .unwrap_or_default() as i64;
    Some((server, port))
}

// Historical JSON used sorted keys and a space after each separator. The fixture
// format instead uses two-space indentation and literal UTF-8. Both include
// nested protocol options, so sorting just the top level changes the sample.
fn encode(value: &Value, out: &mut String, indent: Option<usize>) {
    let next = indent.map(|n| n + 2);
    let newline = |s: &mut String, n: Option<usize>| {
        if let Some(n) = n {
            s.push('\n');
            s.extend(std::iter::repeat_n(' ', n));
        }
    };
    if value.is_object() {
        out.push('{');
    }
    if value.is_array() {
        out.push('[');
    }
    let mut item = |i, key: Option<&str>, v: &Value| {
        if i != 0 {
            out.push(',');
            if indent.is_none() {
                out.push(' ');
            }
        }
        newline(out, next);
        if let Some(k) = key {
            out.push_str(&serde_json::to_string(k).unwrap());
            out.push_str(": ");
        }
        encode(v, out, next);
    };
    match value {
        Value::Object(map) => {
            for (i, (key, v)) in map.iter().enumerate() {
                item(i, Some(key), v);
            }
            if !map.is_empty() {
                newline(out, indent);
            }
            out.push('}');
        }
        Value::Array(values) => {
            for (i, v) in values.iter().enumerate() {
                item(i, None, v);
            }
            if !values.is_empty() {
                newline(out, indent);
            }
            out.push(']');
        }
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap();
            if f != 0.0 && !(1e-4..1e16).contains(&f.abs()) {
                let text = format!("{f:e}");
                let (base, exp) = text.split_once('e').unwrap();
                write!(out, "{base}e{:+03}", exp.parse::<i32>().unwrap()).unwrap();
            } else {
                write!(out, "{f:?}").unwrap();
            }
        }
        _ => write!(out, "{value}").unwrap(),
    }
}

pub fn frozen_bytes(mut rows: Value) -> Vec<u8> {
    rows.sort_all_objects();
    let mut out = String::new();
    encode(&rows, &mut out, Some(0));
    out.push('\n');
    out.into_bytes()
}

pub fn identity(node: &Value) -> Result<String> {
    let mut clean = node.as_object().context("invalid node")?.clone();
    clean.retain(|k, _| !k.starts_with('_') && k != "name");
    let server = clean
        .get("server")
        .map(value_string)
        .unwrap_or_default()
        .to_lowercase();
    clean.insert("server".into(), json!(server));
    let port = value_f64(&node["port"])
        .filter(|p| p.is_finite())
        .unwrap_or_default() as i64;
    clean.insert("port".into(), json!(port));
    if let Some(Value::String(uuid)) = clean.get_mut("uuid") {
        uuid.make_ascii_lowercase();
    }
    if matches!(node["type"].as_str(), Some("trojan" | "vless" | "vmess"))
        && node["network"] == "tcp"
    {
        clean.remove("network");
    }
    let mut data = Value::Object(clean);
    data.sort_all_objects();
    let mut text = String::new();
    encode(&data, &mut text, None);
    let mut ascii = String::with_capacity(text.len());
    for unit in text.encode_utf16() {
        if unit < 127 {
            ascii.push(unit as u8 as char);
        } else {
            write!(ascii, "\\u{unit:04x}").unwrap();
        }
    }
    Ok(sha(ascii.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_identity_matches_historical_hashes() {
        let a = json!({"type":"vless","server":"Host.Example","port":"443","uuid":"ABC",
                       "network":"tcp","name":"first","_best":123});
        let mut b = json!({"type":"vless","server":"host.example","port":443,"uuid":"abc"});
        assert_eq!(identity(&a).unwrap(), identity(&b).unwrap());
        assert_eq!(
            identity(&a).unwrap(),
            "6fa930330794c17d78256aa38871841bbe2e429cd0fd3b23f878046a1cec601e"
        );
        b["uuid"] = json!("different");
        assert_ne!(identity(&a).unwrap(), identity(&b).unwrap());
        let unicode = json!({"server":"例子.测试","port":443.7,"opts":["中🙂\n",1e-7,1.0,{"a":true,"A":"🇨🇳"}]});
        assert_eq!(
            identity(&unicode).unwrap(),
            "a51a86a337253d8ac77bc12a0fcc6b8424d532a2e9d5beeb960087017c6081d1"
        );
    }
}
