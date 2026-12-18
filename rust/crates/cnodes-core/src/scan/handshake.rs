use super::*;
use crate::tun::TunGuard;
use std::sync::atomic::{AtomicUsize, Ordering};

const DUAL_HANDSHAKE_MIN: usize = 400;

pub(super) struct Report {
    pub res: Vec<DelaySample>,
    pub effective_workers: usize,
    pub peak_workers: usize,
    pub handshake_ms: u128,
    pub refine_ms: u128,
    pub retried: usize,
    pub rescued: usize,
}

struct LaneLease<'a>(&'a CoreGuard, usize);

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

/// 按奇偶拉链还原交错切分后的原顺序。
fn interleave_merge<T>(left: Vec<T>, right: Vec<T>) -> Vec<T> {
    let mut out = Vec::with_capacity(left.len() + right.len());
    let mut left = left.into_iter();
    let mut right = right.into_iter();
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) => {
                out.push(a);
                out.push(b);
            }
            (Some(a), None) => {
                out.push(a);
                out.extend(left);
                break;
            }
            (None, Some(b)) => {
                out.push(b);
                out.extend(right);
                break;
            }
            (None, None) => break,
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn probe_slice(
    active: &AtomicUsize,
    peak: &AtomicUsize,
    tun: &TunGuard,
    core_guard: &CoreGuard,
    lane: usize,
    nodes: &[&Node],
    workers: usize,
    delay_timeout: u64,
    recent: &HashSet<String>,
    progress: &crate::progress::Progress,
    retries: &AtomicUsize,
    recovered: &AtomicUsize,
) -> Result<Vec<DelaySample>> {
    if nodes.is_empty() {
        return Ok(Vec::new());
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers.min(nodes.len()).max(1))
        .build()?;
    let core = core_guard
        .get(lane)?
        .as_ref()
        .expect("已检查内核")
        .control();
    let mut samples: Vec<DelaySample> = pool.install(|| {
        // 逆序派发：让末尾的慢 TCP 与 UDP 节点优先进入握手池，减少尾部空转；收集后再恢复切片原序。
        nodes
            .par_iter()
            .rev()
            .map(|node| {
                tun.ensure_active()?;
                let name = node_name(node);
                peak.fetch_max(
                    active.fetch_add(1, Ordering::Relaxed) + 1,
                    Ordering::Relaxed,
                );
                let (rounds, best) = retry_recent(
                    node,
                    recent,
                    || core.delay(&name, 1, delay_timeout, || !tun.cancelled()),
                    retries,
                    recovered,
                );
                active.fetch_sub(1, Ordering::Relaxed);
                progress.tick();
                Ok(DelaySample {
                    node: (*node).clone(),
                    rounds,
                    best,
                })
            })
            .collect::<Result<Vec<_>>>()
    })?;
    tun.ensure_active()?;
    samples.reverse();
    Ok(samples)
}

