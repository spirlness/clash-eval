use super::{
    endpoint_key, identity_key, node_objects, nstr, read_json, util, Config, Duration, Node, Value,
};
use std::{
    collections::{hash_map::DefaultHasher, HashMap, HashSet, VecDeque},
    hash::{Hash, Hasher},
};
fn daily_rank(day: &str, value: impl Hash) -> u64 {
    let mut hash = DefaultHasher::new();
    day.hash(&mut hash);
    value.hash(&mut hash);
    hash.finish()
}

#[derive(Default)]
pub(super) struct RecentVerified {
    pub(super) identities: HashSet<String>,
    // 仅用于快速排除。端点相同的不同凭据仍须逐项匹配完整连接身份。
    endpoints: HashSet<String>,
    pub(super) retention: Retention,
    pub(super) productive: HashSet<String>,
    pub(super) slow: HashSet<String>,
}

// Store only aggregate counts. Connection identities may contain credentials.
#[derive(Default)]
pub(super) struct Retention {
    pub(super) baseline: Option<String>,
    pub(super) good: HashSet<String>,
    pub(super) candidates: usize,
    pub(super) selected: usize,
}
impl Retention {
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

/// Recent results only influence scheduling. A selected profile is still tested again.
pub(super) fn recent_verified(cfg: &Config) -> RecentVerified {
    // Reconstruct from local evidence. No second copy of credentials is persisted.
    let mut records = HashMap::<String, (usize, usize, bool)>::new();
    let mut endpoints = HashSet::new();
    let mut retention = Retention::default();
    let mut productive = HashSet::new();
    let mut slow = HashSet::new();
    for run in crate::state::list_runs(cfg).into_iter().take(16) {
        let path = run.file("verified.json");
        let fresh = path
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age <= Duration::from_secs(48 * 3600));
        let baseline = retention.baseline.is_none()
            && crate::ops::read_summary(&run)
                .ok()
                .flatten()
                .is_some_and(|s| s.is_success() && !s.preview);
        if !fresh && !baseline {
            continue;
        }
        if let Ok(nodes @ Value::Array(_)) = read_json(&path, Value::Null) {
            if baseline {
                retention.baseline = Some(run.name());
            }
            for node in node_objects(nodes) {
                let ok = util::https_verified(&node);
                if baseline && ok {
                    retention.good.insert(identity_key(&node));
                }
                if !fresh {
                    continue;
                }
                if ok {
                    endpoints.insert(super::cache_key(&node));
                    if let Some(src) = nstr(&node, "_src").filter(|s| !s.is_empty()) {
                        productive.insert(src.to_owned());
                    }
                    if node
                        .get("_tcp_ms")
                        .and_then(Value::as_u64)
                        .is_some_and(|ms| ms >= 500)
                    {
                        slow.insert(super::cache_key(&node));
                    }
                }
                let record = records.entry(identity_key(&node)).or_insert((0, 0, ok));
                record.0 += usize::from(ok);
                record.1 += 1;
            }
        }
    }
    let identities = records
        .into_iter()
        .filter_map(|(k, (success, total, latest))| (latest || success * 2 > total).then_some(k))
        .collect();
    RecentVerified {
        identities,
        endpoints,
        retention,
        productive,
        slow,
    }
}

pub(super) fn apply_budget(
    candidates: Vec<Node>,
    subscribed: &HashSet<String>,
    recent: &HashSet<String>,
    max_profiles: usize,
    max_per_endpoint: usize,
    day: &str,
    productive: &HashSet<String>,
) -> Vec<Node> {
    let mut selected = Vec::new();
    let mut groups = HashMap::<_, Vec<_>>::new();
    for node in candidates {
        let identity = identity_key(&node);
        if subscribed.contains(&identity) {
            selected.push(node);
            continue;
        }
        let priority = if recent.contains(&identity) {
            0
        } else if nstr(&node, "_why") == Some("new") {
            1
        } else {
            2
        };
        let rank = daily_rank(day, &identity);
        groups
            .entry(endpoint_key(&node))
            .or_default()
            .push((priority, rank, node));
    }
    let mut groups: Vec<_> = groups
        .into_iter()
        .map(|(endpoint, mut profiles)| {
            profiles.sort_by_key(|(priority, rank, _)| (*priority, *rank));
            let has_recent = profiles[0].0 == 0;
            if max_per_endpoint > 0 {
                profiles.truncate(max_per_endpoint);
            }
            (
                (!has_recent, daily_rank(day, &endpoint), endpoint),
                profiles.into_iter(),
            )
        })
        .collect();
    groups.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));

    // Give distinct endpoints a slot before adding another configuration at any one endpoint.
    let mut queue: VecDeque<_> = groups.into_iter().map(|(_, profiles)| profiles).collect();
    let mut remaining = if max_profiles == 0 {
        usize::MAX
    } else {
        max_profiles.saturating_sub(selected.len())
    };
    if !productive.is_empty() && remaining >= 5 && remaining < queue.len() {
        // Stable partition: do not displace recent successes or starve new sources.
        let mut preferred = VecDeque::new();
        let mut ordinary = VecDeque::new();
        let mut slots = remaining / 5;
        for group in queue {
            let (priority, _, first) = &group.as_slice()[0];
            if *priority == 0 {
                preferred.push_back(group);
            } else if slots > 0 && nstr(first, "_src").is_some_and(|s| productive.contains(s)) {
                slots -= 1;
                preferred.push_back(group);
            } else {
                ordinary.push_back(group);
            }
        }
        preferred.append(&mut ordinary);
        queue = preferred;
    }
    if remaining < queue.len() && max_per_endpoint != 1 {
        // When there is no room for every endpoint, reserve up to a fifth of the
        // available slots for alternatives at endpoints already selected.
        let first_pass = remaining - remaining / 5;
        let mut alternatives = VecDeque::new();
        for _ in 0..first_pass {
            let mut profiles = queue.pop_front().expect("first pass fits in queue");
            let (_, _, node) = profiles.next().expect("endpoint group is nonempty");
            selected.push(node);
            if profiles.len() != 0 {
                alternatives.push_back(profiles);
            }
        }
        remaining -= first_pass;
        alternatives.append(&mut queue);
        queue = alternatives;
    }
    for _ in 0..remaining {
        let Some(mut profiles) = queue.pop_front() else {
            break;
        };
        if let Some((_, _, node)) = profiles.next() {
            selected.push(node);
        }
        if profiles.len() != 0 {
            queue.push_back(profiles);
        }
    }
    selected
}
