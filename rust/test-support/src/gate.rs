//! Offline acceptance. Malformed evidence is an error, a complete losing trial is a report.
#[cfg(test)]
use crate::evidence::EXIT_DIGEST;
use crate::evidence::{
    country, endpoint, identity, is_registered_exit_digest, nodes, read, sha, LEGACY_EXIT_DIGEST,
    SITES,
};
use anyhow::{ensure, Context, Result};
use cnodes_core::util::truthy;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

type Sample = BTreeMap<String, String>;
type Ids = BTreeSet<String>;
pub const SIDES: [&str; 4] = ["A", "B", "B", "A"];

fn results(rows: Vec<Value>) -> Result<(Ids, Sample)> {
    let mut seen = Ids::new();
    let mut passed = Sample::new();
    for node in rows {
        let id = identity(&node)?;
        ensure!(seen.insert(id.clone()), "duplicate verification identity");
        let actual = node["_https"]
            .as_object()
            .context("missing HTTPS evidence")?;
        let ok = SITES.iter().all(|&(key, code)| {
            actual
                .get(key)
                .is_some_and(|v| v[0].as_f64() == Some(f64::from(code)))
        });
        ensure!(node["_https_ok"] == ok, "HTTPS evidence mismatch");
        if ok {
            let cc = if !truthy(&node["_exit"]) || node["_exit"] == "?" {
                "?"
            } else {
                country(&node).context("invalid region")?
            };
            passed.insert(id, cc.to_owned());
        }
    }
    Ok((seen, passed))
}

fn regions(sample: &Sample) -> BTreeSet<&str> {
    sample
        .values()
        .map(String::as_str)
        .filter(|s| *s != "?")
        .collect()
}

fn rate(n: usize, total: usize) -> Option<f64> {
    (total != 0).then_some(n as f64 / total as f64)
}

struct Comparison {
    stable: usize,
    retained: usize,
    gates: Value,
    repeatability: Value,
}

fn symmetric_diff_count(left: &Ids, right: &Ids) -> usize {
    left.symmetric_difference(right).count()
}

fn endpoint_map(inputs: &[Value]) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for node in inputs {
        let id = identity(node)?;
        let key = match endpoint(node) {
            Some((host, port)) => format!("ep:{host}:{port}"),
            None => format!("id:{id}"),
        };
        map.insert(id, key);
    }
    Ok(map)
}

fn cohort_diagnostics(
    inputs: &[Value],
    samples: &[Sample; 4],
    id_to_endpoint: &BTreeMap<String, String>,
) -> Value {
    let unique_endpoints = id_to_endpoint.values().collect::<BTreeSet<_>>().len();
    let passed_ep: [Ids; 4] = std::array::from_fn(|i| {
        samples[i]
            .keys()
            .filter_map(|id| id_to_endpoint.get(id).cloned())
            .collect()
    });
    let passed_node_ids: [Ids; 4] = std::array::from_fn(|i| samples[i].keys().cloned().collect());
    let ep_counts = passed_ep.each_ref().map(Ids::len);
    let node_counts = passed_node_ids.each_ref().map(Ids::len);
    let count_diff =
        (node_counts[1] + node_counts[2]) as isize - (node_counts[0] + node_counts[3]) as isize;
    let endpoint_sum_diff =
        (ep_counts[1] + ep_counts[2]) as isize - (ep_counts[0] + ep_counts[3]) as isize;
    json!({
        "total_nodes": inputs.len(),
        "unique_endpoints": unique_endpoints,
        "duplicate_endpoint_nodes": inputs.len().saturating_sub(unique_endpoints),
        "passed_unique_endpoints": ep_counts,
        "count_diff": count_diff,
        "endpoint_sum_diff": endpoint_sum_diff,
        "within_version_node_flips": [
            symmetric_diff_count(&passed_node_ids[0], &passed_node_ids[3]),
            symmetric_diff_count(&passed_node_ids[1], &passed_node_ids[2]),
        ],
        "within_version_endpoint_flips": [
            symmetric_diff_count(&passed_ep[0], &passed_ep[3]),
            symmetric_diff_count(&passed_ep[1], &passed_ep[2]),
        ],
    })
}

