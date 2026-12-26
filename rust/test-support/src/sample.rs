//! Deterministic cohorts and process-independent Live checks.
use crate::evidence::{country, endpoint, hex, identity, read};
use anyhow::{ensure, Context as _, Result};
use ring::digest::{Context, SHA256};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Read,
    path::Path,
};

const BASELINE_HASH: &str = "2d8d000ba7c8d0f936ba4ecbd1d8610202a985322e9553921e6040ab0f7c3547";

pub fn file_sha(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut ctx = Context::new(&SHA256);
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(hex(ctx.finish().as_ref()))
}

pub fn verify_baseline(path: &Path, expected: Option<&str>) -> Result<String> {
    let expected = expected
        .unwrap_or(BASELINE_HASH)
        .trim()
        .to_ascii_lowercase();
    ensure!(
        expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid baseline hash"
    );
    ensure!(
        file_sha(path).context("missing or unreadable baseline")? == expected,
        "expected pinned dual-core baseline"
    );
    Ok(expected)
}

pub fn detect_fallback(stage: &str, folder: &Path, log: &str) -> Result<bool> {
    let live = folder.join("runs/live");
    let files = match stage {
        "scan" | "verify" => vec![folder.join(format!("{stage}-metrics.json"))],
        _ => vec![
            live.join("scan-metrics.json"),
            live.join("verify-metrics.json"),
        ],
    };
    let mut legacy = false;
    for path in files {
        if !path.is_file() {
            legacy = true;
            continue;
        }
        let metrics = read(path)?;
        ensure!(metrics.is_object(), "invalid metrics");
        for key in ["switch_failures", "init_failures", "handshake_fallbacks"] {
            if let Some(count) = metrics.get(key) {
                ensure!(count.is_u64(), "invalid fallback count");
                if count != 0 {
                    return Ok(true);
                }
            }
        }
        legacy |= metrics.get("init_failures").is_none();
    }
    for dir in [folder.join("logs"), live.join("logs")] {
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let file = entry.file_name();
            let name = file.to_string_lossy();
            if name.starts_with("temp-core")
                && name.ends_with(".log")
                && fs::read(entry.path()).map_or(true, |bytes| {
                    String::from_utf8_lossy(&bytes).contains("Start Mixed(http+socks) server error")
                })
            {
                return Ok(true);
            }
        }
    }
    Ok(legacy && (log.contains("降级") || log.contains("交由主内核")))
}

pub fn recent_sample(previous: &[Value], current: &[Value]) -> Result<Vec<Value>> {
    let eligible = |n: &&Value| n["_https_ok"] == true && country(n).is_some();
    let seen: HashSet<_> = previous
        .iter()
        .filter(eligible)
        .map(identity)
        .collect::<Result<_>>()?;
    let mut recent = BTreeMap::new();
    for node in current.iter().filter(eligible) {
        let id = identity(node)?;
        if seen.contains(&id) {
            recent.insert(id, node);
        }
    }
    Ok(recent
        .into_values()
        .take(21)
        .cloned()
        .map(|mut node| {
            node.as_object_mut()
                .unwrap()
                .retain(|k, _| !k.starts_with('_'));
            node
        })
        .collect())
}

pub fn fixed_sample(results: &[Value]) -> Result<Vec<Value>> {
    ensure!(
        results.len() >= 30 && results.len() <= u32::MAX as usize,
        "insufficient fixed sample"
    );
    let mut items: Vec<_> = results.iter().collect();
    shuffle(&mut items);
    for node in &items {
        ensure!(node.is_object(), "invalid sample");
    }

    let mut region_order: Vec<&Value> = Vec::new();
    let mut region_items: HashMap<&Value, Vec<usize>> = HashMap::new();
    let mut region_eps: HashMap<&Value, HashSet<(String, i64)>> = HashMap::new();
    for (idx, node) in items.iter().enumerate() {
        let region = &node["_exit"];
        let entry = region_items.entry(region).or_insert_with(|| {
            region_order.push(region);
            Vec::new()
        });
        entry.push(idx);
        if let Some(ep) = endpoint(node) {
            region_eps.entry(region).or_default().insert(ep);
        }
    }
    // Pick representatives for endpoint-scarce regions first so a shared endpoint
    // claimed by a broad region does not shadow a single-endpoint region.
    if !region_eps.is_empty() {
        region_order.sort_by_key(|region| region_eps.get(*region).map_or(0, HashSet::len));
    }

    let mut chosen = vec![false; items.len()];
    let mut seen_endpoints = HashSet::new();
    let mut picked = Vec::with_capacity(items.len());
    let mut fallback_regions = Vec::new();
    for region in region_order {
        let idxs = &region_items[region];
        if let Some(&idx) = idxs
            .iter()
            .find(|&&i| endpoint(items[i]).is_none_or(|ep| !seen_endpoints.contains(&ep)))
        {
            chosen[idx] = true;
            if let Some(ep) = endpoint(items[idx]) {
                seen_endpoints.insert(ep);
            }
            picked.push(idx);
        } else {
            fallback_regions.push(idxs[0]);
        }
    }
    picked.sort();
    fallback_regions.sort();
    for idx in fallback_regions {
        chosen[idx] = true;
        picked.push(idx);
    }

    let mut duplicate_fill = Vec::new();
    for (idx, node) in items.iter().enumerate() {
        if chosen[idx] {
            continue;
        }
        if let Some(ep) = endpoint(node) {
            if seen_endpoints.insert(ep) {
                picked.push(idx);
            } else {
                duplicate_fill.push(idx);
            }
        } else {
            duplicate_fill.push(idx);
        }
    }
    picked.extend(duplicate_fill);

    picked
        .into_iter()
        .take(30)
        .map(|idx| {
            let mut n = items[idx].clone();
            n.as_object_mut()
                .unwrap()
                .retain(|key, _| !key.starts_with("_https"));
            Ok(n)
        })
        .collect()
}

