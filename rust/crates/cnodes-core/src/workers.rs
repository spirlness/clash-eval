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
const MAX_LANES: usize = 12;
#[derive(Default)]
pub(crate) struct CoreGuard {
    pub(crate) dns: net::DnsCache,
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
        let target = lanes(profiles.len(), limit);
        self.collect_clients_with(
            primary,
            target,
            tun,
            |lane| reuse && self.has_lane(lane) && !self.disabled(lane),
            |lane| {
                let slot = self.get(lane)?;
                let core = slot.as_ref().expect("active");
                make(core.mixed_port())
            },
            |lane| {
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
            },
            |lane| close_shared_cores(&self.cores[lane..=lane]),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_clients_with<C: Send>(
        &self,
        primary: C,
        target: usize,
        tun: &TunGuard,
        can_reuse: impl Fn(usize) -> bool,
        reuse_lane: impl Fn(usize) -> Result<C>,
        start_lane: impl Fn(usize) -> Result<C> + Sync,
        close_lane: impl Fn(usize),
    ) -> Result<Vec<C>> {
        let mut clients = vec![primary];
        if target <= 1 {
            return Ok(clients);
        }
        tun.ensure_active()?;
        let mut outcomes: Vec<Option<Result<C>>> = (0..target).map(|_| None).collect();
        let mut to_start = Vec::new();
        for (lane, slot) in outcomes.iter_mut().enumerate().skip(1) {
            if can_reuse(lane) {
                *slot = Some(reuse_lane(lane));
            } else {
                to_start.push(lane);
            }
        }
        if !to_start.is_empty() {
            let started = std::thread::scope(|scope| {
                let start_ref = &start_lane;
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
                    close_lane(lane);
                }
            }
            return Err(err);
        }
        // 按 lane 顺序合并，确保 clients[i] 与 cores.get(i) 严格对齐。
        let mut degraded_at: Option<usize> = None;
        for (lane, slot) in outcomes.into_iter().enumerate().skip(1) {
            match slot.expect("lane outcome populated") {
                Ok(client) if degraded_at.is_none() => clients.push(client),
                Ok(_client) => {
                    close_lane(lane);
                }
                Err(err) => {
                    close_lane(lane);
                    self.init_failures
                        .fetch_add(1, std::sync::atomic::Ordering::Release);
                    if degraded_at.is_none() {
                        degraded_at = Some(lane);
                        log(format!("辅助内核初始化失败，降级至 {lane} 个内核：{err}"));
                    }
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
    check: &dyn Fn() -> Result<()>,
    action: impl FnOnce(&CoreGuard, &TunGuard) -> Result<T>,
) -> Result<T> {
    use crate::bypass::{self, ActiveBypass, BypassMode, BypassSessionGuard};

    let mode = BypassMode::parse(&cfg.get_str("network.bypass_mode", "disable_tun"))?;
    let target = cfg.get_str("network.control_target", "1.2.3.4:443");
    let min_ms = cfg.get_f64("network.control_min_ms", 1500.0);
    let probe_timeout = Duration::from_millis(2500);

    let (tun, _bypass_guard, needs_disable_tun) = match mode {
        BypassMode::DisableTun => (Arc::new(crate::tun::TunGuard::new(cfg)?), None, true),
        BypassMode::Interface => {
            let bind = bypass::resolve_outbound_bind(cfg)?;
            let probe_ms = net::control_probe_with_bind(&target, probe_timeout, Some(&bind));
            log(format!(
                "物理网卡旁路控制探测 {probe_ms:.0}ms（{}）",
                describe_bind(&bind)
            ));
            if probe_ms < min_ms {
                bail!("物理网卡旁路控制探测过快（{probe_ms:.0}ms < {min_ms:.0}ms），流量仍被代理/TUN 拦截");
            }
            let guard = BypassSessionGuard::activate(ActiveBypass {
                outbound: Some(bind),
                core_exe: None,
            });
            (
                Arc::new(crate::tun::TunGuard::new_bypass(cfg)?),
                Some(guard),
                false,
            )
        }
        BypassMode::Process => {
            let alias = bypass::stage_distinct_core_binary(cfg)?;
            bypass::check_process_rules(cfg, &alias)?;
            let probe_ms = net::control_probe_with_bind(&target, probe_timeout, None);
            log(format!("进程规则旁路控制探测 {probe_ms:.0}ms"));
            if probe_ms < min_ms {
                bail!("进程规则旁路控制探测过快（{probe_ms:.0}ms < {min_ms:.0}ms），线上 Clash 仍可能拦截了进程流量");
            }
            let guard = BypassSessionGuard::activate(ActiveBypass {
                outbound: None,
                core_exe: Some(alias),
            });
            (
                Arc::new(crate::tun::TunGuard::new_bypass(cfg)?),
                Some(guard),
                false,
            )
        }
        BypassMode::Auto => try_auto_bypass(cfg, &target, min_ms, probe_timeout)?,
    };

    let core_guard = CoreGuard::default();
    let interrupt_tun = Arc::clone(&tun);
    let interrupt_cores = Arc::clone(&core_guard.cores);
    let _interrupt_clear = interrupt::ClearGuard;
    if !interrupt::set_handler(move || {
        interrupt_tun.cancel();
        interrupt_tun.restore_or_log();
        close_shared_cores(interrupt_cores.as_ref());
    }) {
        bail!("无法注册 Ctrl-C 清理处理器");
    }
    check()?;
    let result = if needs_disable_tun {
        prepare(cfg, &tun).and_then(|()| action(&core_guard, &tun))
    } else {
        tun.ensure_active().and_then(|()| action(&core_guard, &tun))
    };
    drop(core_guard);
    tun.finish(result)
}

fn describe_bind(bind: &crate::bypass::OutboundBind) -> String {
    match bind.ipv4 {
        Some(ip) if !bind.interface_name.is_empty() => format!("{} / {ip}", bind.interface_name),
        Some(ip) => ip.to_string(),
        None => bind.interface_name.clone(),
    }
}

fn try_auto_bypass(
    cfg: &Config,
    target: &str,
    min_ms: f64,
    probe_timeout: Duration,
) -> Result<(
    Arc<TunGuard>,
    Option<crate::bypass::BypassSessionGuard>,
    bool,
)> {
    use crate::bypass::{self, ActiveBypass, BypassSessionGuard};

    if net::tun_state(cfg) == Some(false) {
        let probe_ms = net::control_probe_with_bind(target, probe_timeout, None);
        if probe_ms >= min_ms {
            log(format!(
                "检测到线上 TUN 已关闭（控制探测 {probe_ms:.0}ms），免切换直连扫描"
            ));
            return Ok((Arc::new(TunGuard::new_bypass(cfg)?), None, false));
        }
    }

    let mut fallback_reasons = Vec::new();
    match bypass::resolve_outbound_bind(cfg) {
        Ok(bind) => {
            let probe_ms = net::control_probe_with_bind(target, probe_timeout, Some(&bind));
            if probe_ms >= min_ms {
                log(format!(
                    "启用物理网卡免关 TUN 旁路：{}（控制探测 {probe_ms:.0}ms，线上 TUN 保持开启）",
                    describe_bind(&bind)
                ));
                let guard = BypassSessionGuard::activate(ActiveBypass {
                    outbound: Some(bind),
                    core_exe: None,
                });
                return Ok((Arc::new(TunGuard::new_bypass(cfg)?), Some(guard), false));
            }
            fallback_reasons.push(format!(
                "物理网卡旁路被拦截({probe_ms:.0}ms < {min_ms:.0}ms)"
            ));
        }
        Err(err) => fallback_reasons.push(format!("物理网卡不可用({err:#})")),
    }

    match bypass::stage_distinct_core_binary(cfg).and_then(|alias| {
        bypass::check_process_rules(cfg, &alias)?;
        Ok(alias)
    }) {
        Ok(alias) => {
            let probe_ms = net::control_probe_with_bind(target, probe_timeout, None);
            if probe_ms >= min_ms {
                log(format!(
                    "启用进程规则免关 TUN 旁路：{}（控制探测 {probe_ms:.0}ms，线上 TUN 保持开启）",
                    alias
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("cnodes-mihomo")
                ));
                let guard = BypassSessionGuard::activate(ActiveBypass {
                    outbound: None,
                    core_exe: Some(alias),
                });
                return Ok((Arc::new(TunGuard::new_bypass(cfg)?), Some(guard), false));
            }
            fallback_reasons.push(format!(
                "进程规则旁路被拦截({probe_ms:.0}ms < {min_ms:.0}ms)"
            ));
        }
        Err(err) => fallback_reasons.push(format!("进程规则未就绪({err:#})")),
    }

    log(format!(
        "免关 TUN 旁路未就绪（{}），自动回退至临时关闭 TUN 模式",
        fallback_reasons.join("；")
    ));
    Ok((Arc::new(TunGuard::new(cfg)?), None, true))
}

pub(crate) fn with_direct<T>(
    cfg: &Config,
    run: &Run,
    stage: &str,
    label: &str,
    action: impl FnOnce(&CoreGuard, &TunGuard) -> Result<T>,
) -> Result<T> {
    let tun_started = Instant::now();
    let result = with_direct_session(cfg, &|| Ok(()), action);
    write_window(run, stage, label, tun_started);
    result
}
/// 仅在物理网卡模式、启动内核前运行。预检缓存供后续 TCP 探测复用。
pub(crate) fn check_interface_dns<'a>(
    cfg: &Config,
    tun: &TunGuard,
    nodes: impl Iterator<Item = &'a Node>,
    dns: &net::DnsCache,
) -> Result<()> {
    if crate::bypass::active_outbound().is_none() {
        return Ok(());
    }
    let mut seen = std::collections::HashSet::new();
    let unique: Vec<_> = nodes
        .filter(|node| crate::util::nstr(node, "server").is_some_and(|host| seen.insert(host)))
        .collect();
    let workers = cfg.concurrency()?.scan.tcp_workers;
    if !net::has_fake_dns(&unique, dns, workers)? {
        return Ok(());
    }
    if crate::bypass::BypassMode::parse(&cfg.get_str("network.bypass_mode", ""))?
        != crate::bypass::BypassMode::Auto
    {
        bail!("物理网卡旁路检测到 Fake-IP，无法直连。请关闭 Fake-IP 或使用 --bypass auto");
    }
    log("物理网卡旁路检测到 Fake-IP，回退至临时关闭 TUN 并重新解析");
    crate::bypass::clear_active();
    prepare(cfg, tun)?;
    dns.lock().unwrap_or_else(|e| e.into_inner()).clear();
    if net::has_fake_dns(&unique, dns, workers)? {
        bail!("关闭 TUN 后仍解析到 Fake-IP，请检查 DNS 缓存");
    }
    Ok(())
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
    fn fake_dns_requires_explicit_fallback_and_restores_tun() {
        use crate::bypass::{ActiveBypass, BypassSessionGuard, OutboundBind};
        use serde_json::json;
        let root = tempfile::tempdir().unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut data = crate::config::defaults();
        data["clash"]["controller"] = json!(format!("http://{}", server.server_addr()));
        data["network"]["control_target"] = json!(server.server_addr().to_string());
        data["network"]["control_min_ms"] = json!(0);
        data["network"]["bypass_mode"] = json!("interface");
        let mut cfg = Config {
            data,
            root: root.path().into(),
            source: None,
        };
        let node: Node = serde_json::from_value(json!({"server":"localhost","port":443})).unwrap();
        let dns = net::DnsCache::default();
        dns.lock()
            .unwrap()
            .insert("localhost".into(), Some("198.19.0.1".parse().unwrap()));
        let _guard = BypassSessionGuard::activate(ActiveBypass {
            outbound: Some(OutboundBind {
                interface_name: "test".into(),
                ipv4: None,
                if_index: None,
            }),
            core_exe: None,
        });
        let tun = TunGuard::new_bypass(&cfg).unwrap();
        assert!(
            check_interface_dns(&cfg, &tun, std::iter::once(&node), &dns)
                .unwrap_err()
                .to_string()
                .contains("Fake-IP")
        );
        assert!(server.try_recv().unwrap().is_none());
        cfg.data["network"]["bypass_mode"] = json!("auto");
        let journal = root.path().join("data/tun-recovery.json");
        let log_path = journal.clone();
        let thread = std::thread::spawn(move || {
            let mut enabled = true;
            let mut events = Vec::new();
            for _ in 0..5 {
                let mut req = server
                    .recv_timeout(Duration::from_secs(8))
                    .unwrap()
                    .unwrap();
                if req.method() == &tiny_http::Method::Patch {
                    assert!(log_path.is_file());
                    let body: serde_json::Value = serde_json::from_reader(req.as_reader()).unwrap();
                    enabled = body["tun"]["enable"].as_bool().unwrap();
                    events.push(enabled);
                }
                req.respond(tiny_http::Response::from_string(
                    json!({"tun":{"enable":enabled}}).to_string(),
                ))
                .unwrap();
            }
            events
        });
        check_interface_dns(&cfg, &tun, std::iter::once(&node), &dns).unwrap();
        assert!(crate::bypass::active_outbound().is_none());
        assert_eq!(
            dns.lock().unwrap()["localhost"],
            Some(std::net::Ipv4Addr::LOCALHOST)
        );
        tun.finish(Ok(())).unwrap();
        assert_eq!(thread.join().unwrap(), [false, true]);
        assert!(!journal.exists());
    }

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
        let tun = TunGuard::new_bypass(&cfg).unwrap();
        let cores = CoreGuard::default();
        let barrier = std::sync::Barrier::new(5);
        let closed = Mutex::new(Vec::new());
        // 5 个新辅助核用 Barrier 同步：若非并行启动必然死锁。
        let clients = cores
            .collect_clients_with(
                0usize,
                6,
                &tun,
                |_| false,
                Ok,
                |lane| {
                    barrier.wait();
                    Ok(lane)
                },
                |lane| closed.lock().unwrap().push(lane),
            )
            .unwrap();
        assert_eq!(clients, vec![0, 1, 2, 3, 4, 5]);
        assert!(closed.lock().unwrap().is_empty());
        assert_eq!(cores.init_failures(), 0);

        // 部分失败（lane 2 失败）时保留连续对齐的 [0, 1]，关闭 lane >= 2 且仅对实际失败计数。
        let closed = Mutex::new(Vec::new());
        let clients = cores
            .collect_clients_with(
                0usize,
                6,
                &tun,
                |lane| lane == 1,
                Ok,
                |lane| {
                    if lane == 2 || lane == 4 {
                        bail!("boom {lane}")
                    }
                    Ok(lane)
                },
                |lane| closed.lock().unwrap().push(lane),
            )
            .unwrap();
        assert_eq!(clients, vec![0, 1]);
        assert_eq!(*closed.lock().unwrap(), vec![2, 3, 4, 5]);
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
                |_| false,
                Ok,
                |lane| {
                    tun.ensure_active()?;
                    Ok(lane)
                },
                |lane| closed.lock().unwrap().push(lane),
            )
            .unwrap_err();
        assert!(err.to_string().contains("已取消") || err.to_string().contains("中断"));
        assert_eq!(cores.init_failures(), 0);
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