fn compare(samples: &[Sample; 4], count: usize) -> Comparison {
    let [a1, b1, b2, a2] = samples;
    let stable: Vec<_> = a1.keys().filter(|id| a2.contains_key(*id)).collect();
    let n = stable.len();
    let baseline = &regions(a1) & &regions(a2);
    let candidates = [b1, b2];
    let kept = candidates.map(|b| stable.iter().filter(|id| b.contains_key(**id)).count());
    let both = stable
        .iter()
        .filter(|id| b1.contains_key(**id) && b2.contains_key(**id))
        .count();
    let retained = kept[0] + kept[1] - both;
    let missing = candidates.map(|b| &baseline - &regions(b));
    let changed = candidates.map(|b| {
        stable
            .iter()
            .copied()
            .filter(|&id| {
                a1[id] == a2[id] && a1[id] != "?" && b.get(id).is_some_and(|cc| cc != &a1[id])
            })
            .count()
    });
    let between = b1
        .iter()
        .filter(|(id, cc)| b2.get(*id).is_some_and(|other| other != *cc))
        .count();
    let a1_ids: Ids = a1.keys().cloned().collect();
    let a2_ids: Ids = a2.keys().cloned().collect();
    let b1_ids: Ids = b1.keys().cloned().collect();
    let b2_ids: Ids = b2.keys().cloned().collect();
    Comparison {
        stable: n,
        retained,
        gates: json!({
            "baseline_nonempty": n > 0 && !baseline.is_empty(),
            "no_count_loss": b1.len() + b2.len() >= a1.len() + a2.len(),
            "stable_nodes_retained": n == retained,
            "stable_regions_retained": missing[0].is_disjoint(&missing[1]),
        }),
        repeatability: json!({
            "input": count, "baseline_stable": n, "small_sample": n < 10,
            "detected": samples.each_ref().map(Sample::len),
            "candidate_kept": kept, "candidate_rates": kept.map(|k| rate(k, n)),
            "both_kept": both, "both_rate": rate(both, n),
            "changed_region_between_candidates": between,
            "changed_region_from_baseline": changed, "missing_regions": missing,
            "within_version_flips": [
                symmetric_diff_count(&a1_ids, &a2_ids),
                symmetric_diff_count(&b1_ids, &b2_ids),
            ],
        }),
    }
}

fn within_deadline(wall: f64, ms: f64) -> Result<bool> {
    ensure!(
        wall > 0.0 && (wall - ms / 1000.0).abs() < 5.0,
        "inconsistent timer"
    );
    Ok(wall < 420.0 && ms > 0.0 && ms < 420000.0)
}

fn pinned_exit_digest(manifest: &Value) -> Result<&str> {
    match manifest.get("exit_fixture_sha256") {
        None => Ok(LEGACY_EXIT_DIGEST),
        Some(value) => {
            let digest = value.as_str().context("unregistered exit fixture")?;
            ensure!(
                is_registered_exit_digest(digest),
                "unregistered exit fixture"
            );
            Ok(digest)
        }
    }
}

fn check_run(row: &Value, name: &str, stage: &str, side: &str) -> Result<()> {
    ensure!(
        row["slot"] == name && row["stage"] == stage && row["side"] == side,
        "missing or reordered trial"
    );
    ensure!(
        row["rc"] == 0
            && row["unchanged"] == true
            && (row["fallback"] == false || (stage != "scan" && row.get("fallback").is_none())),
        "execution or recovery failure"
    );
    Ok(())
}

