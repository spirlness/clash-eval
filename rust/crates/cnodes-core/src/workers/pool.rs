use crate::{
    core::TempCore,
    net,
    tun::TunGuard,
    types::Config,
    types::{Node, Run},
    util::log,
};
use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
const MAX_LANES: usize = 12;

pub(crate) struct ClientRequest<'a> {
    pub(crate) cfg: &'a Config,
    pub(crate) run: &'a Run,
    pub(crate) tun: &'a TunGuard,
    pub(crate) profiles: &'a [Node],
    pub(crate) limit: i64,
    pub(crate) make: fn(i64) -> Result<reqwest::blocking::Client>,
}

struct LaneOps<FCan, FReuse, FStart, FClose> {
    can_reuse: FCan,
    reuse_lane: FReuse,
    start_lane: FStart,
    close_lane: FClose,
}

fn lookup_loaded_identities(nodes: &[Node]) -> HashMap<String, String> {
    nodes
        .iter()
        .map(|n| {
            (
                crate::util::nstr_or(n, "name", "").to_string(),
                crate::util::identity_key(n),
            )
        })
        .collect()
}
#[derive(Debug)]
pub(crate) struct Lane<C> {
    pub(crate) slot: usize,
    pub(crate) client: C,
}
#[derive(Default)]
pub(crate) struct ProbeStats {
    switch_wait_ms: AtomicUsize,
    planned: AtomicUsize,
    working: AtomicUsize,
    returned: AtomicUsize,
    switch_us: AtomicUsize,
    wait_us: AtomicUsize,
    request_us: AtomicUsize,
    switches: AtomicUsize,
}
impl ProbeStats {
    fn reset(&self, planned: usize) {
        for c in [
            &self.working,
            &self.returned,
            &self.switch_us,
            &self.wait_us,
            &self.request_us,
            &self.switches,
        ] {
            c.store(0, Ordering::Relaxed);
        }
        self.planned.store(planned, Ordering::Relaxed);
    }
    pub(crate) fn wait(&self, duration: Duration) {
        let at = Instant::now();
        std::thread::sleep(duration);
        self.wait_us
            .fetch_add(at.elapsed().as_micros() as usize, Ordering::Relaxed);
    }
    pub(crate) fn request<T>(&self, action: impl FnOnce() -> T) -> T {
        let at = Instant::now();
        let result = action();
        self.request_us
            .fetch_add(at.elapsed().as_micros() as usize, Ordering::Relaxed);
        result
    }
    pub(crate) fn record(&self, metrics: &mut serde_json::Value) {
        for (key, counter) in [
            ("planned_lanes", &self.planned),
            ("returned_jobs", &self.returned),
            ("switches", &self.switches),
        ] {
            metrics[key] = counter.load(Ordering::Relaxed).into();
        }
        for (key, counter) in [
            ("switch_thread_ms", &self.switch_us),
            ("wait_thread_ms", &self.wait_us),
            ("request_thread_ms", &self.request_us),
        ] {
            metrics[key] = (counter.load(Ordering::Relaxed) / 1000).into();
        }
        metrics["working_lanes"] = self.working.load(Ordering::Relaxed).count_ones().into();
    }
}

#[derive(Default)]
pub(crate) struct CorePool {
    pub(crate) dns: net::DnsCache,
    pub(crate) stats: ProbeStats,
    aborted: std::sync::atomic::AtomicBool,
    retired: [std::sync::atomic::AtomicBool; MAX_LANES],
    init_failures: std::sync::atomic::AtomicUsize,
    pub(super) cores: Arc<[Mutex<Option<TempCore>>; MAX_LANES]>,
}

