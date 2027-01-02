use super::*;

const CF_TRACE_URL: &str = "https://www.cloudflare.com/cdn-cgi/trace";
const IPAPI_EXIT_URL: &str = "http://ip-api.com/json/?fields=countryCode,city,query,isp";
const MAX_EXIT_RESPONSE_BYTES: u64 = 16 * 1024;
const CF_TRACE_TIMEOUT: Duration = Duration::from_secs(6);
const IPAPI_TIMEOUT: Duration = Duration::from_secs(5);
const IPAPI_RETRY_DELAY: Duration = Duration::from_millis(500);

struct ExitInfo {
    exit: Value,
    /// `None` 表示不写 `_exit_city`（Cloudflare 分支）。
    city: Option<Value>,
    ip: Value,
    isp: Value,
}

fn read_limited_text(resp: reqwest::blocking::Response) -> Result<String> {
    use std::io::Read;
    let mut buf = Vec::new();
    resp.take(MAX_EXIT_RESPONSE_BYTES + 1)
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_EXIT_RESPONSE_BYTES {
        bail!("出口探测响应超过 {MAX_EXIT_RESPONSE_BYTES} 字节");
    }
    Ok(String::from_utf8(buf)?)
}

fn valid_exit_cc(cc: &str) -> bool {
    cc.len() == 2 && cc.bytes().all(|b| b.is_ascii_uppercase()) && cc != "XX"
}

fn sleep_cancellable(total: Duration, cancelled: &dyn Fn() -> bool) -> bool {
    let deadline = Instant::now() + total;
    loop {
        if cancelled() {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(50)));
    }
}

fn probe_exit(
    client: &reqwest::blocking::Client,
    cancelled: &dyn Fn() -> bool,
) -> Result<ExitInfo> {
    probe_exit_with_urls(
        client,
        CF_TRACE_URL,
        IPAPI_EXIT_URL,
        IPAPI_RETRY_DELAY,
        cancelled,
    )
}

fn probe_exit_with_urls(
    client: &reqwest::blocking::Client,
    cf_url: &str,
    ipapi_url: &str,
    retry_delay: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<ExitInfo> {
    // 保留 send() 立即失败：代理 CONNECT 报错（含回放夹具 502）不回退 ip-api，
    // 避免破坏 replay.cjs 的请求数契约并防止死节点额外等待。
    let resp = client.get(cf_url).timeout(CF_TRACE_TIMEOUT).send()?;
    if resp.status().is_success() {
        if let Ok(text) = read_limited_text(resp) {
            let mut loc: Option<String> = None;
            let mut ip: Option<String> = None;
            for line in text.lines() {
                if let Some((key, value)) = line.split_once('=') {
                    let trimmed = value.trim();
                    match key.trim() {
                        "loc" => loc = Some(trimmed.to_string()),
                        "ip" => ip = Some(trimmed.to_string()),
                        _ => {}
                    }
                }
            }
            if let Some(cc) = loc
                .map(|v| v.to_ascii_uppercase())
                .filter(|v| valid_exit_cc(v))
            {
                return Ok(ExitInfo {
                    exit: Value::String(cc),
                    city: None,
                    ip: ip
                        .filter(|s| !s.is_empty())
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                    isp: Value::String("cloudflare".to_string()),
                });
            }
        }
    }
    if cancelled() {
        bail!("已中断");
    }
    ipapi_exit_with_url(client, ipapi_url, retry_delay, cancelled)
}

fn ipapi_exit_with_url(
    client: &reqwest::blocking::Client,
    url: &str,
    retry_delay: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<ExitInfo> {
    for attempt in 0..2u64 {
        if cancelled() {
            bail!("已中断");
        }
        // 本 workspace 的 reqwest 未启用 json feature，手动限长读取并解析响应文本。
        let parsed = client
            .get(url)
            .timeout(IPAPI_TIMEOUT)
            .send()
            .and_then(|resp| resp.error_for_status())
            .map_err(anyhow::Error::from)
            .and_then(read_limited_text)
            .and_then(|text| serde_json::from_str::<Value>(&text).map_err(anyhow::Error::from))
            .and_then(|value| {
                let map = value
                    .as_object()
                    .cloned()
                    .ok_or_else(|| anyhow!("ip-api 返回格式错误"))?;
                let cc = map
                    .get("countryCode")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_uppercase())
                    .filter(|s| valid_exit_cc(s))
                    .ok_or_else(|| anyhow!("ip-api 未返回有效 countryCode"))?;
                let opt_str = |key: &str| {
                    map.get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| Value::String(s.to_string()))
                        .unwrap_or(Value::Null)
                };
                Ok(ExitInfo {
                    exit: Value::String(cc),
                    city: Some(opt_str("city")),
                    ip: opt_str("query"),
                    isp: opt_str("isp"),
                })
            });
        match parsed {
            Ok(info) => return Ok(info),
            Err(_) if attempt == 0 => {
                if sleep_cancellable(retry_delay, cancelled) {
                    bail!("已中断");
                }
            }
            Err(err) => return Err(err.context("出口查询重试失败")),
        }
    }
    Err(anyhow!("ip-api failed"))
}

