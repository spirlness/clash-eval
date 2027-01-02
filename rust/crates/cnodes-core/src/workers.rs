//! Direct session lifecycle. Process slots and scheduling live in the pool.
mod pool;
use crate::{
    interrupt, net,
    tun::{DirectPath, TunGuard},
    types::{Config, Node, Run},
    util::log,
};
use anyhow::{bail, Result};
use pool::close_shared_cores;
pub(crate) use pool::{drain, ClientRequest, CorePool, DirectRoute, DirectWorkerClient, Lane};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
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
    run: &Run,
    check: &dyn Fn() -> Result<()>,
    action: impl FnOnce(&CorePool, &TunGuard) -> Result<T>,
) -> Result<T> {
    use crate::bypass::{self, ActiveBypass, BypassMode, BypassSessionGuard};

    check()?;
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
                Arc::new(crate::tun::TunGuard::new_bypass(
                    cfg,
                    DirectPath::Interface,
                )?),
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
                Arc::new(crate::tun::TunGuard::new_bypass(cfg, DirectPath::Process)?),
                Some(guard),
                false,
            )
        }
        BypassMode::Auto => try_auto_bypass(cfg, &target, min_ms, probe_timeout, check)?,
    };

    let core_guard = CorePool::default();
    let interrupt_tun = Arc::clone(&tun);
    let interrupt_cores = Arc::clone(&core_guard.cores);
    let starting = Arc::clone(&core_guard.starting);
    let _interrupt_clear = interrupt::ClearGuard;
    if !interrupt::set_handler(move || {
        interrupt_tun.cancel();
        interrupt_tun.restore_or_log();
        // exit(130) 不执行析构，必须等正在校验或启动的子进程完成取消或移入槽位。
        let _drained = starting.write().unwrap_or_else(|e| e.into_inner());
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
    let result = tun.finish(result);
    if let Err(err) = crate::util::write_json(&run.file("direct-session.json"), &tun.timing()) {
        log(format!("直连会话计时写入失败：{err}"));
    }
    result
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
    check: &dyn Fn() -> Result<()>,
) -> Result<(
    Arc<TunGuard>,
    Option<crate::bypass::BypassSessionGuard>,
    bool,
)> {
    use crate::bypass::{self, ActiveBypass, BypassSessionGuard};

    check()?;
    if net::tun_state(cfg) == Some(false) {
        let probe_ms = net::control_probe_with_bind(target, probe_timeout, None);
        if probe_ms >= min_ms {
            log(format!(
                "检测到线上 TUN 已关闭（控制探测 {probe_ms:.0}ms），免切换直连扫描"
            ));
            return Ok((
                Arc::new(TunGuard::new_bypass(cfg, DirectPath::AlreadyOff)?),
                None,
                false,
            ));
        }
    }

    check()?;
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
                return Ok((
                    Arc::new(TunGuard::new_bypass(cfg, DirectPath::Interface)?),
                    Some(guard),
                    false,
                ));
            }
            fallback_reasons.push(format!(
                "物理网卡旁路被拦截({probe_ms:.0}ms < {min_ms:.0}ms)"
            ));
        }
        Err(err) => fallback_reasons.push(format!("物理网卡不可用({err:#})")),
    }

    check()?;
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
                return Ok((
                    Arc::new(TunGuard::new_bypass(cfg, DirectPath::Process)?),
                    Some(guard),
                    false,
                ));
            }
            fallback_reasons.push(format!(
                "进程规则旁路被拦截({probe_ms:.0}ms < {min_ms:.0}ms)"
            ));
        }
        Err(err) => fallback_reasons.push(format!("进程规则未就绪({err:#})")),
    }

    check()?;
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
    action: impl FnOnce(&CorePool, &TunGuard) -> Result<T>,
) -> Result<T> {
    let tun_started = Instant::now();
    let result = with_direct_session(cfg, run, &|| Ok(()), action);
    write_window(run, stage, label, tun_started);
    result
}
const INTERFACE_DNS_PRECHECK_LIMIT: usize = 16;

fn collect_precheck_domain_nodes<'a>(
    nodes: impl Iterator<Item = &'a Node>,
    limit: usize,
) -> Vec<&'a Node> {
    if limit == 0 {
        return Vec::new();
    }
    let mut seen = std::collections::HashSet::with_capacity(limit);
    let mut sample = Vec::with_capacity(limit);
    for node in nodes {
        let Some(host) = crate::util::nstr(node, "server")
            .map(str::trim)
            .filter(|h| !h.is_empty())
        else {
            continue;
        };
        if host.parse::<std::net::IpAddr>().is_ok() {
            continue;
        }
        if seen.insert(host.to_ascii_lowercase()) {
            sample.push(node);
            if sample.len() >= limit {
                break;
            }
        }
    }
    sample
}