impl CorePool {
    pub(crate) fn switch(&self, lane: usize, name: &str) -> Result<bool> {
        if self.aborted.load(Ordering::Acquire) {
            bail!("主内核失效，停止调度")
        }
        let at = Instant::now();
        let control = self.get(lane)?.as_ref().unwrap().control();
        let result = control.api(
            "/proxies/GLOBAL",
            "PUT",
            Some(&serde_json::json!({"name":name})),
            None,
        );
        self.stats
            .switch_us
            .fetch_add(at.elapsed().as_micros() as usize, Ordering::Relaxed);
        self.stats.switches.fetch_add(1, Ordering::Relaxed);
        let result = result.and_then(|_| {
            let wait = self.stats.switch_wait_ms.load(Ordering::Relaxed);
            self.stats.wait(Duration::from_millis(wait as u64));
            if wait < 300 {
                // Opt-in short wait always requires positive confirmation before proxy I/O.
                let deadline = Instant::now() + Duration::from_secs(1);
                loop {
                    let poll_at = Instant::now();
                    let reply =
                        control.api("/proxies/GLOBAL", "GET", None, Some(Duration::from_secs(1)));
                    self.stats
                        .switch_us
                        .fetch_add(poll_at.elapsed().as_micros() as usize, Ordering::Relaxed);
                    let reply = reply?;
                    if serde_json::from_str::<serde_json::Value>(&reply)?["now"].as_str()
                        == Some(name)
                    {
                        break;
                    }
                    if Instant::now() >= deadline {
                        bail!("GLOBAL 切换未确认");
                    }
                    self.stats.wait(Duration::from_millis(25));
                }
            }
            Ok(())
        });
        self.accept(
            lane,
            result.and_then(|_| control.ensure_running().map(drop)),
        )
    }
    // A worker may die after accepting GLOBAL. Do not record its proxy failure as a node failure.
    pub(crate) fn completed(&self, lane: usize) -> Result<bool> {
        let control = self.get(lane)?.as_ref().unwrap().control();
        self.accept(lane, control.ensure_running().map(drop))
    }
    fn accept(&self, lane: usize, result: Result<()>) -> Result<bool> {
        match result {
            Ok(()) => {
                self.stats.working.fetch_or(1 << lane, Ordering::Relaxed);
                Ok(true)
            }
            Err(err) if lane > 0 => {
                self.disable(lane);
                self.stats.returned.fetch_add(1, Ordering::Relaxed);
                log(format!("辅助内核 {lane} 故障，退回任务：{err}"));
                Ok(false)
            }
            Err(err) => {
                self.aborted.store(true, Ordering::Release);
                Err(err)
            }
        }
    }
    pub(crate) fn started(&self) -> usize {
        self.cores
            .iter()
            .filter(|c| c.lock().unwrap_or_else(|e| e.into_inner()).is_some())
            .count()
    }
    pub(crate) fn failures(&self) -> usize {
        (0..MAX_LANES).filter(|i| self.disabled(*i)).count()
    }
    pub(crate) fn init_failures(&self) -> usize {
        self.init_failures
            .load(std::sync::atomic::Ordering::Acquire)
    }
    pub(crate) fn disabled(&self, lane: usize) -> bool {
        self.retired[lane].load(std::sync::atomic::Ordering::Acquire)
    }
    pub(crate) fn disable(&self, lane: usize) {
        debug_assert_ne!(lane, 0);
        self.retired[lane].store(true, std::sync::atomic::Ordering::Release);
    }
    pub(crate) fn close_lane(&self, lane: usize) {
        close_shared_cores(&self.cores[lane..=lane]);
    }
    fn reusable(&self, lane: usize, profiles: &[Node]) -> bool {
        let Ok(slot) = self.get(lane) else {
            return false;
        };
        let core = slot.as_ref().unwrap();
        if core.control().ensure_running().is_err() {
            return false;
        }
        let loaded = lookup_loaded_identities(core.nodes());
        profiles.iter().all(|n| {
            loaded
                .get(&crate::util::nstr_or(n, "name", ""))
                .is_some_and(|actual| actual == &crate::util::identity_key(n))
        })
    }
    pub(crate) fn reusable_primary_names(&self, sel: &[Node]) -> Option<Vec<String>> {
        if self.started() == 0 {
            return None;
        }
        let slot = self.get(0).ok()?;
        let primary = slot.as_ref()?;
        primary.control().ensure_running().ok()?;
        let loaded = lookup_loaded_identities(primary.nodes());
        let mut seen = HashSet::with_capacity(sel.len());
        let mut names = Vec::with_capacity(sel.len());
        for node in sel {
            let name = crate::util::nstr_or(node, "name", "").to_string();
            if name.is_empty()
                || loaded
                    .get(&name)
                    .is_none_or(|actual| actual != &crate::util::identity_key(node))
                || !seen.insert(name.clone())
            {
                return None;
            }
            names.push(name);
        }
        Some(names)
    }
    fn has_lane(&self, lane: usize) -> bool {
        self.cores[lane]
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .is_some()
    }
    pub(crate) fn close_all(&self) {
        close_shared_cores(self.cores.as_ref());
        self.aborted.store(false, Ordering::Release);
        for flag in &self.retired {
            flag.store(false, Ordering::Release);
        }
        self.init_failures.store(0, Ordering::Release);
    }
    pub(crate) fn get(&self, lane: usize) -> Result<std::sync::MutexGuard<'_, Option<TempCore>>> {
        let guard = self.cores[lane]
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if guard.is_none() {
            bail!("临时内核未就绪或已被中断关闭");
        }
        Ok(guard)
    }

    pub(crate) fn start(
        &self,
        lane: usize,
        tun: &crate::tun::TunGuard,
        create: impl FnOnce() -> Result<TempCore>,
    ) -> Result<()> {
        tun.ensure_active()?;
        let mut core = create()?;
        core.restrict_endpoints(&self.dns, tun)?;
        let mut slot = self.cores[lane]
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        core.prepare_while(|| tun.ensure_active())?;
        tun.ensure_active()?;
        core.start()?;
        slot.replace(core);
        if lane == 0 {
            self.aborted.store(false, Ordering::Release);
        }
        Ok(())
    }
}