fn exit_check(folder: &Path, rows: &[Value], prefix: &str, digest: &str) -> Result<Value> {
    let fixed = fs::read(folder.join(format!("{prefix}1A/pool.json")))?;
    ensure!(sha(&fixed) == digest, "different historical exit cohort");
    let inputs: Vec<Value> = serde_json::from_slice(&fixed)?;
    let ids: Ids = inputs.iter().map(identity).collect::<Result<_>>()?;
    ensure!(
        ids.len() == inputs.len()
            && rows.len() == 4
            && (1..=21).contains(&ids.len())
            && (prefix != "missing" || ids.len() == 21),
        "missing fixed exit replay"
    );
    let mut samples: [Sample; 4] = Default::default();
    let mut unknown = Vec::new();
    for (i, side) in SIDES.iter().enumerate() {
        let name = format!("{prefix}{}{side}", i + 1);
        let path = folder.join(&name);
        check_run(&rows[i], &name, "scan", side)?;
        ensure!(
            fs::read(path.join("pool.json"))? == fixed,
            "different exit input"
        );
        let scanned = nodes(path.join("scan.json"))?;
        ensure!(
            rows[i]["count"] == scanned.len(),
            "unexpected exit sample count"
        );
        let mut seen = Ids::new();
        for node in &scanned {
            let id = identity(node)?;
            ensure!(
                ids.contains(&id) && seen.insert(id.clone()),
                "unexpected exit sample"
            );
            if let Some(cc) = country(node) {
                samples[i].insert(id, cc.to_owned());
            }
        }
        unknown.push(rate(scanned.len() - samples[i].len(), scanned.len()));
    }
    let stats = compare(&samples, ids.len());
    Ok(json!({
        "detected": samples.each_ref().map(Sample::len),
        "stable": stats.stable, "retained": stats.retained,
        "fixed_sha256": digest, "repeatability": stats.repeatability,
        "scanned": rows.iter().map(|r| &r["count"]).collect::<Vec<_>>(),
        "unknown_rates": unknown,
    }))
}

fn check_maintenance(folder: &Path, summary: &Value) -> Result<Value> {
    let stages = summary["stages"].as_array().context("missing stages")?;
    let mut phases = Vec::new();
    let mut times = json!({});
    for stage in stages {
        ensure!(stage["status"] == "success", "failed stage");
        let name = stage["name"].as_str().context("missing stage name")?;
        phases.push(name);
        times[name] = json!(stage["duration_ms"]
            .as_u64()
            .context("missing stage timing")?);
    }
    let mut required = vec![
        "recover", "prepare", "fetch", "pool", "scan", "verify", "phone", "pc",
    ];
    if phases.contains(&"candidates") {
        required.insert(4, "candidates");
    }
    ensure!(phases == required, "incomplete maintenance");
    ensure!(
        summary["mode"] == "daily"
            && summary["status"] == "success"
            && summary["apply"] == true
            && summary["pc_applied"] == true
            && summary["phone_published"] == true
            && summary["preview"] == false,
        "requires a full daily apply"
    );
    ensure!(
        !folder.join("tun-recovery.json").try_exists()?,
        "TUN recovery pending"
    );
    let mut journals = Vec::new();
    for entry in fs::read_dir(folder.join("backups"))? {
        let path = entry?.path().join("apply-journal.json");
        if path.is_file() {
            journals.push(path);
        }
    }
    ensure!(
        journals.len() == 1 && read(&journals[0])?["state"] == "committed",
        "expected one committed PC transaction"
    );
    ensure!(
        fs::read(folder.join("profile.yaml"))? == fs::read(folder.join("subscription.yaml"))?,
        "different PC subscription and profile"
    );
    ensure!(
        folder.join("phone/.cnodes-current").is_file(),
        "phone pointer missing"
    );
    Ok(times)
}

