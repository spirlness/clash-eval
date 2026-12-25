use super::{endpoint_key, identity_key, nstr, Node};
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
