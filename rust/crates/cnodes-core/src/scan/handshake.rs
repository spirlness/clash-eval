use super::*;
pub(super) struct Report {
    pub res: Vec<DelaySample>,
    pub handshake_ms: u128,
    pub refine_ms: u128,
    pub retried: usize,
    pub rescued: usize,
}
pub(super) fn measure(
    cfg: &Config,
    core_nodes: &[Node],
    core_guard: &CoreGuard,
    recent: &HashSet<String>,
) -> Result<Report> {
    let delay_timeout = cfg.get_i64("scan.delay_timeout", 6000).max(0) as u64;
    let started = Instant::now();
    let handshake_workers = cfg.get_i64("scan.handshake_workers", 80).max(1) as usize;
    let progress = crate::progress::Progress::new("握手", core_nodes.len());
    use std::sync::atomic::{AtomicUsize, Ordering};
    let retries = AtomicUsize::new(0);
    let recovered = AtomicUsize::new(0);
    let first: Vec<DelaySample> = {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(handshake_workers.min(core_nodes.len()).max(1))
            .build()?;
        let core = core_guard.get(0)?;
        let core = core.as_ref().expect("已检查内核");
        pool.install(|| {
            core_nodes
                .par_iter()
                .map(|node| {
                    let name = node_name(node);
                    let (rounds, best) = retry_recent(
                        node,
                        recent,
                        || core.delay(&name, 1, delay_timeout),
                        &retries,
                        &recovered,
                    );
                    progress.tick();
                    DelaySample {
                        node: node.clone(),
                        rounds,
                        best,
                    }
                })
                .collect()
        })
    };
    let retried = retries.load(Ordering::Relaxed);
    let rescued = recovered.load(Ordering::Relaxed);
    log(format!("近期通过的配置握手重试 {retried}，恢复 {rescued}"));
    let surv: Vec<(Node, i64)> = first
        .iter()
        .filter(|sample| sample.best > 0)
        .map(|sample| {
            (
                sample.node.clone(),
                sample.rounds.first().copied().unwrap_or(-1),
            )
        })
        .collect();
    log(format!(
        "第一轮握手通过 {}/{}，用时 {:.0}s",
        surv.len(),
        core_nodes.len(),
        started.elapsed().as_secs_f64()
    ));

    // --- 复测 ---------------------------------------------------------------
    let rounds = cfg.get_i64("scan.refine_rounds", 2).max(0) as usize;
    let refine_workers = cfg.get_i64("scan.refine_workers", 24).max(1) as usize;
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
        let core = core_guard.get(0)?;
        let core = core.as_ref().expect("已检查内核");
        pool.install(|| {
            surv.par_iter()
                .map(|(node, first_round)| {
                    let (mut later, _) = core.delay(&node_name(node), rounds, delay_timeout);
                    let mut all = Vec::with_capacity(later.len() + 1);
                    all.push(*first_round);
                    all.append(&mut later);
                    let best = all.iter().copied().filter(|ms| *ms > 0).min().unwrap_or(-1);
                    DelaySample {
                        node: node.clone(),
                        rounds: all,
                        best,
                    }
                })
                .collect()
        })
    };
    log(format!(
        "握手复测用时 {:.1}s",
        refine_started.elapsed().as_secs_f64()
    ));
    let refine_ms = refine_started.elapsed().as_millis();
    // 稳定排序：可用节点按最优延迟升序，失败（<=0）排最后。
    res.sort_by_key(|sample| (sample.best <= 0, sample.best));

    Ok(Report {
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