pub fn evaluate(folder: &Path) -> Result<Value> {
    let root = folder.parent().context("invalid trial path")?;
    let name = folder
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid trial name")?;
    let run = folder.join("runs/live");
    let summary = read(run.join("summary.json"))?;
    let times = check_maintenance(folder, &summary)?;
    let counts = &summary["counts"];
    ensure!(
        read(run.join("scan-metrics.json"))?["candidates"] == 6144,
        "daily budget changed"
    );
    let (all_ids, all_pass) = results(nodes(run.join("verified.json"))?)?;
    ensure!(
        counts["verified"] == all_ids.len()
            && counts["https_ok"] == all_pass.len()
            && counts["phone_nodes"].as_u64().is_some_and(|n| n > 0)
            && counts["online_nodes"].as_u64().is_some_and(|n| n > 0),
        "invalid selection counts"
    );
    let rows: Vec<Value> = fs::read_to_string(root.join("metrics.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let start = rows
        .iter()
        .position(|row| row["slot"] == name)
        .context("missing maintenance trial")?;
    let rows = &rows[start..];
    ensure!(rows.len() >= 9, "incomplete trials");
    check_run(&rows[0], name, "maintain", "B")?;
    let fixed = fs::read(folder.join("q1A/scan.json"))?;
    let inputs: Vec<Value> = serde_json::from_slice(&fixed)?;
    let mut expected = Sample::new();
    for node in &inputs {
        let cc = if truthy(&node["_exit"]) {
            node["_exit"].as_str().context("invalid exit")?
        } else {
            "?"
        };
        expected.insert(identity(node)?, cc.to_owned());
    }
    ensure!(
        expected.len() == inputs.len()
            && inputs.len() >= 30
            && expected.keys().all(|k| all_ids.contains(k)),
        "insufficient or unrelated fixed sample"
    );
    let mut samples: [Sample; 4] = Default::default();
    for (i, side) in SIDES.iter().enumerate() {
        let slot = format!("q{}{side}", i + 1);
        let row = &rows[i + 1];
        check_run(row, &slot, "verify", side)?;
        let path = folder.join(slot);
        ensure!(
            fs::read(path.join("scan.json"))? == fixed,
            "different inputs"
        );
        let (seen, passed) = results(nodes(path.join("verified.json"))?)?;
        ensure!(
            seen.iter().eq(expected.keys())
                && passed.iter().all(|(id, v)| expected.get(id) == Some(v))
                && row["passed"] == passed.len(),
            "unexpected sample or quality data"
        );
        samples[i] = passed;
    }
    let manifest = read(root.join("baseline.json"))?;
    let exits = exit_check(
        folder,
        &rows[5..9],
        "missing",
        pinned_exit_digest(&manifest)?,
    )?;
    let recent_manifest = folder.join("recent-exits.json");
    let recent = if recent_manifest.try_exists()? {
        let pin = read(recent_manifest)?;
        exit_check(
            folder,
            rows.get(9..13).context("missing recent trials")?,
            "recent",
            pin["sha256"].as_str().context("invalid recent digest")?,
        )?
    } else {
        Value::Null
    };
    let wall = rows[0]["seconds"].as_f64().context("missing wall time")?;
    let ms = summary["duration_ms"]
        .as_f64()
        .context("missing duration")?;
    let stats = compare(&samples, inputs.len());
    let diagnostics = cohort_diagnostics(&inputs, &samples, &endpoint_map(&inputs)?);
    let mut gates = stats.gates;
    gates["stable_exits_retained"] =
        json!(exits["stable"] != 0 && exits["stable"] == exits["retained"]);
    gates["under_420_seconds"] = json!(within_deadline(wall, ms)?);
    let accepted = gates.as_object().unwrap().values().all(|v| v == true);
    ensure!(
        rows[0]["peakMiB"].is_number()
            && rows[1..5].iter().all(|r| r["seconds"].is_number())
            && manifest["programs"].is_object(),
        "missing trial metadata"
    );
    Ok(json!({
        "accepted": accepted, "gates": gates, "seconds": rows[0]["seconds"],
        "exit_replay": exits, "repeatability": stats.repeatability, "recent_exits": recent,
        "cohort_diagnostics": diagnostics,
        "stages_ms": times, "counts": counts, "regions": regions(&all_pass),
        "peak_mib": rows[0]["peakMiB"], "fixed": inputs.len(), "order": "ABBA",
        "passed": samples.each_ref().map(Sample::len),
        "stable": stats.stable, "retained": stats.retained,
        "fixed_regions": samples.each_ref().map(regions),
        "verify_s": rows[1..5].iter().map(|r| &r["seconds"]).collect::<Vec<_>>(),
        "binaries": manifest["programs"],
    }))
}

#[cfg(test)]
mod tests;
