use super::*;
struct ExitInfo {
    exit: Value,
    /// `None` 表示不写 `_exit_city`（Cloudflare 分支）。
    city: Option<Value>,
    ip: Value,
    isp: Value,
}

fn probe_exit(client: &reqwest::blocking::Client) -> Result<ExitInfo> {
    let text = client
        .get("https://www.cloudflare.com/cdn-cgi/trace")
        .timeout(Duration::from_secs(10))
        .send()?
        .text()?;
    let mut loc: Option<String> = None;
    let mut ip: Option<String> = None;
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            match key {
                "loc" => loc = Some(value.to_string()),
                "ip" => ip = Some(value.to_string()),
                _ => {}
            }
        }
    }
    match loc {
        Some(loc) if !loc.is_empty() => Ok(ExitInfo {
            exit: Value::String(loc),
            city: None,
            ip: ip.map(Value::String).unwrap_or(Value::Null),
            isp: Value::String("cloudflare".to_string()),
        }),
        _ => {
            let value = ipapi_exit(client)?;
            let map = value
                .as_object()
                .cloned()
                .ok_or_else(|| anyhow!("ip-api 返回格式错误"))?;
            Ok(ExitInfo {
                exit: map.get("countryCode").cloned().unwrap_or(Value::Null),
                city: Some(map.get("city").cloned().unwrap_or(Value::Null)),
                ip: map.get("query").cloned().unwrap_or(Value::Null),
                isp: map.get("isp").cloned().unwrap_or(Value::Null),
            })
        }
    }
}

fn ipapi_exit(client: &reqwest::blocking::Client) -> Result<Value> {
    let url = "http://ip-api.com/json/?fields=countryCode,city,query,isp";
    for attempt in 0..2u64 {
        // 本 workspace 的 reqwest 未启用 json feature，手动解析响应文本。
        let parsed = client
            .get(url)
            .timeout(Duration::from_secs(8))
            .send()
            .and_then(|resp| resp.text())
            .map_err(anyhow::Error::from)
            .and_then(|text| serde_json::from_str::<Value>(&text).map_err(anyhow::Error::from));
        match parsed {
            Ok(value) => return Ok(value),
            Err(_) if attempt == 0 => std::thread::sleep(Duration::from_millis(800)),
            Err(err) => return Err(err.context("出口查询重试失败")),
        }
    }
    Err(anyhow!("ip-api failed"))
}

fn exit_client(mixed_port: i64) -> Result<reqwest::blocking::Client> {
    // GLOBAL 在建立代理连接时生效，每个节点的探测都使用新连接。
    Ok(reqwest::blocking::Client::builder()
        .no_proxy()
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
            let result = direct_probe(cores, &route, &clients[index], index, &name)?;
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
) -> Result<Result<ExitInfo>> {
    cores.ensure_primary_running(&direct.control)?;
    worker.select(direct.username(name)?)?;
    let result = cores.stats.request(|| probe_exit(worker.client()));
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
                retry_unknown(
                    nodes,
                    workers,
                    || {
                        tun.ensure_active()?;
                        std::thread::sleep(Duration::from_secs(2));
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
            std::thread::sleep(Duration::from_secs(2));
            tun.ensure_active()
        },
        |width, items, label| exit_pass(cores, tun, &clients, width, items, label),
    )
}

fn retry_unknown(
    nodes: &mut [Node],
    lanes: usize,
    mut wait: impl FnMut() -> Result<()>,
    mut pass: impl FnMut(usize, Vec<&mut Node>, &'static str) -> Result<()>,
) -> Result<usize> {
    let count = nodes.iter().filter(|n| unknown_exit(n)).count();
    if count == 0 {
        return Ok(0);
    }
    let burst = exit_burst(count, nodes.len());
    let width = lanes.min(if burst { 2 } else { 4 });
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
    nstr(node, "_exit")
        .is_none_or(|cc| cc.len() != 2 || !cc.bytes().all(|b| b.is_ascii_uppercase()))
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
            let result = cores.stats.request(|| probe_exit(client));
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
            let result = direct_probe(cores, direct, worker, index, &node_name(node))?;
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
}
