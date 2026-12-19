use super::*;
use crate::tun::TunGuard;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Condvar;

const DUAL_HANDSHAKE_MIN: usize = 400;

struct RefineItem {
    best: i64,
    index: usize,
    shard: usize,
    sample: DelaySample,
}

impl PartialEq for RefineItem {
    fn eq(&self, other: &Self) -> bool {
        self.best == other.best && self.index == other.index
    }
}

impl Eq for RefineItem {}

impl PartialOrd for RefineItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RefineItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // 最大堆：首轮延迟最慢的节点优先复测，同延迟按原始 index 升序保持确定性。
        self.best
            .cmp(&other.best)
            .then_with(|| other.index.cmp(&self.index))
    }
}

struct RefineState {
    queue: BinaryHeap<RefineItem>,
    first_remaining: usize,
    refining: usize,
    waiting: usize,
    stop: bool,
}

pub(super) struct Report {
    pub res: Vec<DelaySample>,
    pub effective_workers: usize,
    pub peak_workers: usize,
    pub handshake_ms: u128,
    pub refine_ms: u128,
    pub retried: usize,
    pub rescued: usize,
    pub refine_peak: usize,
    pub overlap: usize,
    pub fallback: bool,
}

struct LaneLease<'a>(&'a CorePool, usize);

impl Drop for LaneLease<'_> {
    fn drop(&mut self) {
        self.0.close_lane(self.1);
    }
}

fn split_for_dual_core(len: usize, exit_workers: i64) -> Option<usize> {
    (len >= DUAL_HANDSHAKE_MIN && exit_workers >= 2).then_some(len / 2)
}

/// 奇偶交错切分：把升序排列的 TCP 节点与末尾 UDP 节点均匀分配到两个临时内核，避免单核尾部集中堆积慢节点。
fn interleave_split(nodes: &[Node]) -> (Vec<&Node>, Vec<&Node>) {
    let mut left = Vec::with_capacity(nodes.len().div_ceil(2));
    let mut right = Vec::with_capacity(nodes.len() / 2);
    for (idx, node) in nodes.iter().enumerate() {
        if idx % 2 == 0 {
            left.push(node);
        } else {
            right.push(node);
        }
    }
    (left, right)
}

fn try_start_handshake_lane<'a>(
    cfg: &Config,
    run: &Run,
    core_guard: &'a CorePool,
    tun: &TunGuard,
    nodes: &[&Node],
) -> Result<Option<LaneLease<'a>>> {
    let profiles: Vec<Node> = nodes.iter().map(|n| util::strip_meta(n)).collect();
    let started = core_guard
        .start(1, tun, || TempCore::isolated_handshake(cfg, profiles, run))
        .and_then(|()| {
            let slot = core_guard.get(1)?;
            let core = slot.as_ref().expect("已检查内核");
            if !core.dropped().is_empty() {
                bail!("握手辅助实例剔除了部分节点");
            }
            Ok(())
        });
    match started {
        Ok(()) => Ok(Some(LaneLease(core_guard, 1))),
        Err(err) => {
            tun.ensure_active()?;
            core_guard.close_lane(1);
            log(format!("握手辅助内核不可用，回退单核探测：{err:#}"));
            Ok(None)
        }
    }
}

