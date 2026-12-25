use super::{identity_key, Node, Value};
use std::collections::HashSet;

// Store only aggregate counts. Connection identities may contain credentials.
#[derive(Default)]
pub(super) struct Retention {
    baseline: Option<String>,
    good: HashSet<String>,
    candidates: usize,
    selected: usize,
}

impl Retention {
    pub(super) fn needs_baseline(&self) -> bool {
        self.baseline.is_none()
    }

    pub(super) fn set_baseline(&mut self, run_name: String) {
        self.baseline = Some(run_name);
    }

    pub(super) fn record_baseline_ok(&mut self, identity: String) {
        self.good.insert(identity);
    }

    pub(super) fn record_candidates(&mut self, seen: &HashSet<String>) {
        self.candidates = self.good.intersection(seen).count();
    }

    pub(super) fn record_selected(&mut self, selected: &[Node]) {
        self.selected = self.count(selected);
    }

    #[cfg(test)]
    pub(super) fn for_test(
        baseline: Option<String>,
        good: HashSet<String>,
        candidates: usize,
        selected: usize,
    ) -> Self {
        Self {
            baseline,
            good,
            candidates,
            selected,
        }
    }

    pub(super) fn count(&self, nodes: &[Node]) -> usize {
        if self.good.is_empty() {
            return 0;
        }
        nodes
            .iter()
            .filter(|n| self.good.contains(&identity_key(n)))
            .count()
    }

    pub(super) fn record(&self, submitted: usize, accepted: usize, passed: usize) -> Value {
        let Some(base) = &self.baseline else {
            return Value::Null;
        };
        serde_json::json!({"base":base,"previous_verified":self.good.len(),
            "missing_from_candidates":self.good.len().saturating_sub(self.candidates),
            "excluded_by_budget":self.candidates.saturating_sub(self.selected),
            "tcp_failed":self.selected.saturating_sub(submitted),
            "core_rejected":submitted.saturating_sub(accepted),
            "handshake_failed":accepted.saturating_sub(passed),
            "scan_passed":passed})
    }
}
