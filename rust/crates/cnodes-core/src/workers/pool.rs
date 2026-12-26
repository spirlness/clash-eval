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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::{
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};
const MAX_LANES: usize = 12;

/// 单核 `IN-USER` 直连路由上下文；多个工作线程共享只读路由表与控制器句柄。
#[derive(Clone)]
pub(crate) struct DirectRoute {
    pub(crate) mixed_port: i64,
    pub(crate) secret: String,
    pub(crate) users: Arc<HashMap<String, String>>,
    pub(crate) control: crate::core::CoreClient,
}

impl DirectRoute {
    // Build independent clients in parallel. Never share an authentication slot between workers.
    pub(crate) fn clients(&self, width: usize) -> Result<Vec<DirectWorkerClient>> {
        use rayon::prelude::*;
        (0..width)
            .into_par_iter()
            .map(|_| {
                DirectWorkerClient::new(self.mixed_port, &self.secret, Duration::from_secs(12))
            })
            .collect()
    }

    pub(crate) fn username(&self, name: &str) -> Result<&str> {
        self.users
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| anyhow::anyhow!("直连路由缺少节点映射：{name}"))
    }
}

/// 每个并发工作线程独占的复用型代理客户端。
///
/// 通过 `reqwest::Proxy::custom` 在每次建连前读取当前节点的代理凭据，
/// 避免逐节点重建 tokio runtime 与 rustls 根证书池；
/// 未调用 `select` 或已 `clear` 时默认返回无凭据的本地代理地址（fail-closed，触发 407，绝不直连外网）。
pub(crate) struct DirectWorkerClient {
    base: reqwest::Url,
    authed_base: reqwest::Url,
    current: Arc<RwLock<reqwest::Url>>,
    client: reqwest::blocking::Client,
}

impl DirectWorkerClient {
    pub(crate) fn new(mixed_port: i64, secret: &str, timeout: Duration) -> Result<Self> {
        let base = reqwest::Url::parse(&format!("http://127.0.0.1:{mixed_port}"))?;
        let mut authed_base = base.clone();
        authed_base
            .set_password(Some(secret))
            .map_err(|()| anyhow::anyhow!("无法设置直连路由密码"))?;
        let current = Arc::new(RwLock::new(base.clone()));
        let slot = Arc::clone(&current);
        let proxy = reqwest::Proxy::custom(move |_| {
            Some(slot.read().unwrap_or_else(|e| e.into_inner()).clone())
        });
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .proxy(proxy)
            .timeout(timeout)
            .pool_max_idle_per_host(0)
            .build()?;
        Ok(Self {
            base,
            authed_base,
            current,
            client,
        })
    }

    pub(crate) fn select(&self, username: &str) -> Result<()> {
        let mut url = self.authed_base.clone();
        url.set_username(username)
            .map_err(|()| anyhow::anyhow!("无法设置直连路由用户名"))?;
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = url;
        Ok(())
    }

    /// 清除当前节点凭据，恢复为无凭据本地代理（fail-closed，返回 407）。
    pub(crate) fn clear(&self) {
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = self.base.clone();
    }

    pub(crate) fn client(&self) -> &reqwest::blocking::Client {
        &self.client
    }
}

struct DirectClientCache {
    mixed_port: i64,
    secret: String,
    clients: Vec<DirectWorkerClient>,
}

impl DirectClientCache {
    fn matches(&self, direct: &DirectRoute) -> bool {
        self.mixed_port == direct.mixed_port && self.secret == direct.secret
    }
}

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

fn index_loaded_nodes(nodes: &[Node]) -> HashMap<&str, &Node> {
    nodes
        .iter()
        .map(|n| (crate::util::nstr(n, "name").unwrap_or(""), n))
        .collect()
}

fn match_loaded_identities(loaded_nodes: &[Node], profiles: &[Node]) -> bool {
    let loaded = index_loaded_nodes(loaded_nodes);
    profiles.iter().all(|n| {
        loaded
            .get(crate::util::nstr(n, "name").unwrap_or(""))
            .is_some_and(|loaded_node| {
                crate::util::identity_key(loaded_node) == crate::util::identity_key(n)
            })
    })
}

