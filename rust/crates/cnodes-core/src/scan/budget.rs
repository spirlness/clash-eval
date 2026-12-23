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
    for run in crate::state::list_runs(cfg).into_iter().take(16) {
        let path = run.file("verified.json");
        let fresh = path
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age <= Duration::from_secs(48 * 3600));
        if !fresh {
            continue;
        }
        if let Ok(nodes) = read_json(&path, Value::Null) {
            for node in node_objects(nodes) {
                let ok = util::https_verified(&node);
                if ok {
                    endpoints.insert(super::cache_key(&node));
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
    }
}

pub(super) fn apply_budget(
    candidates: Vec<Node>,
    subscribed: &HashSet<String>,
    recent: &HashSet<String>,
    max_profiles: usize,
    max_per_endpoint: usize,
    day: &str,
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