fn exit_client(mixed_port: i64) -> Result<reqwest::blocking::Client> {
    // GLOBAL 在建立代理连接时生效，每个节点的探测都使用新连接；禁止跟随不可信代理返回的重定向。
    Ok(reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .proxy(reqwest::Proxy::all(format!(
            "http://127.0.0.1:{mixed_port}"
        ))?)
        .timeout(Duration::from_secs(12))
        .pool_max_idle_per_host(0)
        .build()?)
}

type ExitClients = Vec<crate::workers::DirectWorkerClient>;

#[derive(Default)]
pub(super) struct EarlyExits {
    clients: ExitClients,
    results: HashMap<String, Result<ExitInfo>>,
    pub(super) drain_ms: u128,
    pub(super) completed: usize,
}

/// Start a bounded first pass while the last handshake rounds are running.
/// A full queue leaves the sample for normal dispatch. Even failed probes are
/// recorded so that the existing retry policy sees exactly one first attempt.
pub(super) fn overlap(
    cfg: &Config,
    cores: &CorePool,
    tun: &crate::tun::TunGuard,
    count: usize,
    measure: impl FnOnce(Option<&std::sync::mpsc::SyncSender<String>>) -> Result<handshake::Report>,
) -> Result<(handshake::Report, EarlyExits)> {
    let concurrency = cfg.concurrency()?.scan;
    let width = (concurrency.exit_concurrency / 2).min(concurrency.handshake_workers / 2);
    if count < 64 || width == 0 || cfg.get_i64("scan.refine_rounds", 2) == 0 {
        return Ok((measure(None)?, EarlyExits::default()));
    }
    let Some(route) = cores.primary_direct_route()? else {
        return Ok((measure(None)?, EarlyExits::default()));
    };
    // Reset before the handshake starts its auxiliary core, never during its lease.
    cores.begin_direct(concurrency.exit_concurrency);
    let clients = cores.take_direct_clients(&route, concurrency.exit_concurrency)?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(width.saturating_mul(4).max(width));
    let rx = Mutex::new(rx);
    let results = Mutex::new(HashMap::new());
    let consume = |index: usize| -> Result<()> {
        loop {
            let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
            let Ok(name) = job else { return Ok(()) };
            tun.ensure_active()?;
            let result = direct_probe(cores, &route, &clients[index], index, &name, tun)?;
            results
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(name, result);
        }
    };
    let results_ref = &results;
    let (report, end, completed) = std::thread::scope(move |scope| -> Result<_> {
        let handles: Vec<_> = (0..width)
            .map(|i| scope.spawn(move || consume(i)))
            .collect();
        let report = measure(Some(&tx));
        drop(tx);
        let end = Instant::now();
        let completed = results_ref.lock().unwrap_or_else(|e| e.into_inner()).len();
        let mut worker_err: Option<anyhow::Error> = None;
        for h in handles {
            match h.join() {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    if worker_err.is_none() {
                        worker_err = Some(err);
                    }
                }
                Err(_) => {
                    if worker_err.is_none() {
                        worker_err = Some(anyhow!("出口探测线程异常"));
                    }
                }
            }
        }
        let report = report?;
        if let Some(err) = worker_err {
            return Err(err);
        }
        Ok((report, end, completed))
    })?;
    Ok((
        report,
        EarlyExits {
            clients,
            results: results.into_inner().unwrap_or_else(|e| e.into_inner()),
            drain_ms: end.elapsed().as_millis(),
            completed,
        },
    ))
}