/// Limit cold-start overhead on small samples. Each lane has an independent GLOBAL.
fn lanes(count: usize, limit: i64) -> usize {
    let useful = if count <= 1 {
        1
    } else {
        count.div_ceil(5).max(2)
    };
    useful.min(limit.clamp(1, MAX_LANES as i64) as usize)
}

impl CorePool {
    pub(crate) fn clients(
        &self,
        req: &ClientRequest<'_>,
    ) -> Result<Vec<Lane<reqwest::blocking::Client>>> {
        self.collect_clients(req, false)
    }

    pub(crate) fn reuse_or_start_clients(
        &self,
        req: &ClientRequest<'_>,
    ) -> Result<Vec<Lane<reqwest::blocking::Client>>> {
        self.collect_clients(req, true)
    }

    fn collect_clients(
        &self,
        req: &ClientRequest<'_>,
        reuse: bool,
    ) -> Result<Vec<Lane<reqwest::blocking::Client>>> {
        let primary = (req.make)(self.get(0)?.as_ref().expect("active").mixed_port())?;
        let target = lanes(req.profiles.len(), req.limit);
        for lane in 1..MAX_LANES {
            if self.has_lane(lane)
                && (!reuse
                    || lane >= target
                    || self.disabled(lane)
                    || !self.reusable(lane, req.profiles))
            {
                self.close_lane(lane);
            }
            self.retired[lane].store(false, Ordering::Relaxed);
        }
        self.init_failures.store(0, Ordering::Relaxed);
        self.stats.reset(target);
        self.stats.switch_wait_ms.store(
            req.cfg
                .get_i64("temp_core.switch_wait_ms", 300)
                .clamp(1, 300) as usize,
            Ordering::Relaxed,
        );
        self.collect_clients_with(
            primary,
            target,
            req.tun,
            LaneOps {
                can_reuse: |lane| reuse && self.has_lane(lane) && !self.disabled(lane),
                reuse_lane: |lane| {
                    let slot = self.get(lane)?;
                    let core = slot.as_ref().expect("active");
                    (req.make)(core.mixed_port())
                },
                start_lane: |lane| {
                    self.start(lane, req.tun, || {
                        TempCore::isolated(req.cfg, req.profiles.to_vec(), req.run, lane)
                    })
                    .and_then(|()| {
                        let slot = self.get(lane)?;
                        let core = slot.as_ref().expect("active");
                        if !core.dropped().is_empty() {
                            bail!("辅助内核拒绝配置")
                        }
                        (req.make)(core.mixed_port())
                    })
                },
                close_lane: |lane| close_shared_cores(&self.cores[lane..=lane]),
            },
        )
    }

