use crate::{
    core::TempCore,
    interrupt, net,
    tun::TunGuard,
    types::Config,
    types::{Node, Run},
    util::log,
};
use anyhow::{bail, Result};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
const MAX_LANES: usize = 6;
#[derive(Default)]
pub(crate) struct CoreGuard {
    retired: [std::sync::atomic::AtomicBool; MAX_LANES],
    init_failures: std::sync::atomic::AtomicUsize,
    cores: Arc<[Mutex<Option<TempCore>>; MAX_LANES]>,
}

impl CoreGuard {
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
    pub(crate) fn has_lane(&self, lane: usize) -> bool {
        self.cores[lane]
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .is_some()
    }
    pub(crate) fn close_all(&self) {
        close_shared_cores(self.cores.as_ref());
        for flag in &self.retired {
            flag.store(false, std::sync::atomic::Ordering::Release);
        }
        self.init_failures
            .store(0, std::sync::atomic::Ordering::Release);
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
        let mut slot = self.cores[lane]
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        tun.ensure_active()?;
        let mut core = create()?;
        core.prepare_while(|| tun.ensure_active())?;
        tun.ensure_active()?;
        core.start()?;
        slot.replace(core);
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

impl CoreGuard {
    pub(crate) fn clients(
        &self,
        cfg: &Config,
        run: &Run,
        tun: &TunGuard,
        profiles: &[Node],
        limit: i64,
        make: fn(i64) -> Result<reqwest::blocking::Client>,
    ) -> Result<Vec<reqwest::blocking::Client>> {
        self.collect_clients(cfg, run, tun, profiles, limit, make, false)
    }

    pub(crate) fn reuse_or_start_clients(
        &self,
        cfg: &Config,
        run: &Run,
        tun: &TunGuard,
        profiles: &[Node],
        limit: i64,
        make: fn(i64) -> Result<reqwest::blocking::Client>,
    ) -> Result<Vec<reqwest::blocking::Client>> {
        self.collect_clients(cfg, run, tun, profiles, limit, make, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_clients(
        &self,
        cfg: &Config,
        run: &Run,
        tun: &TunGuard,
        profiles: &[Node],
        limit: i64,
        make: fn(i64) -> Result<reqwest::blocking::Client>,
        reuse: bool,
    ) -> Result<Vec<reqwest::blocking::Client>> {
        let primary = make(self.get(0)?.as_ref().expect("active").mixed_port())?;
        let mut clients = vec![primary];
        for lane in 1..lanes(profiles.len(), limit) {
            let result = if reuse && self.has_lane(lane) && !self.disabled(lane) {
                let slot = self.get(lane)?;
                let core = slot.as_ref().expect("active");
                make(core.mixed_port())
            } else {
                self.start(lane, tun, || {
                    TempCore::isolated(cfg, profiles.to_vec(), run, lane)
                })
                .and_then(|()| {
                    let slot = self.get(lane)?;
                    let core = slot.as_ref().expect("active");
                    if !core.dropped().is_empty() {
                        bail!("辅助内核拒绝配置")
                    }
                    make(core.mixed_port())
                })
            };
            match result {
                Ok(c) => clients.push(c),
                Err(e) => {
                    tun.ensure_active()?;
                    close_shared_cores(&self.cores[lane..=lane]);
                    self.init_failures
                        .fetch_add(1, std::sync::atomic::Ordering::Release);
                    log(format!("辅助内核初始化失败，降级至 {lane} 个内核：{e}"));
                    break;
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

impl Drop for CoreGuard {
    fn drop(&mut self) {
        close_shared_cores(self.cores.as_ref());
        std::thread::sleep(Duration::from_millis(400));
    }
}

fn close_shared_cores(cores: &[Mutex<Option<TempCore>>]) {
    for slot in cores {
        let mut slot = slot.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(mut core) = slot.take() {
            core.close();
        }
    }
}

pub(crate) fn write_window(run: &Run, stage: &str, label: &str, started: Instant) {
    if crate::util::write_json(
        &run.file(&format!("{stage}-window.json")),
        &serde_json::json!({"ms": started.elapsed().as_millis()}),
    )
    .is_err()
    {
        log("TUN 计时写入失败");
    }
    log(format!(
        "{label} TUN 操作窗口 {:.1}s",
        started.elapsed().as_secs_f64()
    ));
}

pub(crate) fn with_direct_session<T>(
    cfg: &Config,
    action: impl FnOnce(&CoreGuard, &TunGuard) -> Result<T>,
) -> Result<T> {
    let tun = Arc::new(crate::tun::TunGuard::new(cfg)?);
    let core_guard = CoreGuard::default();
    let interrupt_tun = Arc::clone(&tun);
    let interrupt_cores = Arc::clone(&core_guard.cores);
    let _interrupt_clear = interrupt::ClearGuard;
    if !interrupt::set_handler(move || {
        interrupt_tun.restore_or_log();
        close_shared_cores(interrupt_cores.as_ref());
    }) {
        bail!("无法注册 Ctrl-C 清理处理器");
    }
    let result = prepare(cfg, &tun).and_then(|()| action(&core_guard, &tun));
    drop(core_guard);
    tun.finish(result)
}

pub(crate) fn with_direct<T>(
    cfg: &Config,
    run: &Run,
    stage: &str,
    label: &str,
    action: impl FnOnce(&CoreGuard, &TunGuard) -> Result<T>,
) -> Result<T> {
    let tun_started = Instant::now();
    let result = with_direct_session(cfg, action);
    write_window(run, stage, label, tun_started);
    result
}
fn prepare(cfg: &Config, tun: &TunGuard) -> Result<()> {
    tun.disable()?;
    std::thread::sleep(Duration::from_millis(1500));

    let target = cfg.get_str("network.control_target", "1.2.3.4:443");
    let probe_ms = net::control_probe(&target, Duration::from_millis(2500));
    log(format!("控制探测 {probe_ms:.0}ms"));
    let min_ms = cfg.get_f64("network.control_min_ms", 1500.0);
    if probe_ms < min_ms {
        bail!("TUN 仍在拦截流量（控制探测过快），已中止");
    }

    tun.ensure_active()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn close_lane_is_idempotent_and_preserves_other_lanes() {
        let cores = CoreGuard::default();
        cores.disable(2);
        cores.close_lane(1);
        cores.close_lane(1);
        assert!(!cores.disabled(1));
        assert!(cores.disabled(2));
        assert_eq!(cores.started(), 0);
    }
    #[test]
    fn retirement_survives_retry_passes() {
        let cores = CoreGuard::default();
        cores.disable(1);
        for _ in 0..3 {
            assert!(cores.disabled(1));
            assert!(!cores.disabled(0));
        }
    }
    #[test]
    fn limits() {
        assert_eq!(lanes(8, 6), 2);
        assert_eq!(lanes(55, 6), 6);
        assert_eq!(lanes(50, 1), 1);
        assert_eq!(lanes(1, 6), 1);
        assert_eq!(lanes(11, 6), 3);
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