fn match_primary_names(loaded_nodes: &[Node], sel: &[Node]) -> Option<Vec<String>> {
    let loaded = index_loaded_nodes(loaded_nodes);
    let mut seen = HashSet::with_capacity(sel.len());
    let mut names = Vec::with_capacity(sel.len());
    for node in sel {
        let name = crate::util::nstr(node, "name").unwrap_or("");
        if name.is_empty()
            || loaded.get(name).is_none_or(|loaded_node| {
                crate::util::identity_key(loaded_node) != crate::util::identity_key(node)
            })
            || !seen.insert(name)
        {
            return None;
        }
        names.push(name.to_owned());
    }
    Some(names)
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
    direct_mode: AtomicBool,
    direct_working: std::sync::atomic::AtomicU64,
    returned: AtomicUsize,
    switch_us: AtomicUsize,
    wait_us: AtomicUsize,
    request_us: AtomicUsize,
    switches: AtomicUsize,
}
impl ProbeStats {
    fn clear_counters(&self, planned: usize) {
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
        self.direct_working.store(0, Ordering::Relaxed);
        self.planned.store(planned, Ordering::Relaxed);
    }
    fn reset(&self, planned: usize) {
        self.clear_counters(planned);
        self.direct_mode.store(false, Ordering::Relaxed);
    }
    fn reset_direct(&self, planned: usize) {
        self.clear_counters(planned);
        self.direct_mode.store(true, Ordering::Relaxed);
    }
    pub(crate) fn set_planned(&self, planned: usize) {
        self.planned.store(planned, Ordering::Relaxed);
    }
    pub(crate) fn mark_direct_worker(&self, index: usize) {
        if index < 64 {
            self.direct_working
                .fetch_or(1u64 << index, Ordering::Relaxed);
        }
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
        let is_direct = self.direct_mode.load(Ordering::Relaxed);
        metrics["routing_mode"] = if is_direct { "direct" } else { "global" }.into();
        metrics["working_lanes"] = if is_direct {
            self.direct_working.load(Ordering::Relaxed).count_ones() as usize
        } else {
            self.working.load(Ordering::Relaxed).count_ones() as usize
        }
        .into();
    }
}

#[derive(Default)]
pub(crate) struct CorePool {
    pub(crate) dns: net::DnsCache,
    pub(crate) stats: ProbeStats,
    aborted: std::sync::atomic::AtomicBool,
    retired: [std::sync::atomic::AtomicBool; MAX_LANES],
    init_failures: std::sync::atomic::AtomicUsize,
    direct_clients: Mutex<Option<DirectClientCache>>,
    pub(super) starting: Arc<RwLock<()>>,
    pub(super) cores: Arc<[Mutex<Option<TempCore>>; MAX_LANES]>,
}

impl CorePool {
    pub(crate) fn clear_retired_lanes(&self) {
        for flag in &self.retired[1..] {
            flag.store(false, Ordering::Release);
        }
    }

    pub(crate) fn set_direct_planned(&self, planned: usize) {
        self.stats.set_planned(planned);
    }

    pub(crate) fn take_direct_clients(
        &self,
        direct: &DirectRoute,
        width: usize,
    ) -> Result<Vec<DirectWorkerClient>> {
        let mut cached = {
            let mut slot = self
                .direct_clients
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match slot.take() {
                Some(cache) if cache.matches(direct) => cache.clients,
                _ => Vec::new(),
            }
        };
        for client in &cached {
            client.clear();
        }
        if cached.len() < width {
            let missing = width - cached.len();
            cached.extend(direct.clients(missing)?);
        }
        Ok(cached)
    }

    pub(crate) fn put_direct_clients(
        &self,
        direct: &DirectRoute,
        mut clients: Vec<DirectWorkerClient>,
    ) {
        if clients.is_empty() {
            return;
        }
        for client in &clients {
            client.clear();
        }
        let mut slot = self
            .direct_clients
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = slot.as_mut() {
            if existing.matches(direct) {
                existing.clients.append(&mut clients);
                return;
            }
        }
        *slot = Some(DirectClientCache {
            mixed_port: direct.mixed_port,
            secret: direct.secret.clone(),
            clients,
        });
    }