fn direct_probe(
    cores: &CorePool,
    direct: &crate::workers::DirectRoute,
    worker: &crate::workers::DirectWorkerClient,
    index: usize,
    name: &str,
    tun: &crate::tun::TunGuard,
) -> Result<Result<ExitInfo>> {
    cores.ensure_primary_running(&direct.control)?;
    worker.select(direct.username(name)?)?;
    let result = cores
        .stats
        .request(|| probe_exit(worker.client(), &|| tun.cancelled()));
    tun.ensure_active()?;
    cores.ensure_primary_running(&direct.control)?;
    cores.stats.mark_direct_worker(index);
    Ok(result)
}

pub(super) fn probe_exits(
    cfg: &Config,
    run: &Run,
    cores: &CorePool,
    tun: &crate::tun::TunGuard,
    nodes: &mut [Node],
    mut early: EarlyExits,
) -> Result<usize> {
    // 清理握手辅助核（slot 1）可能遗留的退役标记，避免污染出口阶段的 switch_failures。
    cores.clear_retired_lanes();
    if nodes.is_empty() {
        if !early.clients.is_empty() {
            if let Some(direct) = cores.primary_direct_route()? {
                cores.put_direct_clients(&direct, early.clients);
            }
            cores.set_direct_planned(0);
        }
        return Ok(0);
    }
    if let Some(direct) = cores.primary_direct_route()? {
        let workers = cfg
            .concurrency()?
            .scan
            .exit_concurrency
            .min(nodes.len())
            .max(1);
        let clients = if early.clients.is_empty() {
            cores.begin_direct(workers);
            cores.take_direct_clients(&direct, workers)?
        } else {
            cores.set_direct_planned(workers);
            early.clients
        };
        let mut pending = Vec::new();
        for node in nodes.iter_mut() {
            if let Some(result) = early.results.remove(&node_name(node)) {
                probe_node_exit(node, result);
            } else {
                pending.push(node);
            }
        }
        anyhow::ensure!(early.results.is_empty(), "出口探测结果未匹配节点");
        log(format!(
            "出口探测剩余 {} 条，直连路由并发 {workers}",
            pending.len()
        ));
        let outcome = exit_pass_direct(cores, tun, &direct, &clients[..workers], pending, "出口")
            .and_then(|()| {
                if !cfg.concurrency()?.scan.retry_exit {
                    return Ok(0);
                }
                retry_unknown_with_mode(
                    nodes,
                    workers,
                    true,
                    || {
                        tun.ensure_active()?;
                        sleep_cancellable(Duration::from_secs(2), &|| tun.cancelled());
                        tun.ensure_active()
                    },
                    |width, items, label| {
                        exit_pass_direct(cores, tun, &direct, &clients[..width], items, label)
                    },
                )
            });
        cores.put_direct_clients(&direct, clients);
        return outcome;
    }
    let profiles: Vec<_> = nodes.iter().map(util::strip_meta).collect();
    let clients = cores.clients(&crate::workers::ClientRequest {
        cfg,
        run,
        tun,
        profiles: &profiles,
        limit: cfg.concurrency()?.scan.exit_workers,
        make: exit_client,
    })?;
    log(format!(
        "出口探测开始：{} 条，{} 个临时内核",
        nodes.len(),
        clients.len()
    ));
    // 传入 nodes 已按 `_best` 升序排列；不反转装栈，使 `pop()` 从尾部先派出最慢节点（LPT）。
    exit_pass(
        cores,
        tun,
        &clients,
        clients.len(),
        nodes.iter_mut().collect(),
        "出口",
    )?;
    if !cfg.concurrency()?.scan.retry_exit {
        return Ok(0);
    }
    retry_unknown(
        nodes,
        clients.len(),
        || {
            tun.ensure_active()?;
            sleep_cancellable(Duration::from_secs(2), &|| tun.cancelled());
            tun.ensure_active()
        },
        |width, items, label| exit_pass(cores, tun, &clients, width, items, label),
    )
}

fn retry_width(lanes: usize, burst: bool, direct_routing: bool) -> usize {
    let cap = if direct_routing {
        if burst {
            8
        } else {
            16
        }
    } else if burst {
        2
    } else {
        4
    };
    lanes.min(cap)
}