    fn collect_clients_with<C: Send>(
        &self,
        primary: C,
        target: usize,
        tun: &TunGuard,
        ops: LaneOps<
            impl Fn(usize) -> bool,
            impl Fn(usize) -> Result<C>,
            impl Fn(usize) -> Result<C> + Sync,
            impl Fn(usize),
        >,
    ) -> Result<Vec<Lane<C>>> {
        let mut clients = vec![Lane {
            slot: 0,
            client: primary,
        }];
        if target <= 1 {
            return Ok(clients);
        }
        tun.ensure_active()?;
        let mut outcomes: Vec<Option<Result<C>>> = (0..target).map(|_| None).collect();
        let mut to_start = Vec::new();
        for (lane, slot) in outcomes.iter_mut().enumerate().skip(1) {
            if (ops.can_reuse)(lane) {
                *slot = Some((ops.reuse_lane)(lane));
            } else {
                to_start.push(lane);
            }
        }
        if !to_start.is_empty() {
            let started = std::thread::scope(|scope| {
                let start_ref = &ops.start_lane;
                let handles: Vec<_> = to_start
                    .iter()
                    .copied()
                    .map(|lane| (lane, scope.spawn(move || start_ref(lane))))
                    .collect();
                handles
                    .into_iter()
                    .map(|(lane, handle)| {
                        let res = handle
                            .join()
                            .unwrap_or_else(|_| Err(anyhow::anyhow!("辅助内核初始化线程异常")));
                        (lane, res)
                    })
                    .collect::<Vec<_>>()
            });
            for (lane, res) in started {
                outcomes[lane] = Some(res);
            }
        }
        // 中断信号优先向上传播，绝不当作单辅助核初始化失败吞掉。
        if let Err(err) = tun.ensure_active() {
            for (lane, slot) in outcomes.into_iter().enumerate().skip(1) {
                if slot.is_some() {
                    (ops.close_lane)(lane);
                }
            }
            return Err(err);
        }
        // A missing physical slot must not truncate the dispatch list.
        for (lane, slot) in outcomes.into_iter().enumerate().skip(1) {
            match slot.expect("lane outcome populated") {
                Ok(client) => clients.push(Lane { slot: lane, client }),
                Err(err) => {
                    (ops.close_lane)(lane);
                    self.init_failures.fetch_add(1, Ordering::Relaxed);
                    log(format!(
                        "辅助内核 {lane} 初始化失败，保留其余可用实例：{err}"
                    ));
                }
            }
        }
        Ok(clients)
    }
}

/// A secondary may return its last job after the primary has drained the queue.
pub(crate) fn drain(n: usize, work: impl Fn(usize) -> Result<()> + Sync) -> Result<()> {
    if n > 1 {
        std::thread::scope(|scope| -> Result<()> {
            let work = &work;
            let handles: Vec<_> = (1..n).map(|i| scope.spawn(move || work(i))).collect();
            let mut result = work(0);
            for handle in handles {
                result = result.and(
                    handle
                        .join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("辅助线程异常"))),
                );
            }
            result
        })?;
    }
    work(0)
}

impl Drop for CorePool {
    fn drop(&mut self) {
        close_shared_cores(self.cores.as_ref());
        std::thread::sleep(Duration::from_millis(400));
    }
}