    fn clear_direct_clients(&self) {
        *self
            .direct_clients
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub(crate) fn primary_direct_route(&self) -> Result<Option<DirectRoute>> {
        let slot = self.get(0)?;
        let core = slot.as_ref().expect("active");
        if !core.direct_routing() {
            return Ok(None);
        }
        Ok(Some(DirectRoute {
            mixed_port: core.mixed_port(),
            secret: core.secret().to_string(),
            users: core.route_users(),
            control: core.control(),
        }))
    }

    pub(crate) fn begin_direct(&self, workers: usize) {
        for lane in 1..MAX_LANES {
            if self.has_lane(lane) {
                self.close_lane(lane);
            }
            self.retired[lane].store(false, Ordering::Relaxed);
        }
        self.init_failures.store(0, Ordering::Relaxed);
        self.aborted.store(false, Ordering::Release);
        self.stats.reset_direct(workers);
    }

    pub(crate) fn ensure_primary_running(&self, control: &crate::core::CoreClient) -> Result<()> {
        if self.aborted.load(Ordering::Acquire) {
            bail!("主内核失效，停止调度")
        }
        if let Err(err) = control.ensure_running() {
            self.aborted.store(true, Ordering::Release);
            return Err(err);
        }
        Ok(())
    }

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
        if lane == 0 {
            self.clear_direct_clients();
        }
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
        match_loaded_identities(core.nodes(), profiles)
    }
    pub(crate) fn reusable_primary_names(&self, sel: &[Node]) -> Option<Vec<String>> {
        if self.started() == 0 {
            return None;
        }
        let slot = self.get(0).ok()?;
        let primary = slot.as_ref()?;
        primary.control().ensure_running().ok()?;
        match_primary_names(primary.nodes(), sel)
    }
    fn has_lane(&self, lane: usize) -> bool {
        self.cores[lane]
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .is_some()
    }
    pub(crate) fn close_all(&self) {
        self.clear_direct_clients();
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
        let mut pending = create()?;
        pending.restrict_endpoints(&self.dns, tun)?;
        // 各槽位可并行启动。取消后，中断线程等所有启动者交接进程或完成清理。
        // core 必须在读锁之后声明，保证错误返回时先析构子进程再释放锁。
        let _starting = self.starting.read().unwrap_or_else(|e| e.into_inner());
        let mut core = pending;
        tun.ensure_active()?;
        core.prepare_while(|| tun.ensure_active())?;
        tun.ensure_active()?;
        core.start_while(|| tun.ensure_active())?;
        let mut slot = self.cores[lane]
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Err(err) = tun.ensure_active() {
            drop(slot);
            core.close();
            return Err(err);
        }
        if lane == 0 {
            self.clear_direct_clients();
        }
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
        // Only retain the grace period when a child could not be reaped.
        if !close_and_confirm(self.cores.as_ref()) {
            std::thread::sleep(Duration::from_millis(400));
        }
    }
}

pub(super) fn close_shared_cores(cores: &[Mutex<Option<TempCore>>]) {
    close_and_confirm(cores);
}

