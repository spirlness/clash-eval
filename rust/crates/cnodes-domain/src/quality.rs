//! Pure quality gate policy separated from network execution.

use crate::types::Node;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QualityThresholds {
    pub max_ms: i64,
    pub require_exit: bool,
}

impl Default for QualityThresholds {
    fn default() -> Self {
        Self {
            max_ms: 4000,
            require_exit: false,
        }
    }
}

pub fn passes(new_node: &Node, thresholds: QualityThresholds) -> bool {
    if new_node.get("_https_ok").and_then(|v| v.as_bool()) != Some(true) {
        return false;
    }
    if let Some(best) = new_node.get("_best").and_then(|v| v.as_i64()) {
        if best > thresholds.max_ms {
            return false;
        }
    }
    if thresholds.require_exit {
        return new_node
            .get("_exit")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.len() == 2);
    }
    true
}