pub(super) fn measure(
    cfg: &Config,
    run: &Run,
    core_nodes: &[Node],
    core_guard: &CorePool,
    tun: &TunGuard,
    recent: &HashSet<String>,
    exits: Option<&std::sync::mpsc::SyncSender<String>>,
) -> Result<Report> {
    let delay_timeout = cfg.get_i64("scan.delay_timeout", 6000).max(0) as u64;
    let started = Instant::now();
    let concurrency = cfg.concurrency()?;
    let handshake_workers = concurrency.scan.handshake_workers.max(1);
    let progress = crate::progress::Progress::new("握手", core_nodes.len());
    let retries = AtomicUsize::new(0);
    let recovered = AtomicUsize::new(0);

    let active = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let (left, right) = interleave_split(core_nodes);
    let lease = if handshake_workers >= 2
        && split_for_dual_core(core_nodes.len(), concurrency.scan.exit_workers).is_some()
    {
        try_start_handshake_lane(cfg, run, core_guard, tun, &right)?
    } else {
        None
    };
    let effective_workers = handshake_workers
        .min(core_nodes.len())
        .min(if lease.is_some() { 192 } else { usize::MAX })
        .max(1);
    let rounds = cfg.get_i64("scan.refine_rounds", 2).max(0) as usize;
    let refine_limit = concurrency
        .scan
        .refine_workers
        .max(1)
        .min(effective_workers);
    let primary = core_guard.get(0)?.as_ref().unwrap().control();
    let secondary = lease
        .as_ref()
        .map(|_| core_guard.get(1).map(|s| s.as_ref().unwrap().control()))
        .transpose()?;
    // Reverse dispatch per shard. An idle worker may take a completed node for
    // refinement, never creating a second pool on top of the handshake budget.
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(effective_workers)
        .build()?;
    let next = [AtomicUsize::new(0), AtomicUsize::new(0)];
    let refine_state = Mutex::new(RefineState {
        queue: BinaryHeap::new(),
        first_remaining: core_nodes.len(),
        refining: 0,
        waiting: 0,
        stop: false,
    });
    let refine_cvar = Condvar::new();
    let finished = Mutex::new(Vec::new());
    let last_first = AtomicUsize::new(0);
    let peak_refining = AtomicUsize::new(0);
    let first_completed = AtomicUsize::new(0);
    let overlap = AtomicUsize::new(0);
    let work = |worker: usize| -> Result<()> {
        let shard = usize::from(secondary.is_some() && worker % 2 == 1);
        let len = if secondary.is_none() {
            core_nodes.len()
        } else if shard == 0 {
            left.len()
        } else {
            right.len()
        };
        loop {
            if refine_state.lock().unwrap_or_else(|e| e.into_inner()).stop {
                return Ok(());
            }
            let offset = next[shard].fetch_add(1, Ordering::Relaxed);
            if offset >= len {
                break;
            }
            let index = if secondary.is_none() {
                len - 1 - offset
            } else {
                2 * (len - 1 - offset) + shard
            };
            let node = &core_nodes[index];
            let name = node_name(node);
            tun.ensure_active()?;
            peak.fetch_max(
                active.fetch_add(1, Ordering::Relaxed) + 1,
                Ordering::Relaxed,
            );
            let probe = || {
                let measure = |core: &crate::core::CoreClient| {
                    core.delay(&name, 1, delay_timeout, || !tun.cancelled())
                };
                if let Some(aux) = secondary
                    .as_ref()
                    .filter(|_| shard == 1 && !core_guard.disabled(1))
                {
                    match measure(aux) {
                        Ok(value) => return Ok(value),
                        Err(_) => {
                            tun.ensure_active()?;
                            core_guard.disable(1);
                        }
                    }
                }
                measure(&primary)
            };
            let (first, best) = retry_recent(node, recent, probe, &retries, &recovered)?;
            active.fetch_sub(1, Ordering::Relaxed);
            last_first.fetch_max(started.elapsed().as_millis() as usize, Ordering::Relaxed);
            first_completed.fetch_add(1, Ordering::Relaxed);
            progress.tick();
            let mut first = (best > 0).then_some(first);
            if best > 0 && rounds == 0 {
                finished.lock().unwrap().push((
                    index,
                    DelaySample {
                        node: node.clone(),
                        rounds: first.take().expect("best > 0"),
                        best,
                    },
                ));
            }
            {
                let mut state = refine_state.lock().unwrap_or_else(|e| e.into_inner());
                state.first_remaining -= 1;
                if best > 0 && rounds > 0 {
                    state.queue.push(RefineItem {
                        best,
                        index,
                        shard,
                        sample: DelaySample {
                            node: node.clone(),
                            rounds: first.take().expect("best > 0"),
                            best,
                        },
                    });
                    if state.first_remaining == 0 {
                        refine_cvar.notify_all();
                    } else {
                        refine_cvar.notify_one();
                    }
                } else if state.first_remaining == 0 {
                    refine_cvar.notify_all();
                }
            }
        }
        // 首轮结束后按 LPT 优先队列维持满额复测并发；队列暂空但首轮仍在跑时短暂等待而非永久退出。
        loop {
            tun.ensure_active()?;
            let item = {
                let mut state = refine_state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if state.stop {
                        return Ok(());
                    }
                    if state.refining < refine_limit {
                        if let Some(item) = state.queue.pop() {
                            state.refining += 1;
                            peak_refining.fetch_max(state.refining, Ordering::Relaxed);
                            break item;
                        }
                    }
                    if state.first_remaining == 0 && state.queue.is_empty() {
                        return Ok(());
                    }
                    if state.refining + state.waiting >= refine_limit {
                        return Ok(());
                    }
                    state.waiting += 1;
                    let (guard, _) = refine_cvar
                        .wait_timeout(state, Duration::from_millis(50))
                        .unwrap_or_else(|e| e.into_inner());
                    state = guard;
                    state.waiting -= 1;
                    drop(state);
                    tun.ensure_active()?;
                    state = refine_state.lock().unwrap_or_else(|e| e.into_inner());
                }
            };
            let RefineItem {
                index,
                shard: item_shard,
                mut sample,
                ..
            } = item;
            if first_completed.load(Ordering::Relaxed) < core_nodes.len() {
                overlap.fetch_add(1, Ordering::Relaxed);
            }
            let sample_name = node_name(&sample.node);
            let refine_res = (|| -> Result<(Vec<i64>, i64)> {
                let measure = |core: &crate::core::CoreClient| {
                    core.delay(&sample_name, rounds, delay_timeout, || !tun.cancelled())
                };
                if let Some(aux) = secondary
                    .as_ref()
                    .filter(|_| item_shard == 1 && !core_guard.disabled(1))
                {
                    match measure(aux) {
                        Ok(value) => return Ok(value),
                        Err(_) => {
                            tun.ensure_active()?;
                            core_guard.disable(1);
                        }
                    }
                }
                measure(&primary)
            })();
            {
                let mut state = refine_state.lock().unwrap_or_else(|e| e.into_inner());
                state.refining -= 1;
                if state.first_remaining == 0 && state.queue.is_empty() {
                    refine_cvar.notify_all();
                } else {
                    refine_cvar.notify_one();
                }
            }
            let (later, best) = refine_res?;
            sample.rounds.extend(later);
            if best > 0 {
                sample.best = sample.best.min(best);
            }
            if let Some(tx) = exits {
                // Never block a refinement worker behind slow exit probes.
                let _ = tx.try_send(sample_name);
            }
            finished.lock().unwrap().push((index, sample));
        }
    };
    pool.install(|| {
        (0..effective_workers)
            .into_par_iter()
            .try_for_each(|worker| {
                work(worker).inspect_err(|_| {
                    refine_state.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
                    refine_cvar.notify_all();
                })
            })
    })?;
    tun.ensure_active()?;
    let final_state = refine_state.into_inner().unwrap();
    anyhow::ensure!(
        final_state.queue.is_empty()
            && final_state.first_remaining == 0
            && first_completed.into_inner() == core_nodes.len(),
        "握手队列未排空"
    );
    let fallback = if lease.is_some() {
        core_guard.disabled(1)
    } else {
        handshake_workers >= 2
            && split_for_dual_core(core_nodes.len(), concurrency.scan.exit_workers).is_some()
    };
    drop(lease);
    let handshake_ms = last_first.into_inner() as u128;
    let refine_ms = started.elapsed().as_millis().saturating_sub(handshake_ms);
    let mut ordered = finished.into_inner().unwrap();
    ordered.sort_unstable_by_key(|(index, sample)| (sample.best, *index));
    let res: Vec<_> = ordered.into_iter().map(|(_, sample)| sample).collect();
    let retried = retries.into_inner();
    let rescued = recovered.into_inner();
    log(format!(
        "第一轮握手通过 {}/{}，重试 {retried}，恢复 {rescued}，复测尾部 {refine_ms}ms",
        res.len(),
        core_nodes.len()
    ));
    Ok(Report {
        effective_workers,
        peak_workers: peak.load(Ordering::Relaxed),
        res,
        handshake_ms,
        refine_ms,
        retried,
        rescued,
        refine_peak: peak_refining.into_inner(),
        overlap: overlap.into_inner(),
        fallback,
    })
}
// Historical evidence buys one fresh measurement, never a pass.
pub(super) fn retry_recent(
    node: &Node,
    recent: &HashSet<String>,
    mut probe: impl FnMut() -> Result<(Vec<i64>, i64)>,
    retries: &std::sync::atomic::AtomicUsize,
    recovered: &std::sync::atomic::AtomicUsize,
) -> Result<(Vec<i64>, i64)> {
    use std::sync::atomic::Ordering::Relaxed;
    let first = probe()?;
    if first.1 > 0 || !recent.contains(&identity_key(node)) {
        return Ok(first);
    }
    retries.fetch_add(1, Relaxed);
    let second = probe()?;
    if second.1 > 0 {
        recovered.fetch_add(1, Relaxed);
    }
    Ok(second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_failure_is_not_a_negative_sample() {
        let n = Node::new();
        let recent = HashSet::from([identity_key(&n)]);
        let count = AtomicUsize::new(0);
        assert!(retry_recent(&n, &recent, || bail!("controller failed"), &count, &count).is_err());
        assert_eq!(count.into_inner(), 0);
    }
    #[test]
    fn split_for_dual_core_respects_threshold_and_worker_limit() {
        assert_eq!(split_for_dual_core(0, 6), None);
        assert_eq!(split_for_dual_core(399, 6), None);
        assert_eq!(split_for_dual_core(400, 1), None);
        assert_eq!(split_for_dual_core(400, 2), Some(200));
        assert_eq!(split_for_dual_core(1975, 6), Some(987));
    }

    #[test]
    fn interleave_split_balances_fast_and_slow_nodes() {
        let nodes: Vec<Node> = (0..7)
            .map(|i| {
                json!({"name": format!("m{i:04}"), "idx": i})
                    .as_object()
                    .unwrap()
                    .clone()
            })
            .collect();
        let (left, right) = interleave_split(&nodes);
        let left_idx: Vec<i64> = left.iter().map(|n| n["idx"].as_i64().unwrap()).collect();
        let right_idx: Vec<i64> = right.iter().map(|n| n["idx"].as_i64().unwrap()).collect();
        assert_eq!(left_idx, vec![0, 2, 4, 6]);
        assert_eq!(right_idx, vec![1, 3, 5]);
    }

    #[test]
    fn refine_heap_pops_slowest_first_then_lowest_index() {
        let make = |best: i64, index: usize, shard: usize| RefineItem {
            best,
            index,
            shard,
            sample: DelaySample {
                node: Node::new(),
                rounds: vec![best],
                best,
            },
        };
        let mut heap = BinaryHeap::new();
        heap.push(make(120, 2, 0));
        heap.push(make(900, 5, 1));
        heap.push(make(900, 1, 1));
        heap.push(make(450, 0, 0));
        let mut order = Vec::new();
        while let Some(item) = heap.pop() {
            order.push((item.best, item.index, item.shard));
        }
        assert_eq!(
            order,
            vec![(900, 1, 1), (900, 5, 1), (450, 0, 0), (120, 2, 0)]
        );
    }
}
