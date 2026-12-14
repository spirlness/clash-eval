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

pub(super) fn probe_exits(
    cfg: &Config,
    run: &Run,
    cores: &CoreGuard,
    tun: &crate::tun::TunGuard,
    nodes: &mut [Node],
) -> Result<usize> {
    if nodes.is_empty() {
        return Ok(0);
    }
    let profiles: Vec<_> = nodes.iter().map(util::strip_meta).collect();
    let clients = cores.clients(
        cfg,
        run,
        tun,
        &profiles,
        cfg.concurrency()?.scan.exit_workers,
        exit_client,
    )?;
    log(format!(
        "出口探测开始：{} 条，{} 个临时内核",
        nodes.len(),
        clients.len()
    ));
    // 传入 nodes 已按 `_best` 升序排列；不反转装栈，使 `pop()` 从尾部先派出最慢节点（LPT）。
    exit_pass(cores, tun, &clients, nodes.iter_mut().collect(), "出口")?;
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
        |width, items, label| exit_pass(cores, tun, &clients[..width], items, label),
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
    cores: &CoreGuard,
    tun: &crate::tun::TunGuard,
    clients: &[reqwest::blocking::Client],
    nodes: Vec<&mut Node>,
    label: &'static str,
) -> Result<()> {
    let progress = crate::progress::Progress::new(label, nodes.len());
    let pending = Mutex::new(nodes);
    let work = |lane: usize| -> Result<()> {
        if cores.disabled(lane) {
            return Ok(());
        }
        let client = &clients[lane];
        loop {
            tun.ensure_active()?;
            let next = pending.lock().unwrap_or_else(|err| err.into_inner()).pop();
            let Some(node) = next else { return Ok(()) };
            let switched = cores.get(lane)?.as_ref().expect("已检查内核").api(
                "/proxies/GLOBAL",
                "PUT",
                Some(&json!({ "name": node_name(node) })),
                None,
            );
            match (lane, switched) {
                (i, Err(err)) if i > 0 => {
                    cores.disable(i);
                    log(format!("出口并发内核切换失败，剩余节点交由主内核：{err:#}"));
                    pending
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .push(node);

                    return Ok(());
                }
                (_, switched) => {
                    probe_node_exit(client, node, switched);
                    progress.tick();
                }
            }
        }
    };
    crate::workers::drain(clients.len(), work)
}

fn probe_node_exit(client: &reqwest::blocking::Client, node: &mut Node, switched: Result<String>) {
    let kind = nstr(node, "type").unwrap_or_default().to_string();
    let server = server_string(node);
    let port = util::ni64_or(node, "port", 0);
    let best = util::ni64_or(node, "_best", 0);
    let result = switched.and_then(|_| {
        std::thread::sleep(Duration::from_millis(300));
        probe_exit(client)
    });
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
    std::thread::sleep(Duration::from_millis(150));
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
