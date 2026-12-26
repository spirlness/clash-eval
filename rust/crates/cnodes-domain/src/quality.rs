//! Eligibility shared by network verification and persisted evidence.
use crate::types::Node;
use serde_json::{Map, Value};

pub fn passes(node: &Node) -> bool {
    node.get("_https_ok").and_then(Value::as_bool) == Some(true)
}
pub fn https_ok(results: &Map<String, Value>, require: &Value) -> bool {
    require.as_object().is_some_and(|rules| {
        !rules.is_empty()
            && rules.iter().all(|(key, want)| {
                let Some(expected) = want.as_f64() else {
                    return false;
                };
                (200.0..300.0).contains(&expected)
                    && expected.fract() == 0.0
                    && results
                        .get(key)
                        .and_then(|entry| entry.get(0))
                        .and_then(Value::as_f64)
                        == Some(expected)
            })
    })
}
