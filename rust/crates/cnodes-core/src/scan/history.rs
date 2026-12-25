use super::{
    identity_key, node_objects, nstr, read_json, retention::Retention, util, Config, Duration,
    Node, Value,
};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct RecentVerified {
    pub(super) identities: HashSet<String>,
    // 仅用于快速排除。端点相同的不同凭据仍须逐项匹配完整连接身份。
    endpoints: HashSet<String>,
    pub(super) productive: HashSet<String>,
    pub(super) slow: HashSet<String>,
}

impl RecentVerified {
    pub(super) fn matches(&self, endpoint: &str, node: &Node) -> bool {
        self.endpoints.contains(endpoint) && self.identities.contains(&identity_key(node))
    }

    #[cfg(test)]
    pub(super) fn from_nodes<'a>(nodes: impl IntoIterator<Item = &'a Node>) -> Self {
        let mut recent = Self::default();
        for node in nodes {
            recent.endpoints.insert(super::cache_key(node));
            recent.identities.insert(identity_key(node));
        }
        recent
    }
}

#[derive(Default)]
struct IdentityStats {
    successes: usize,
    total: usize,
    latest_ok: bool,
}

impl IdentityStats {
    fn record(&mut self, ok: bool) {
        if self.total == 0 {
            self.latest_ok = ok;
        }
        self.successes += usize::from(ok);
        self.total += 1;
    }

    fn qualifies(&self) -> bool {
        self.latest_ok || self.successes * 2 > self.total
    }
}

/// Recent results only influence scheduling. A selected profile is still tested again.
pub(super) fn recent_verified(cfg: &Config) -> (RecentVerified, Retention) {
    // Reconstruct from local evidence. No second copy of credentials is persisted.
    let mut records = HashMap::<String, IdentityStats>::new();
    let mut endpoints = HashSet::new();
    let mut retention = Retention::default();
    let mut productive = HashSet::new();
    let mut slow = HashSet::new();
    for run in crate::state::list_runs(cfg).into_iter().take(16) {
        let path = run.file("verified.json");
        let fresh = is_fresh_verified(&path);
        let baseline = retention.needs_baseline()
            && crate::ops::read_summary(&run)
                .ok()
                .flatten()
                .is_some_and(|s| s.is_success() && !s.preview);
        if !fresh && !baseline {
            continue;
        }
        if let Ok(nodes @ Value::Array(_)) = read_json(&path, Value::Null) {
            if baseline {
                retention.set_baseline(run.name());
            }
            for node in node_objects(nodes) {
                let ok = util::https_verified(&node);
                if baseline && ok {
                    retention.record_baseline_ok(identity_key(&node));
                }
                if !fresh {
                    continue;
                }
                if ok {
                    let cache = super::cache_key(&node);
                    if node
                        .get("_tcp_ms")
                        .and_then(Value::as_u64)
                        .is_some_and(|ms| ms >= 500)
                    {
                        slow.insert(cache.clone());
                    }
                    endpoints.insert(cache);
                    if let Some(src) = nstr(&node, "_src").filter(|s| !s.is_empty()) {
                        productive.insert(src.to_owned());
                    }
                }
                records.entry(identity_key(&node)).or_default().record(ok);
            }
        }
    }
    let identities = records
        .into_iter()
        .filter_map(|(k, stats)| stats.qualifies().then_some(k))
        .collect();
    (
        RecentVerified {
            identities,
            endpoints,
            productive,
            slow,
        },
        retention,
    )
}

fn is_fresh_verified(path: &std::path::Path) -> bool {
    path.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age <= Duration::from_secs(48 * 3600))
}
