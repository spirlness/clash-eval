//! Pure scheduling replay. No DNS, sockets, controllers or stored credentials.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
#[ignore = "offline release microbenchmark, run explicitly with --ignored --nocapture"]
fn compare_retry_scheduling() {
    let nodes: Vec<Node> = (0..6144)
        .map(|i| {
            serde_json::from_value(json!({
                "name":format!("m{i:04}"), "type":"trojan", "port":443,
                "server":format!("node-{}.example", i % 4861), "password":format!("demo-{i}"),
                "network":"ws", "ws-opts":{"path":"/demo","headers":{"Host":"cdn.example"}}
            }))
            .unwrap()
        })
        .collect();
    let todo: Vec<_> = nodes[..4861].iter().map(|n| (cache_key(n), n)).collect();
    let fresh: HashMap<_, _> = todo[..961]
        .iter()
        .map(|(key, _)| (key.clone(), ("192.0.2.1".into(), 10)))
        .collect();
    let recent = RecentVerified::from_nodes(nodes.iter().step_by(132));
    let expected = || {
        let eligible: HashSet<_> = nodes
            .iter()
            .filter(|node| {
                !fresh.contains_key(&cache_key(node))
                    && recent.identities.contains(&identity_key(node))
            })
            .map(cache_key)
            .collect();
        todo.iter()
            .filter(|(key, _)| eligible.contains(key))
            .take(64)
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>()
    };
    let reference = expected();
    assert!(!reference.is_empty());
    let mut handshake_reference = Vec::new();
    let mut durations = [[Vec::new(), Vec::new()], [Vec::new(), Vec::new()]];
    for (round, version) in [0, 1, 0, 1, 1, 0, 1, 0, 0, 1, 0, 1, 1, 0, 1, 0, 0, 1]
        .into_iter()
        .enumerate()
    {
        let start = Instant::now();
        let jobs = if version == 0 {
            expected()
        } else {
            recent_failures(&nodes, &todo, &recent, &fresh)
                .into_iter()
                .map(|(k, _)| k)
                .collect()
        };
        let tcp = start.elapsed();
        assert_eq!(jobs, reference);
        let retries = AtomicUsize::new(0);
        let recovered = AtomicUsize::new(0);
        let mut retried = Vec::new();
        let start = Instant::now();
        for (i, node) in nodes[..1262].iter().enumerate() {
            let mut probe = || {
                let ms = if i < 50 { 10 } else { -1 };
                Ok((vec![ms], ms))
            };
            let before = retries.load(Ordering::Relaxed);
            let answer = if version == 0 {
                let first = probe().unwrap();
                if first.1 > 0 || !recent.identities.contains(&identity_key(node)) {
                    first
                } else {
                    retries.fetch_add(1, Ordering::Relaxed);
                    probe().unwrap()
                }
            } else {
                retry_recent(node, &recent, &mut probe, &retries, &recovered).unwrap()
            };
            std::hint::black_box(answer);
            if retries.load(Ordering::Relaxed) != before {
                retried.push(i);
            }
        }
        let hs = start.elapsed();
        if round == 0 {
            assert!(!retried.is_empty());
            handshake_reference = retried;
        } else {
            assert_eq!(retried, handshake_reference);
        }
        if round >= 2 {
            durations[version][0].push(tcp.as_micros());
            durations[version][1].push(hs.as_micros());
        }
    }
    println!(
        "TCP retries {}, handshake retries {}, [TCP, handshake] microseconds {durations:?}",
        reference.len(),
        handshake_reference.len()
    );
}
