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
    pub(super) productive: HashMap<String, u64>,
    pub(super) slow: HashSet<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct SourceContribution {
    pub(super) passed: usize,
    pub(super) tested: usize,
}

impl SourceContribution {
    pub(super) fn record(&mut self, ok: bool) {
        self.tested += 1;
        self.passed += usize::from(ok);
    }

    /// 排除仅偶发 1 次成功或通过率低于 50% 的弱源；合格源按 `passed * (passed / tested) * 1000` 赋权。
    pub(super) fn weight(self) -> u64 {
        if self.passed < 2 || self.tested == 0 || self.passed * 2 < self.tested {
            return 0;
        }
        let p = self.passed as u64;
        let t = self.tested as u64;
        p.saturating_mul(p).saturating_mul(1000) / t
    }
}

/// 根据一批历史验证记录（含失败项）计算各来源的质量权重，过滤弱源。
#[cfg(test)]
pub(super) fn source_weights<'a>(
    nodes: impl IntoIterator<Item = &'a Node>,
) -> HashMap<String, u64> {
    let mut stats = HashMap::<String, SourceContribution>::new();
    for node in nodes {
        if let Some(src) = nstr(node, "_src").filter(|s| !s.is_empty()) {
            stats
                .entry(src.to_owned())
                .or_default()
                .record(util::https_verified(node));
        }
    }
    stats
        .into_iter()
        .filter_map(|(src, c)| {
            let w = c.weight();
            (w > 0).then_some((src, w))
        })
        .collect()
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
    let mut source_stats = HashMap::<String, SourceContribution>::new();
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
                }
                if let Some(src) = nstr(&node, "_src").filter(|s| !s.is_empty()) {
                    source_stats.entry(src.to_owned()).or_default().record(ok);
                }
                records.entry(identity_key(&node)).or_default().record(ok);
            }
        }
    }
    let identities = records
        .into_iter()
        .filter_map(|(k, stats)| stats.qualifies().then_some(k))
        .collect();
    let productive = source_stats
        .into_iter()
        .filter_map(|(src, stats)| {
            let weight = stats.weight();
            (weight > 0).then_some((src, weight))
        })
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