fn retry_unknown(
    nodes: &mut [Node],
    lanes: usize,
    wait: impl FnMut() -> Result<()>,
    pass: impl FnMut(usize, Vec<&mut Node>, &'static str) -> Result<()>,
) -> Result<usize> {
    retry_unknown_with_mode(nodes, lanes, false, wait, pass)
}

fn retry_unknown_with_mode(
    nodes: &mut [Node],
    lanes: usize,
    direct_routing: bool,
    mut wait: impl FnMut() -> Result<()>,
    mut pass: impl FnMut(usize, Vec<&mut Node>, &'static str) -> Result<()>,
) -> Result<usize> {
    let count = nodes.iter().filter(|n| unknown_exit(n)).count();
    if count == 0 {
        return Ok(0);
    }
    let burst = exit_burst(count, nodes.len());
    let width = retry_width(lanes, burst, direct_routing);
    for round in 0..=usize::from(burst) {
        let mut jobs = nodes
            .iter_mut()
            .filter(|n| unknown_exit(n))
            .collect::<Vec<_>>();
        if jobs.is_empty() {
            break;
        }
        if burst {
            wait()?;
        }
        if round == 0 {
            jobs.reverse()
        }
        pass(
            width,
            jobs,
            if round == 0 {
                "出口复核"
            } else {
                "出口集中失败复核"
            },
        )?;
    }
    let remaining = nodes.iter().filter(|n| unknown_exit(n)).count();
    log(format!(
        "出口复核 {count}，恢复 {}，仍未知 {remaining}",
        count - remaining
    ));
    Ok(count)
}
pub(super) fn exit_burst(missing: usize, total: usize) -> bool {
    missing >= 3 && missing >= total.div_ceil(3)
}
pub(super) fn unknown_exit(node: &Node) -> bool {
    nstr(node, "_exit").is_none_or(|cc| !valid_exit_cc(cc))
}
fn exit_pass(
    cores: &CorePool,
    tun: &crate::tun::TunGuard,
    clients: &[crate::workers::Lane<reqwest::blocking::Client>],
    width: usize,
    nodes: Vec<&mut Node>,
    label: &'static str,
) -> Result<()> {
    let progress = crate::progress::Progress::new(label, nodes.len());
    let clients: Vec<_> = clients
        .iter()
        .filter(|l| !cores.disabled(l.slot))
        .take(width)
        .collect();
    let pending = Mutex::new(nodes);
    let work = |index: usize| -> Result<()> {
        let lane = clients[index].slot;
        if cores.disabled(lane) {
            return Ok(());
        }
        let client = &clients[index].client;
        loop {
            tun.ensure_active()?;
            let next = pending.lock().unwrap_or_else(|err| err.into_inner()).pop();
            let Some(node) = next else { return Ok(()) };
            if !cores.switch(lane, &node_name(node))? {
                pending
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .push(node);
                return Ok(());
            }
            tun.ensure_active()?;
            let result = cores
                .stats
                .request(|| probe_exit(client, &|| tun.cancelled()));
            tun.ensure_active()?;
            if !cores.completed(lane)? {
                pending.lock().unwrap_or_else(|e| e.into_inner()).push(node);
                return Ok(());
            }
            probe_node_exit(node, result);
            progress.tick();
            cores.stats.wait(Duration::from_millis(150));
        }
    };
    crate::workers::drain(clients.len(), work)
}

fn exit_pass_direct(
    cores: &CorePool,
    tun: &crate::tun::TunGuard,
    direct: &crate::workers::DirectRoute,
    workers: &[crate::workers::DirectWorkerClient],
    nodes: Vec<&mut Node>,
    label: &'static str,
) -> Result<()> {
    if nodes.is_empty() {
        return Ok(());
    }
    let width = workers.len().min(nodes.len());
    let progress = crate::progress::Progress::new(label, nodes.len());
    let pending = Mutex::new(nodes);
    let work = |index: usize| -> Result<()> {
        let worker = &workers[index];
        loop {
            tun.ensure_active()?;
            let next = pending.lock().unwrap_or_else(|err| err.into_inner()).pop();
            let Some(node) = next else { return Ok(()) };
            let result = direct_probe(cores, direct, worker, index, &node_name(node), tun)?;
            probe_node_exit(node, result);
            progress.tick();
        }
    };
    crate::workers::drain(width, work)
}

fn probe_node_exit(node: &mut Node, result: Result<ExitInfo>) {
    let kind = nstr(node, "type").unwrap_or_default().to_string();
    let server = server_string(node);
    let port = util::ni64_or(node, "port", 0);
    let best = util::ni64_or(node, "_best", 0);
    match result {
        Ok(exit) => {
            node.insert("_exit".to_string(), exit.exit);
            if let Some(city) = exit.city {
                node.insert("_exit_city".to_string(), city);
            }
            node.insert("_exit_ip".to_string(), exit.ip);
            node.insert("_isp".to_string(), exit.isp);
            log(format!(
                "  E {best:>5}ms {kind:<9} {server}:{port} -> {} {}",
                node.get("_exit").map(value_string).unwrap_or_default(),
                node.get("_exit_ip").map(value_string).unwrap_or_default(),
            ));
        }
        Err(err) => {
            node.insert("_exit".to_string(), Value::Null);
            log(format!(
                "  E {best:>5}ms {kind:<9} {server}:{port} -> 失败 {err}"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    fn local_client() -> reqwest::blocking::Client {
        reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
    }

    fn spawn_responder(
        responses: Vec<(u16, String)>,
    ) -> (String, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let addr = server.server_addr().to_ip().unwrap();
        let url = format!("http://{addr}/probe");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let server_bg = Arc::clone(&server);
        let handle = std::thread::spawn(move || {
            for (status, body) in responses {
                let Ok(req) = server_bg.recv() else { break };
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let resp = tiny_http::Response::from_string(body)
                    .with_status_code(tiny_http::StatusCode(status));
                let _ = req.respond(resp);
            }
        });
        (url, hits, handle)
    }

    fn unused_url() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        format!("http://127.0.0.1:{port}/trace")
    }

    #[test]
    fn retries_only_unresolved_and_stops_on_success() {
        for (missing, width, passes) in [(0, 0, 0), (2, 4, 1), (4, 2, 2)] {
            let mut nodes = vec![Node::new(); 9];
            for n in &mut nodes[missing..] {
                n.insert("_exit".into(), json!("DE"));
            }
            let mut attempts = 0;
            let mut waits = 0;
            let n = retry_unknown(
                &mut nodes,
                6,
                || {
                    waits += 1;
                    Ok(())
                },
                |w, mut jobs, _| {
                    assert_eq!(w, width);
                    assert_eq!(jobs.len(), if attempts == 0 { missing } else { 1 });
                    assert!(jobs.iter().all(|n| unknown_exit(n)));
                    if passes == 2 && attempts == 0 {
                        jobs.pop();
                    }
                    for node in jobs {
                        node.insert("_exit".into(), json!("JP"));
                    }
                    attempts += 1;
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(n, missing);
            assert_eq!(attempts, passes);
            assert_eq!(waits, if passes == 2 { 2 } else { 0 });
            assert!(nodes.iter().all(|n| !unknown_exit(n)));
            assert!(nodes[missing..].iter().all(|n| n["_exit"] == "DE"));
        }
    }

    #[test]
    fn lpt_stack_pops_slowest_first_without_reordering_slice() {
        let mut nodes: Vec<Node> = [100, 500, 1200]
            .into_iter()
            .map(|ms| json!({"_best": ms}).as_object().unwrap().clone())
            .collect();
        let mut stack: Vec<&mut Node> = nodes.iter_mut().collect();
        let popped: Vec<i64> = std::iter::from_fn(|| stack.pop())
            .map(|n| n["_best"].as_i64().unwrap())
            .collect();
        assert_eq!(popped, vec![1200, 500, 100]);
        let original: Vec<i64> = nodes.iter().map(|n| n["_best"].as_i64().unwrap()).collect();
        assert_eq!(original, vec![100, 500, 1200]);
    }

    #[test]
    fn unknown_exit_rejects_xx_and_t1() {
        for bad in [None, Some(""), Some("XX"), Some("T1"), Some("jp")] {
            let mut node = Node::new();
            if let Some(cc) = bad {
                node.insert("_exit".into(), json!(cc));
            }
            assert!(unknown_exit(&node), "{bad:?} 应视为未知出口");
        }
        for good in ["DE", "JP", "US"] {
            let mut node = Node::new();
            node.insert("_exit".into(), json!(good));
            assert!(!unknown_exit(&node), "{good} 应视为有效出口");
        }
    }

    #[test]
    fn probe_exit_uses_cloudflare_without_calling_ipapi() {
        let client = local_client();
        let (cf_url, cf_hits, cf_h) = spawn_responder(vec![(200, "ip=1.2.3.4\nloc=JP\n".into())]);
        let ipapi_url = unused_url();
        let info = probe_exit_with_urls(
            &client,
            &cf_url,
            &ipapi_url,
            Duration::from_millis(10),
            &|| false,
        )
        .unwrap();
        cf_h.join().unwrap();
        assert_eq!(cf_hits.load(Ordering::SeqCst), 1);
        assert_eq!(info.exit, json!("JP"));
        assert!(info.city.is_none());
        assert_eq!(info.ip, json!("1.2.3.4"));
        assert_eq!(info.isp, json!("cloudflare"));
    }

    #[test]
    fn probe_exit_falls_back_to_ipapi_on_invalid_loc_and_cf_http_error() {
        let client = local_client();
        let valid_ipapi = json!({
            "countryCode": "SG",
            "city": "Singapore",
            "query": "5.6.7.8",
            "isp": "ExampleNet"
        })
        .to_string();

        for (status, body) in [
            (200, "ip=1.2.3.4\nloc=T1\n".to_string()),
            (200, "ip=1.2.3.4\nloc=XX\n".to_string()),
            (403, "forbidden".to_string()),
            (503, "unavailable".to_string()),
        ] {
            let (cf_url, cf_hits, cf_h) = spawn_responder(vec![(status, body)]);
            let (ipapi_url, ipapi_hits, ipapi_h) =
                spawn_responder(vec![(200, valid_ipapi.clone())]);
            let info = probe_exit_with_urls(
                &client,
                &cf_url,
                &ipapi_url,
                Duration::from_millis(10),
                &|| false,
            )
            .unwrap();
            cf_h.join().unwrap();
            ipapi_h.join().unwrap();
            assert_eq!(cf_hits.load(Ordering::SeqCst), 1);
            assert_eq!(ipapi_hits.load(Ordering::SeqCst), 1);
            assert_eq!(info.exit, json!("SG"));
            assert_eq!(info.city, Some(json!("Singapore")));
            assert_eq!(info.ip, json!("5.6.7.8"));
            assert_eq!(info.isp, json!("ExampleNet"));
        }
    }

    #[test]
    fn probe_exit_fast_fails_on_transport_error_without_calling_ipapi() {
        let client = local_client();
        let cf_url = unused_url();
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let addr = server.server_addr().to_ip().unwrap();
        let ipapi_url = format!("http://{addr}/json");
        let ipapi_hits = Arc::new(AtomicUsize::new(0));
        let ipapi_hits_bg = Arc::clone(&ipapi_hits);
        let server_bg = Arc::clone(&server);
        let handle = std::thread::spawn(move || {
            if server_bg.recv().is_ok() {
                ipapi_hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });

        let err = probe_exit_with_urls(
            &client,
            &cf_url,
            &ipapi_url,
            Duration::from_millis(10),
            &|| false,
        );
        assert!(err.is_err());
        server.unblock();
        handle.join().unwrap();
        assert_eq!(ipapi_hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn probe_exit_rejects_ipapi_failure_payload() {
        let client = local_client();
        let fail_body = json!({"status": "fail", "message": "reserved range"}).to_string();
        let (cf_url, _, cf_h) = spawn_responder(vec![(200, "loc=XX\n".into())]);
        let (ipapi_url, ipapi_hits, ipapi_h) =
            spawn_responder(vec![(200, fail_body.clone()), (200, fail_body)]);
        let err = probe_exit_with_urls(
            &client,
            &cf_url,
            &ipapi_url,
            Duration::from_millis(10),
            &|| false,
        );
        cf_h.join().unwrap();
        ipapi_h.join().unwrap();
        assert!(err.is_err());
        assert_eq!(ipapi_hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn probe_exit_cancelled_fallback_returns_without_waiting_retry_delay() {
        let client = local_client();
        let cancelled = AtomicBool::new(false);
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let addr = server.server_addr().to_ip().unwrap();
        let cf_url = format!("http://{addr}/trace");
        let cancelled_bg = &cancelled;
        let ipapi_url = unused_url();
        let started = Instant::now();
        let err = std::thread::scope(|scope| {
            let server_bg = Arc::clone(&server);
            let h = scope.spawn(move || {
                if let Ok(req) = server_bg.recv() {
                    cancelled_bg.store(true, Ordering::SeqCst);
                    let _ = req.respond(tiny_http::Response::from_string("loc=XX\n"));
                }
            });
            let res = probe_exit_with_urls(
                &client,
                &cf_url,
                &ipapi_url,
                Duration::from_secs(5),
                &|| cancelled.load(Ordering::SeqCst),
            );
            h.join().unwrap();
            res
        });
        assert!(err.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn probe_exit_rejects_oversized_responses_and_normalizes_non_string_ipapi_fields() {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let huge = format!("ip=1.2.3.4\nloc=JP\n{}\n", "x".repeat(20 * 1024));
        let weird_ipapi = json!({
            "countryCode": "jp",
            "city": {"nested": true},
            "query": 12345,
            "isp": "  GoodISP  "
        })
        .to_string();
        let (cf_url, _, cf_h) = spawn_responder(vec![(200, huge.clone())]);
        let (ipapi_url, _, ipapi_h) = spawn_responder(vec![(200, weird_ipapi)]);
        let info = probe_exit_with_urls(
            &client,
            &cf_url,
            &ipapi_url,
            Duration::from_millis(10),
            &|| false,
        )
        .unwrap();
        cf_h.join().unwrap();
        ipapi_h.join().unwrap();
        assert_eq!(info.exit, json!("JP"));
        assert_eq!(info.city, Some(Value::Null));
        assert_eq!(info.ip, Value::Null);
        assert_eq!(info.isp, json!("GoodISP"));

        // 超大 ip-api 响应也必须拒绝。
        let (cf_url2, _, cf_h2) = spawn_responder(vec![(200, "loc=XX\n".into())]);
        let (ipapi_url2, _, ipapi_h2) = spawn_responder(vec![(200, huge.clone()), (200, huge)]);
        assert!(probe_exit_with_urls(
            &client,
            &cf_url2,
            &ipapi_url2,
            Duration::from_millis(10),
            &|| false,
        )
        .is_err());
        cf_h2.join().unwrap();
        ipapi_h2.join().unwrap();
    }

    #[test]
    fn probe_exit_does_not_follow_redirects() {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let target = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let target_addr = target.server_addr().to_ip().unwrap();
        let target_hits = Arc::new(AtomicUsize::new(0));
        let target_hits_bg = Arc::clone(&target_hits);
        let target_bg = Arc::clone(&target);
        let target_h = std::thread::spawn(move || {
            if let Ok(req) = target_bg.recv() {
                target_hits_bg.fetch_add(1, Ordering::SeqCst);
                let _ = req.respond(tiny_http::Response::from_string("loc=US\n"));
            }
        });

        let redirector = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let redir_addr = redirector.server_addr().to_ip().unwrap();
        let redir_bg = Arc::clone(&redirector);
        let redir_h = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok(req) = redir_bg.recv() else { break };
                let resp = tiny_http::Response::empty(302).with_header(
                    tiny_http::Header::from_bytes("Location", format!("http://{target_addr}/hit"))
                        .unwrap(),
                );
                let _ = req.respond(resp);
            }
        });

        let url = format!("http://{redir_addr}/probe");
        assert!(
            probe_exit_with_urls(&client, &url, &url, Duration::from_millis(10), &|| false)
                .is_err()
        );
        redir_h.join().unwrap();
        target.unblock();
        target_h.join().unwrap();
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn direct_retry_width_uses_higher_concurrency_than_global() {
        assert_eq!(retry_width(32, false, true), 16);
        assert_eq!(retry_width(32, true, true), 8);
        assert_eq!(retry_width(4, true, true), 4);
        assert_eq!(retry_width(32, false, false), 4);
        assert_eq!(retry_width(32, true, false), 2);
        assert_eq!(retry_width(1, true, false), 1);
    }
}