// Preserve the exact historical Random(20261213).shuffle permutation. MT19937
// uses init_by_array with a single 32-bit seed, then rejection sampling of the
// high bits. A different seed expansion or modulo reduction changes the cohort.
fn shuffle<T>(items: &mut [T]) {
    const N: usize = 624;
    let mut state = [0u32; N];
    state[0] = 19650218;
    for i in 1..N {
        let prev = state[i - 1];
        state[i] = (prev ^ (prev >> 30))
            .wrapping_mul(1812433253)
            .wrapping_add(i as u32);
    }
    let mut i = 1;
    for round in 0..2 {
        for _ in 0..(N - round) {
            let prev = state[i - 1];
            let factor = if round == 0 { 1664525 } else { 1566083941 };
            let mixed = state[i] ^ (prev ^ (prev >> 30)).wrapping_mul(factor);
            state[i] = if round == 0 {
                mixed.wrapping_add(20261213)
            } else {
                mixed.wrapping_sub(i as u32)
            };
            i += 1;
            if i == N {
                state[0] = state[N - 1];
                i = 1;
            }
        }
    }
    state[0] = 0x80000000;
    let mut index = 0;
    let mut next = || {
        let x = (state[index] & 0x80000000) | (state[(index + 1) % N] & 0x7fffffff);
        let mut y = state[(index + 397) % N] ^ (x >> 1) ^ if x & 1 == 1 { 0x9908b0df } else { 0 };
        state[index] = y;
        index = (index + 1) % N;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c5680;
        y ^= (y << 15) & 0xefc60000;
        y ^ (y >> 18)
    };
    for n in (2..=items.len()).rev() {
        let shift = (n as u32).leading_zeros();
        loop {
            let j = (next() >> shift) as usize;
            if j < n {
                items.swap(n - 1, j);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recent_requires_both_runs_and_strips_results() -> Result<()> {
        let mut current: Vec<_> = (1..=31)
            .map(|i| json!({"server":"node.example","port":i,"_exit":"US","_https_ok":true}))
            .collect();
        let mut previous = current.clone();
        previous[0]["_https_ok"] = json!(false);
        let sample = recent_sample(&previous, &current)?;
        current.reverse();
        assert_eq!(sample, recent_sample(&previous, &current)?);
        assert_eq!(sample.len(), 21);
        assert!(sample
            .iter()
            .all(|n| n["port"].as_u64().unwrap() > 1 && n.as_object().unwrap().len() == 2));
        current[0]["_exit"] = Value::Null;
        assert!(recent_sample(&previous, &current[..1])?.is_empty());
        Ok(())
    }

    #[test]
    fn fixed_caps_over_thirty_regions_and_strips_https() -> Result<()> {
        let inputs: Vec<_> = (0..35)
            .map(|i| json!({"_exit":format!("R{i}"),"_https_ok":true,"_https":{}}))
            .collect();
        let sample = fixed_sample(&inputs)?;
        assert_eq!(sample.len(), 30);
        assert_eq!(
            sample
                .iter()
                .map(|n| &n["_exit"])
                .collect::<HashSet<_>>()
                .len(),
            30
        );
        assert!(sample.iter().all(|n| n.as_object().unwrap().len() == 1));
        Ok(())
    }

    #[test]
    fn fixed_fills_from_historical_permutation_including_mt_wrap() -> Result<()> {
        for (n, want) in [
            (
                40,
                [
                    14, 4, 21, 28, 12, 13, 36, 19, 5, 17, 20, 9, 26, 23, 15, 2, 8, 31, 16, 11, 34,
                    27, 24, 0, 32, 3, 37, 25, 10, 6,
                ],
            ),
            (
                1000,
                [
                    911, 192, 712, 987, 12, 407, 662, 111, 766, 45, 433, 330, 280, 784, 829, 965,
                    213, 166, 628, 950, 997, 84, 273, 217, 211, 31, 708, 511, 889, 168,
                ],
            ),
        ] {
            let inputs: Vec<_> = (0..n).map(|i| json!({"i":i,"_exit":i%3})).collect();
            let sample = fixed_sample(&inputs)?;
            assert_eq!(
                sample
                    .iter()
                    .map(|v| v["i"].as_u64().unwrap())
                    .collect::<Vec<_>>(),
                want
            );
        }
        Ok(())
    }

    #[test]
    fn fixed_rejects_short_inputs() {
        assert!(fixed_sample(&vec![json!({"_exit":"US"}); 29]).is_err());
    }

    #[test]
    fn fixed_prefers_distinct_endpoints_without_losing_regions() -> Result<()> {
        let mut inputs = Vec::new();
        for i in 0..20 {
            inputs.push(json!({
                "id": format!("dup-{i}"),
                "server": "Shared.Example",
                "port": if i % 2 == 0 { json!(443) } else { json!("443") },
                "_exit": if i == 0 { "JP" } else { "US" },
                "_https_ok": true,
            }));
        }
        for i in 0..30 {
            inputs.push(json!({
                "id": format!("uniq-{i}"),
                "server": format!("node-{i}.example"),
                "port": 443,
                "_exit": if i == 0 { "DE" } else { "US" },
                "_https_ok": true,
            }));
        }
        let sample = fixed_sample(&inputs)?;
        assert_eq!(sample.len(), 30);
        let regions: HashSet<_> = sample.iter().filter_map(|n| n["_exit"].as_str()).collect();
        assert_eq!(regions, HashSet::from(["US", "JP", "DE"]));
        let eps: HashSet<_> = sample.iter().filter_map(endpoint).collect();
        assert_eq!(eps.len(), 30);
        Ok(())
    }

    #[test]
    fn fixed_falls_back_to_duplicate_endpoints_when_pool_is_narrow() -> Result<()> {
        let inputs: Vec<_> = (0..35)
            .map(|i| {
                json!({
                    "id": i,
                    "server": format!("ep-{}.example", i % 16),
                    "port": 443,
                    "_exit": format!("R{}", i % 5),
                    "_https_ok": true,
                })
            })
            .collect();
        let sample = fixed_sample(&inputs)?;
        assert_eq!(sample.len(), 30);
        let regions: HashSet<_> = sample.iter().filter_map(|n| n["_exit"].as_str()).collect();
        assert_eq!(regions.len(), 5);
        let eps: HashSet<_> = sample.iter().filter_map(endpoint).collect();
        assert_eq!(eps.len(), 16);
        Ok(())
    }

    #[test]
    fn structured_metrics_take_priority_over_text() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        fs::write(
            dir.join("scan-metrics.json"),
            r#"{"init_failures":0,"switch_failures":0}"#,
        )?;
        assert!(!detect_fallback("scan", dir, "降级")?);
        for key in ["switch_failures", "init_failures", "handshake_fallbacks"] {
            fs::write(dir.join("verify-metrics.json"), json!({key:1}).to_string())?;
            assert!(detect_fallback("verify", dir, "")?);
        }
        Ok(())
    }

    #[test]
    fn maintenance_checks_legacy_logs_and_mixed_bind_errors() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let run = dir.join("runs/live");
        fs::create_dir_all(run.join("logs"))?;
        fs::write(run.join("scan-metrics.json"), r#"{"init_failures":0}"#)?;
        fs::write(run.join("verify-metrics.json"), r#"{"switch_failures":0}"#)?;
        assert!(!detect_fallback("maintain", dir, "normal")?);
        assert!(detect_fallback("maintain", dir, "交由主内核")?);
        fs::write(
            run.join("logs/temp-core-exit-1.log"),
            "Start Mixed(http+socks) server error",
        )?;
        assert!(detect_fallback("maintain", dir, "normal")?);
        Ok(())
    }

    #[test]
    fn baseline_requires_default_or_explicit_hash() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("baseline.exe");
        fs::write(&path, b"fake-baseline-binary")?;
        let actual = crate::evidence::sha(b"fake-baseline-binary");
        assert!(verify_baseline(&path, None).is_err());
        assert_eq!(
            verify_baseline(&path, Some(&format!("  {}  ", actual.to_uppercase())))?,
            actual
        );
        for bad in [
            "",
            "not-a-sha256",
            &"0".repeat(64),
            &"a".repeat(63),
            &"g".repeat(64),
        ] {
            assert!(verify_baseline(&path, Some(bad)).is_err());
        }
        Ok(())
    }
}