fn close_and_confirm(cores: &[Mutex<Option<TempCore>>]) -> bool {
    let mut exited = true;
    for slot in cores {
        let mut slot = slot.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(mut core) = slot.take() {
            exited &= core.close_confirmed();
        }
    }
    exited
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
            settings: crate::schema::Settings::default(),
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
        let loaded_nodes = [n1.clone(), n2.clone()];
        let loaded = index_loaded_nodes(&loaded_nodes);
        assert_eq!(loaded.len(), 2);
        assert_eq!(
            crate::util::identity_key(loaded["a"]),
            crate::util::identity_key(&n1)
        );
        assert_eq!(
            match_primary_names(&[n1.clone(), n2.clone()], &[n2.clone(), n1.clone()]),
            Some(vec!["b".to_string(), "a".to_string()])
        );
        assert!(match_loaded_identities(
            &[n1.clone(), n2.clone()],
            std::slice::from_ref(&n1)
        ));

        // 同名节点后者覆盖前者（与原 HashMap collect 语义一致）。
        let mut n1_override = n1.clone();
        n1_override.insert("uuid".into(), serde_json::json!("u1-new"));
        assert!(match_primary_names(
            &[n1.clone(), n1_override.clone()],
            std::slice::from_ref(&n1)
        )
        .is_none());
        assert_eq!(
            match_primary_names(
                &[n1.clone(), n1_override.clone()],
                std::slice::from_ref(&n1_override)
            ),
            Some(vec!["a".to_string()])
        );

        let cores = CorePool::default();
        // 无主核直接拒绝复用。
        assert!(cores
            .reusable_primary_names(std::slice::from_ref(&n1))
            .is_none());

        // 同名不同凭据、重复名称、空名称均应无法匹配。
        let mut wrong_cred = n1.clone();
        wrong_cred.insert("uuid".into(), serde_json::json!("u-other"));
        assert!(
            match_primary_names(&[n1.clone(), n2.clone()], std::slice::from_ref(&wrong_cred))
                .is_none()
        );
        assert!(!match_loaded_identities(
            &[n1.clone(), n2.clone()],
            std::slice::from_ref(&wrong_cred)
        ));
        assert!(
            match_primary_names(&[n1.clone(), n2.clone()], &[n1.clone(), n1.clone()]).is_none()
        );
        let empty_name: Node = serde_json::from_value(serde_json::json!({
            "name": "", "type": "vless", "server": "c.example", "port": 443, "uuid": "u3"
        }))
        .unwrap();
        assert!(match_primary_names(
            std::slice::from_ref(&empty_name),
            std::slice::from_ref(&empty_name)
        )
        .is_none());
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

    #[test]
    fn direct_worker_client_switches_proxy_auth_and_fails_closed() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let seen = Arc::clone(&captured);
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let mut auth = None;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("proxy-authorization") {
                            auth = Some(v.trim().to_string());
                        }
                    }
                }
                seen.lock()
                    .unwrap()
                    .push((req_line.trim().to_string(), auth));
                let _ = stream.write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });

        let worker =
            DirectWorkerClient::new(i64::from(port), "pw", Duration::from_secs(3)).unwrap();
        // 1) 未调用 select 时仍命中本地代理且不携带凭据（fail-closed）
        let r0 = worker
            .client()
            .get("http://example.invalid/0")
            .send()
            .unwrap();
        assert_eq!(r0.status().as_u16(), 407);
        // 2) HTTP 请求动态携带 u0001:pw
        worker.select("u0001").unwrap();
        let r1 = worker
            .client()
            .get("http://example.invalid/1")
            .send()
            .unwrap();
        assert_eq!(r1.status().as_u16(), 407);
        // 3) HTTPS CONNECT 隧道阶段同样携带 u0002:pw
        worker.select("u0002").unwrap();
        let _ = worker.client().get("https://example.invalid/2").send();
        // 4) clear() 后必须回退为无凭据 base（fail-closed）
        worker.clear();
        let r3 = worker
            .client()
            .get("http://example.invalid/3")
            .send()
            .unwrap();
        assert_eq!(r3.status().as_u16(), 407);

        server.join().unwrap();
        let logs = captured.lock().unwrap();
        assert_eq!(logs.len(), 4);
        assert!(logs[0].0.starts_with("GET http://example.invalid/0"));
        assert_eq!(logs[0].1, None);
        assert!(logs[1].0.starts_with("GET http://example.invalid/1"));
        assert_eq!(logs[1].1.as_deref(), Some("Basic dTAwMDE6cHc="));
        assert!(logs[2].0.starts_with("CONNECT example.invalid:443"));
        assert_eq!(logs[2].1.as_deref(), Some("Basic dTAwMDI6cHc="));
        assert!(logs[3].0.starts_with("GET http://example.invalid/3"));
        assert_eq!(logs[3].1, None);
    }

    #[test]
    fn direct_worker_client_preserves_special_password_and_clean_base() {
        let worker = DirectWorkerClient::new(7893, "p:w@1/2#", Duration::from_secs(3)).unwrap();
        assert_eq!(worker.base.username(), "");
        assert_eq!(worker.base.password(), None);
        assert_eq!(worker.authed_base.username(), "");
        assert!(worker.authed_base.password().is_some());

        worker.select("u0007").unwrap();
        let selected = worker.current.read().unwrap().clone();
        assert_eq!(selected.username(), "u0007");
        assert_eq!(selected.password(), worker.authed_base.password());

        worker.clear();
        let cleared = worker.current.read().unwrap().clone();
        assert_eq!(cleared.username(), "");
        assert_eq!(cleared.password(), None);
    }

    #[test]
    fn probe_stats_direct_mode_handles_64_workers_without_shift_overflow() {
        let stats = ProbeStats::default();
        stats.reset_direct(64);
        for i in 0..64 {
            stats.mark_direct_worker(i);
            stats.mark_direct_worker(i);
        }
        let mut metrics = serde_json::json!({});
        stats.record(&mut metrics);
        assert_eq!(metrics["routing_mode"], "direct");
        assert_eq!(metrics["planned_lanes"], 64);
        assert_eq!(metrics["working_lanes"], 64);
        assert_eq!(metrics["switches"], 0);
    }

    #[test]
    fn direct_client_cache_clears_credentials_on_reuse() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = i64::from(listener.local_addr().unwrap().port());
        let captured = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let seen = Arc::clone(&captured);
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut auth = None;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("proxy-authorization") {
                            auth = Some(v.trim().to_string());
                        }
                    }
                }
                seen.lock().unwrap().push(auth);
                let _ = stream.write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });

        let route = DirectRoute {
            mixed_port: port,
            secret: "pw".to_string(),
            users: Arc::new(HashMap::new()),
            control: crate::core::CoreClient::test_handle(port),
        };
        let pool = CorePool::default();
        let clients = pool.take_direct_clients(&route, 1).unwrap();
        clients[0].select("u0001").unwrap();
        let r1 = clients[0]
            .client()
            .get("http://example.invalid/1")
            .send()
            .unwrap();
        assert_eq!(r1.status().as_u16(), 407);

        pool.put_direct_clients(&route, clients);
        let reused = pool.take_direct_clients(&route, 1).unwrap();
        let r2 = reused[0]
            .client()
            .get("http://example.invalid/2")
            .send()
            .unwrap();
        assert_eq!(r2.status().as_u16(), 407);

        server.join().unwrap();
        let auths = captured.lock().unwrap();
        assert_eq!(auths.len(), 2);
        assert_eq!(auths[0].as_deref(), Some("Basic dTAwMDE6cHc="));
        assert_eq!(auths[1], None);
    }
}