/// 物理网卡旁路检测到 Fake-IP 时的统一处理：非 `auto` 直接报错，`auto` 回退至关闭 TUN 并用抽样域名复验。
pub(crate) fn handle_interface_fake_dns(
    cfg: &Config,
    tun: &TunGuard,
    sample_nodes: &[&Node],
    dns: &net::DnsCache,
) -> Result<()> {
    if crate::bypass::BypassMode::parse(&cfg.get_str("network.bypass_mode", ""))?
        != crate::bypass::BypassMode::Auto
    {
        bail!("物理网卡旁路检测到 Fake-IP，无法直连。请关闭 Fake-IP 或使用 --bypass auto");
    }
    log("物理网卡旁路检测到 Fake-IP，回退至临时关闭 TUN 并重新解析");
    crate::bypass::clear_active();
    prepare(cfg, tun)?;
    dns.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let workers = cfg.concurrency()?.scan.tcp_workers;
    if net::has_fake_dns(sample_nodes, dns, workers)? {
        bail!("关闭 TUN 后仍解析到 Fake-IP，请检查 DNS 缓存");
    }
    Ok(())
}

/// 仅在物理网卡模式、启动内核前运行。仅抽样少量唯一域名预检 Fake-IP，
/// 避免同步阻塞全量候选 DNS；剩余域名在 TCP 流水线解析过程中实时拦截 Fake-IP。
pub(crate) fn check_interface_dns<'a>(
    cfg: &Config,
    tun: &TunGuard,
    nodes: impl Iterator<Item = &'a Node>,
    dns: &net::DnsCache,
) -> Result<()> {
    if crate::bypass::active_outbound().is_none() {
        return Ok(());
    }
    let sample = collect_precheck_domain_nodes(nodes, INTERFACE_DNS_PRECHECK_LIMIT);
    if sample.is_empty() {
        return Ok(());
    }
    let workers = cfg.concurrency()?.scan.tcp_workers;
    if !net::has_fake_dns(&sample, dns, workers)? {
        return Ok(());
    }
    handle_interface_fake_dns(cfg, tun, &sample, dns)
}

fn sleep_while_active(tun: &TunGuard, total: Duration) -> Result<()> {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline {
        tun.ensure_active()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
    tun.ensure_active()
}

fn prepare(cfg: &Config, tun: &TunGuard) -> Result<()> {
    tun.disable()?;
    sleep_while_active(tun, Duration::from_millis(1500))?;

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
        let tun = TunGuard::new_bypass(&cfg, DirectPath::Interface).unwrap();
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
    fn sleep_while_active_aborts_promptly_when_cancelled() {
        let root = tempfile::tempdir().unwrap();
        let cfg = Config::new(crate::config::defaults(), None, root.path().into());
        let tun = Arc::new(TunGuard::new_bypass(&cfg, DirectPath::Interface).unwrap());
        let tun_bg = Arc::clone(&tun);
        let started = Instant::now();
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            tun_bg.cancel();
        });
        let err = sleep_while_active(&tun, Duration::from_secs(5)).unwrap_err();
        h.join().unwrap();
        assert!(err.to_string().contains("取消"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn with_direct_session_checks_cancellation_before_bypass_probes() {
        let root = tempfile::tempdir().unwrap();
        let mut data = crate::config::defaults();
        data["network"]["bypass_mode"] = serde_json::json!("auto");
        data["network"]["control_target"] = serde_json::json!("127.0.0.1:1");
        let cfg = Config {
            data,
            root: root.path().into(),
            source: None,
        };
        let run = Run {
            path: root.path().into(),
        };
        let started = Instant::now();
        let err =
            with_direct_session(&cfg, &run, &|| bail!("收到停机信号"), |_, _| Ok(())).unwrap_err();
        assert!(err.to_string().contains("停机信号"), "{err}");
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn check_interface_dns_samples_bounded_domains_and_skips_ip_literals() {
        use serde_json::json;
        let mut nodes: Vec<Node> = (0..5)
            .map(|i| {
                serde_json::from_value(json!({"server": format!("1.1.1.{i}"), "port": 443}))
                    .unwrap()
            })
            .collect();
        for i in 0..25 {
            nodes.push(
                serde_json::from_value(json!({"server": format!("d{i}.example"), "port": 443}))
                    .unwrap(),
            );
            nodes.push(
                serde_json::from_value(json!({"server": format!("D{i}.EXAMPLE"), "port": 443}))
                    .unwrap(),
            );
        }
        let sample = collect_precheck_domain_nodes(nodes.iter(), INTERFACE_DNS_PRECHECK_LIMIT);
        assert_eq!(sample.len(), INTERFACE_DNS_PRECHECK_LIMIT);
        for (i, node) in sample.iter().enumerate() {
            assert_eq!(node["server"], format!("d{i}.example"));
        }
    }
}