fn try_start_handshake_lane<'a>(
    cfg: &Config,
    run: &Run,
    core_guard: &'a CoreGuard,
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
    core_guard: &CoreGuard,
    tun: &TunGuard,
    recent: &HashSet<String>,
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
    let mut effective_workers = handshake_workers.min(core_nodes.len());
    let first: Vec<DelaySample> = if handshake_workers >= 2
        && split_for_dual_core(core_nodes.len(), concurrency.scan.exit_workers).is_some()
    {
        let (left, right) = interleave_split(core_nodes);
        if let Some(lease) = try_start_handshake_lane(cfg, run, core_guard, tun, &right)? {
            effective_workers = handshake_workers.min(192);
            let (left_res, right_res) = std::thread::scope(|scope| {
                let right_handle = scope.spawn(|| {
                    probe_slice(
                        &active,
                        &peak,
                        tun,
                        core_guard,
                        1,
                        &right,
                        effective_workers / 2,
                        delay_timeout,
                        recent,
                        &progress,
                        &retries,
                        &recovered,
                    )
                });
                let left_res = probe_slice(
                    &active,
                    &peak,
                    tun,
                    core_guard,
                    0,
                    &left,
                    effective_workers.div_ceil(2),
                    delay_timeout,
                    recent,
                    &progress,
                    &retries,
                    &recovered,
                );
                let right_res = right_handle
                    .join()
                    .unwrap_or_else(|_| Err(anyhow!("握手辅助线程异常")));
                (left_res, right_res)
            });
            drop(lease);
            interleave_merge(left_res?, right_res?)
        } else {
            probe_slice(
                &active,
                &peak,
                tun,
                core_guard,
                0,
                &core_nodes.iter().collect::<Vec<_>>(),
                handshake_workers,
                delay_timeout,
                recent,
                &progress,
                &retries,
                &recovered,
            )?
        }
    } else {
        probe_slice(
            &active,
            &peak,
            tun,
            core_guard,
            0,
            &core_nodes.iter().collect::<Vec<_>>(),
            handshake_workers,
            delay_timeout,
            recent,
            &progress,
            &retries,
            &recovered,
        )?
    };

    let retried = retries.load(Ordering::Relaxed);
    let rescued = recovered.load(Ordering::Relaxed);
    log(format!("近期通过的配置握手重试 {retried}，恢复 {rescued}"));
    let surv: Vec<(Node, i64)> = first
        .into_iter()
        .filter(|sample| sample.best > 0)
        .map(|sample| (sample.node, sample.rounds.first().copied().unwrap_or(-1)))
        .collect();
    log(format!(
        "第一轮握手通过 {}/{}，用时 {:.0}s",
        surv.len(),
        core_nodes.len(),
        started.elapsed().as_secs_f64()
    ));

    // --- 复测 ---------------------------------------------------------------
    let rounds = cfg.get_i64("scan.refine_rounds", 2).max(0) as usize;
    let refine_workers = concurrency.scan.refine_workers.max(1);
    let handshake_ms = started.elapsed().as_millis();
    let refine_started = Instant::now();
    let mut res: Vec<DelaySample> = if rounds == 0 || surv.is_empty() {
        surv.into_iter()
            .map(|(node, ms)| DelaySample {
                node,
                rounds: vec![ms],
                best: ms,
            })
            .collect()
    } else {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(refine_workers.min(surv.len()))
            .build()?;
        let core = core_guard.get(0)?.as_ref().expect("已检查内核").control();
        pool.install(|| {
            surv.into_par_iter()
                .map(|(node, first_round)| {
                    tun.ensure_active()?;
                    let (mut later, _) =
                        core.delay(&node_name(&node), rounds, delay_timeout, || {
                            !tun.cancelled()
                        });
                    let mut all = Vec::with_capacity(later.len() + 1);
                    all.push(first_round);
                    all.append(&mut later);
                    let best = all.iter().copied().filter(|ms| *ms > 0).min().unwrap_or(-1);
                    Ok(DelaySample {
                        node,
                        rounds: all,
                        best,
                    })
                })
                .collect::<Result<Vec<_>>>()
        })?
    };
    tun.ensure_active()?;
    log(format!(
        "握手复测用时 {:.1}s",
        refine_started.elapsed().as_secs_f64()
    ));
    let refine_ms = refine_started.elapsed().as_millis();
    // 稳定排序：可用节点按最优延迟升序，失败（<=0）排最后。
    res.sort_by_key(|sample| (sample.best <= 0, sample.best));

    Ok(Report {
        effective_workers,
        peak_workers: peak.load(Ordering::Relaxed),
        res,
        handshake_ms,
        refine_ms,
        retried,
        rescued,
    })
}
// Historical evidence buys one fresh measurement, never a pass.
pub(super) fn retry_recent(
    node: &Node,
    recent: &HashSet<String>,
    mut probe: impl FnMut() -> (Vec<i64>, i64),
    retries: &std::sync::atomic::AtomicUsize,
    recovered: &std::sync::atomic::AtomicUsize,
) -> (Vec<i64>, i64) {
    use std::sync::atomic::Ordering::Relaxed;
    let first = probe();
    if first.1 > 0 || !recent.contains(&identity_key(node)) {
        return first;
    }
    retries.fetch_add(1, Relaxed);
    let second = probe();
    if second.1 > 0 {
        recovered.fetch_add(1, Relaxed);
    }
    second
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let merged = interleave_merge(left, right);
        let merged_idx: Vec<i64> = merged.iter().map(|n| n["idx"].as_i64().unwrap()).collect();
        assert_eq!(merged_idx, vec![0, 1, 2, 3, 4, 5, 6]);
    }
}