pub(super) fn close_shared_cores(cores: &[Mutex<Option<TempCore>>]) {
    for slot in cores {
        let mut slot = slot.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(mut core) = slot.take() {
            core.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn close_lane_is_idempotent_and_preserves_other_lanes() {
        let cores = CorePool::default();
        cores.disable(2);
        cores.close_lane(1);
        cores.close_lane(1);
        assert!(!cores.disabled(1));
        assert!(cores.disabled(2));
        assert_eq!(cores.started(), 0);
    }
    #[test]
    fn retirement_survives_retry_passes() {
        let cores = CorePool::default();
        cores.disable(1);
        for _ in 0..3 {
            assert!(cores.disabled(1));
            assert!(!cores.disabled(0));
        }
    }
    #[test]
    fn limits() {
        assert_eq!(lanes(8, 6), 2);
        assert_eq!(lanes(8, 10), 2);
        assert_eq!(lanes(55, 6), 6);
        assert_eq!(lanes(50, 1), 1);
        assert_eq!(lanes(1, 6), 1);
        assert_eq!(lanes(11, 6), 3);
        assert_eq!(lanes(46, 10), 10);
        assert_eq!(lanes(200, 10), 10);
        assert_eq!(lanes(200, 12), 12);
        assert_eq!(lanes(200, 99), MAX_LANES);
    }

    #[test]
    fn collect_clients_starts_secondaries_in_parallel_and_preserves_alignment() {
        let root = tempfile::tempdir().unwrap();
        let mut data = crate::config::defaults();
        data["network"]["bypass_mode"] = serde_json::json!("auto");
        let cfg = Config {
            data,
            root: root.path().into(),
            source: None,
        };
        let tun = TunGuard::new_bypass(&cfg, crate::tun::DirectPath::AlreadyOff).unwrap();
        let cores = CorePool::default();
        let barrier = std::sync::Barrier::new(5);
        let closed = Mutex::new(Vec::new());
        // 5 个新辅助核用 Barrier 同步：若非并行启动必然死锁。
        let clients = cores
            .collect_clients_with(
                0usize,
                6,
                &tun,
                LaneOps {
                    can_reuse: |_| false,
                    reuse_lane: Ok,
                    start_lane: |lane| {
                        barrier.wait();
                        Ok(lane)
                    },
                    close_lane: |lane| closed.lock().unwrap().push(lane),
                },
            )
            .unwrap();
        assert_eq!(
            clients.iter().map(|l| l.client).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4, 5]
        );
        assert!(closed.lock().unwrap().is_empty());
        assert_eq!(cores.init_failures(), 0);

        // 部分失败（lane 2 失败）时保留其余槽位及其原始编号。
        let closed = Mutex::new(Vec::new());
        let clients = cores
            .collect_clients_with(
                0usize,
                6,
                &tun,
                LaneOps {
                    can_reuse: |lane| lane == 1,
                    reuse_lane: Ok,
                    start_lane: |lane| {
                        if lane == 2 || lane == 4 {
                            bail!("boom {lane}")
                        }
                        Ok(lane)
                    },
                    close_lane: |lane| closed.lock().unwrap().push(lane),
                },
            )
            .unwrap();
        assert_eq!(
            clients
                .iter()
                .map(|l| (l.slot, l.client))
                .collect::<Vec<_>>(),
            vec![(0, 0), (1, 1), (3, 3), (5, 5)]
        );
        assert_eq!(*closed.lock().unwrap(), vec![2, 4]);
        assert_eq!(cores.init_failures(), 2);

        // 取消信号必须向上传播，不吞掉也不增加 init_failures。
        cores.close_all();
        let closed = Mutex::new(Vec::new());
        tun.cancel();
        let err = cores
            .collect_clients_with(
                0usize,
                4,
                &tun,
                LaneOps {
                    can_reuse: |_| false,
                    reuse_lane: Ok,
                    start_lane: |lane| {
                        tun.ensure_active()?;
                        Ok(lane)
                    },
                    close_lane: |lane| closed.lock().unwrap().push(lane),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("已取消") || err.to_string().contains("中断"));
        assert_eq!(cores.init_failures(), 0);
    }

    #[test]
    fn close_all_resets_aborted_state() {
        let cores = CorePool::default();
        assert!(cores
            .accept(0, Err(anyhow::anyhow!("primary boom")))
            .is_err());
        assert!(cores
            .switch(0, "p1")
            .unwrap_err()
            .to_string()
            .contains("停止调度"));
        cores.close_all();
        assert!(!cores.aborted.load(Ordering::Acquire));
    }

    #[test]
    fn reusable_primary_names_checks_identity_uniqueness_and_liveness() {
        let n1: Node = serde_json::from_value(serde_json::json!({
            "name": "a", "type": "vless", "server": "a.example", "port": 443, "uuid": "u1"
        }))
        .unwrap();
        let n2: Node = serde_json::from_value(serde_json::json!({
            "name": "b", "type": "vless", "server": "b.example", "port": 443, "uuid": "u2"
        }))
        .unwrap();
        let loaded = lookup_loaded_identities(&[n1.clone(), n2.clone()]);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded["a"], crate::util::identity_key(&n1));

        let cores = CorePool::default();
        // 无主核直接拒绝复用。
        assert!(cores
            .reusable_primary_names(std::slice::from_ref(&n1))
            .is_none());

        // 同名不同凭据、重复名称、空名称均应无法匹配。
        let mut wrong_cred = n1.clone();
        wrong_cred.insert("uuid".into(), serde_json::json!("u-other"));
        assert_ne!(loaded["a"], crate::util::identity_key(&wrong_cred));
        assert!(!loaded.contains_key(""));
    }
    #[test]
    fn reclaims_late_jobs() {
        let jobs = std::sync::atomic::AtomicUsize::new(0);
        let gate = std::sync::Barrier::new(6);
        let primary = std::sync::atomic::AtomicUsize::new(0);
        use std::sync::atomic::Ordering::SeqCst;
        drain(6, |lane| {
            if lane == 0 && primary.fetch_add(1, SeqCst) > 0 {
                assert_eq!(jobs.load(SeqCst), 5);
                return Ok(());
            }
            gate.wait();
            if lane > 0 {
                jobs.fetch_add(1, SeqCst);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(primary.load(SeqCst), 2);
    }
}
