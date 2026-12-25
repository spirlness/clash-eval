use super::{endpoint_key, identity_key, nstr, Node};
use std::{
    cmp::Reverse,
    collections::{hash_map::DefaultHasher, HashMap, HashSet, VecDeque},
    hash::{Hash, Hasher},
};

fn daily_rank(day: &str, value: impl Hash) -> u64 {
    let mut hash = DefaultHasher::new();
    day.hash(&mut hash);
    value.hash(&mut hash);
    hash.finish()
}

struct WeightedSource<'a, G> {
    name: &'a str,
    weight: i128,
    current: i128,
    groups: VecDeque<(usize, G)>,
}

/// 平滑加权轮询：在 `slots` 个优先名额内按源权重分配，小源抽空后剩余名额自动回流给其他合格源。
fn pick_weighted_groups<G>(
    queue: VecDeque<G>,
    slots: usize,
    productive: &HashMap<String, u64>,
    is_recent: impl Fn(&G) -> bool,
    source_of: impl Fn(&G) -> Option<&str>,
) -> VecDeque<G> {
    let mut preferred = VecDeque::new();
    let mut ordinary = Vec::new();
    let mut by_source = HashMap::<String, VecDeque<(usize, G)>>::new();

    for (orig_idx, group) in queue.into_iter().enumerate() {
        if is_recent(&group) {
            preferred.push_back(group);
            continue;
        }
        let matched = source_of(&group).filter(|s| productive.get(*s).copied().unwrap_or(0) > 0);
        if let Some(src) = matched {
            by_source
                .entry(src.to_owned())
                .or_default()
                .push_back((orig_idx, group));
        } else {
            ordinary.push((orig_idx, group));
        }
    }

    let mut active: Vec<WeightedSource<'_, G>> = by_source
        .into_iter()
        .filter_map(|(name, groups)| {
            let (key, &weight) = productive.get_key_value(&name)?;
            if weight == 0 || groups.is_empty() {
                return None;
            }
            Some(WeightedSource {
                name: key.as_str(),
                weight: i128::from(weight),
                current: 0,
                groups,
            })
        })
        .collect();
    // 确定性初始化顺序。
    active.sort_unstable_by_key(|s| s.name);

    for _ in 0..slots {
        if active.is_empty() {
            break;
        }
        let total_weight: i128 = active.iter().map(|s| s.weight).sum();
        for source in &mut active {
            source.current += source.weight;
        }
        let Some((best_idx, _)) = active
            .iter()
            .enumerate()
            .max_by_key(|(_, s)| (s.current, s.weight, Reverse(s.name)))
        else {
            break;
        };
        active[best_idx].current -= total_weight;
        if let Some((_, group)) = active[best_idx].groups.pop_front() {
            preferred.push_back(group);
        }
        if active[best_idx].groups.is_empty() {
            active.swap_remove(best_idx);
            // 小源抽空离场后重置剩余活跃源的累计信用，避免残留信用偏置破坏后续权重比例。
            for source in &mut active {
                source.current = 0;
            }
        }
    }

    for source in active {
        ordinary.extend(source.groups);
    }
    ordinary.sort_unstable_by_key(|(orig_idx, _)| *orig_idx);
    preferred.extend(ordinary.into_iter().map(|(_, group)| group));
    preferred
}

pub(super) fn apply_budget(
    candidates: Vec<Node>,
    subscribed: &HashSet<String>,
    recent: &HashSet<String>,
    max_profiles: usize,
    max_per_endpoint: usize,
    day: &str,
    productive: &HashMap<String, u64>,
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
        // Stable weighted partition: do not displace recent successes or starve new sources.
        let slots = remaining / 5;
        queue = pick_weighted_groups(
            queue,
            slots,
            productive,
            |group| group.as_slice()[0].0 == 0,
            |group| nstr(&group.as_slice()[0].2, "_src"),
        );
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
