//! Aggregate only numeric measurements and known labels. Never serialize identity keys.
use crate::{
    ops, state,
    types::{Config, Run},
    util,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
pub(crate) fn distribution(mut v: Vec<u64>) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_unstable();
    let p = |n: usize| v[(v.len() * n).div_ceil(100) - 1];
    json!({"count":v.len(),"p50":p(50),"p90":p(90),"p95":p(95),"p99":p(99)})
}
#[derive(Default)]
struct Quality {
    all: HashSet<String>,
    good: HashSet<String>,
    regions: BTreeMap<String, usize>,
}
fn quality(run: &Run) -> Result<Option<Quality>> {
    let path = run.file("verified.json");
    if !path.try_exists()? {
        return Ok(None);
    }
    let nodes: Vec<crate::types::Node> =
        serde_json::from_slice(&std::fs::read(path)?).context("invalid verified.json")?;
    let mut q = Quality::default();
    for node in nodes {
        let k = util::identity_key(&node);
        ensure!(q.all.insert(k.clone()), "duplicate verification identity");
        if util::https_verified(&node) {
            q.good.insert(k);
            if let Some(cc) = util::nstr(&node, "_exit")
                .filter(|c| c.len() == 2 && c.bytes().all(|x| x.is_ascii_uppercase()))
            {
                *q.regions.entry(cc.into()).or_default() += 1;
            }
        }
    }
    Ok(Some(q))
}
fn numeric(value: &Value, keys: &str) -> Value {
    let mut out = json!({});
    for k in keys.split_whitespace() {
        if value[k].is_number() {
            out[k] = value[k].clone()
        }
    }
    out
}
fn stage(run: &Run, name: &str) -> Result<Value> {
    let v = util::read_json(&run.file(&format!("{name}-metrics.json")), Value::Null)?;
    if v.is_null() {
        return Ok(Value::Null);
    }
    ensure!(v.is_object(), "invalid stage metrics");
    let mut result=numeric(&v,"handshake_fallbacks switch_thread_ms wait_thread_ms request_thread_ms switches \
         planned_lanes working_lanes returned_jobs refine_peak overlapped_refinements \
         deferred_retries first_failed_nodes first_transport_failures final_failed_nodes retry_backoff_ms \
         candidates raw_candidates handshake_attempts handshake_passed rejected_by_core \
         passed selected tcp_attempts tcp_passed tcp_retries tcp_recovered cache_hits \
         tcp_workers handshake_workers refine_workers exit_workers exit_concurrency exit_retries \
         unknown_exits retried_handshakes recovered_handshakes tcp_ms handshake_ms \
         refine_ms core_ms exit_ms exit_drain_ms overlapped_exits https_ms lanes cores \
         retries recovered isolated_rechecks isolated_recovered transport_failures http_failures core_rejected \
         resolve_thread_ms connect_thread_ms switch_failures init_failures");
    if v["retention"].is_object() {
        result["retention"]=numeric(&v["retention"],"previous_verified missing_from_candidates excluded_by_budget tcp_failed core_rejected handshake_failed scan_passed");
    }
    if let Some(mode) = v["routing_mode"]
        .as_str()
        .filter(|m| matches!(*m, "direct" | "global"))
    {
        result["routing_mode"] = json!(mode);
    }
    if let Some(errors) = v["transport_errors"].as_object() {
        let mut filtered = serde_json::Map::new();
        for (key, value) in errors {
            if let (Some((site, kind)), Some(count)) = (key.split_once('/'), value.as_u64()) {
                if count > 0
                    && matches!(site, "gstatic" | "google" | "cf" | "github")
                    && matches!(
                        kind,
                        "TimeoutError" | "ConnectionResetError" | "URLError" | "unknown"
                    )
                {
                    filtered.insert(key.clone(), json!(count));
                }
            }
        }
        if !filtered.is_empty() {
            result["transport_errors"] = Value::Object(filtered);
        }
    }
    for k in ["latency_ms", "handshake_latency_ms"] {
        if v[k].is_object() {
            result[k] = numeric(&v[k], "count p50 p90 p95 p99");
        }
    }
    if let (Some(total), Some(good)) = (v["tcp_attempts"].as_u64(), v["tcp_passed"].as_u64()) {
        result["tcp_failed"] = total.saturating_sub(good).into();
    }
    Ok(result)
}
fn snapshot(run: &Run) -> Result<Value> {
    let mut out = json!({"version":1,"run":run.name(),"scan":stage(run,"scan")?,"verify":stage(run,"verify")?});
    if let Some(s) = ops::read_summary(run)? {
        out["status"] = json!(match s.status.as_str() {
            "success" => "success",
            "failed" => "failed",
            "running" => "running",
            _ => "unknown",
        });
        out["publish"] = json!({"preview":s.preview,"phone":s.phone_published,"pc":s.pc_applied,
            "partial":s.status=="failed" && s.phone_published==Some(true) && s.apply && !s.pc_applied});
        out["attempt"] = s.attempt.into();
        out["attempt_ms"] = s.attempt_ms.into();
        out["work_ms"] = s.work_ms.into();
        out["duration_ms"] = s.duration_ms.into();
        out["counts"] = json!(s.counts);
        for step in s.stages {
            if matches!(
                step.name.as_str(),
                "recover"
                    | "candidates"
                    | "prepare"
                    | "fetch"
                    | "pool"
                    | "scan"
                    | "verify"
                    | "phone"
                    | "pc"
            ) {
                let prior = out["stages_ms"][&step.name].as_u64().unwrap_or_default();
                out["stages_ms"][&step.name] = prior.saturating_add(step.duration_ms).into();
                out["attempt_stages_ms"][step.attempt.to_string()][&step.name] =
                    step.duration_ms.into();
            }
        }
    }
    let direct = util::read_json(&run.file("direct-session.json"), Value::Null)?;
    if let Some(path) = direct["path"].as_str().filter(|s| {
        matches!(
            *s,
            "disable_tun" | "already_off" | "process" | "interface" | "unconfirmed"
        )
    }) {
        out["direct_session"] = json!({"path":path,"off_ms":direct["off_ms"].as_u64(),"disabled_confirmed":direct["disabled_confirmed"].as_bool(),"restore_confirmed":direct["restore_confirmed"].as_bool()});
    }
    for name in ["scan", "verify"] {
        let window = util::read_json(&run.file(&format!("{name}-window.json")), Value::Null)?;
        if let Some(ms) = window["ms"].as_u64() {
            out["tun_ms"][name] = ms.into();
        }
    }
    if let Some(q) = quality(run)? {
        out["quality"] = json!({"tested":q.all.len(),"passed":q.good.len(),"regions":q.regions});
    }
    if let Ok(old) = util::read_json(&run.file("metrics.json"), Value::Null) {
        out["cli_peak_bytes"] = json!(old["cli_peak_bytes"].as_u64());
    }
    for step in ops::manual_records(run) {
        if matches!(
            step.name.as_str(),
            "fetch" | "pool" | "geo" | "scan" | "verify" | "build-pc" | "build-phone"
        ) {
            out["manual_ms"][&step.name] = step.duration_ms.into();
        }
    }
    let sources = util::read_json(&run.file("sources.index.json"), Value::Null)?;
    if let Some(rows) = sources.as_array() {
        let mut failures = BTreeMap::<&str, usize>::new();
        for kind in rows
            .iter()
            .filter_map(crate::sources::index_row_error_kind)
            .map(crate::net::FetchErrorKind::as_str)
        {
            *failures.entry(kind).or_default() += 1;
        }
        out["fetch_errors"] = json!(failures);
        out["fetch_attempted"] = json!(rows.len());
        out["fetch_latency_ms"] = distribution(
            rows.iter()
                .filter_map(|v| v["elapsed_ms"].as_u64())
                .collect(),
        );
    }
    Ok(out)
}
#[cfg(windows)]
fn peak_bytes() -> Option<usize> {
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..Default::default()
    };
    // SAFETY: current process pseudo-handle is always borrowed, buffer size matches the type.
    let success = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    (success != 0).then_some(counters.PeakWorkingSetSize)
}
#[cfg(not(windows))]
fn peak_bytes() -> Option<usize> {
    None
}
pub(crate) fn persist(run: &Run) {
    if let Err(err) = snapshot(run).and_then(|mut v| {
        v["cli_peak_bytes"] = json!(peak_bytes());
        util::write_json(&run.file("metrics.json"), &v)
    }) {
        util::log(format!("指标写入失败 {err}"));
    }
}
pub fn list(cfg: &Config, run: Option<&str>, last: usize) -> Result<()> {
    let runs = match run {
        Some(id) => vec![state::get_run(cfg, Some(id))?],
        None => state::list_runs(cfg).into_iter().take(last).collect(),
    };
    let rows = runs.iter().map(snapshot).collect::<Result<Vec<_>>>()?;
    println!("{}", serde_json::to_string_pretty(&rows)?);
    Ok(())
}
fn comparison(a: &Quality, b: &Quality) -> Value {
    let shared = a.all.intersection(&b.all).count();
    let stable = a.good.intersection(&b.good).count();
    let eligible = a.good.intersection(&b.all).count();
    json!({"common_tested":shared,"common_passed":stable,"eligible_baseline":eligible,
 "lost_on_common":eligible-stable,"not_retested":a.good.len()-eligible,
 "gained_on_common":b.good.intersection(&a.all).count()-stable,
 "retention_on_common":(eligible>0).then_some(stable as f64/eligible as f64),
 "retention_total":(!a.good.is_empty()).then_some(stable as f64/a.good.len() as f64)})
}
pub fn compare(cfg: &Config, base: &str, candidate: &str) -> Result<()> {
    let a = state::get_run(cfg, Some(base))?;
    let b = state::get_run(cfg, Some(candidate))?;
    let x = quality(&a)?.context("baseline missing verified.json")?;
    let y = quality(&b)?.context("candidate missing verified.json")?;
    let mut quality = comparison(&x, &y);
    if let Ok(Value::Array(scan)) = util::read_json(&b.file("scan.json"), Value::Null) {
        let scanned: HashSet<_> = scan
            .iter()
            .filter_map(Value::as_object)
            .map(util::identity_key)
            .collect();
        if y.all.is_subset(&scanned) {
            let passed = x.good.intersection(&scanned).count();
            let eligible = x.good.intersection(&y.all).count();
            quality["previous_verified"] = json!(x.good.len());
            quality["missing_before_verify"] = json!(x.good.len() - passed);
            quality["excluded_by_verify_selection"] = json!(passed - eligible);
            quality["https_failed"] = quality["lost_on_common"].clone();
            quality["retained"] = quality["common_passed"].clone();
            let trace = util::read_json(&b.file("scan-metrics.json"), Value::Null)?;
            let prior = &trace["retention"];
            if prior["base"] == a.name()
                && prior["previous_verified"] == x.good.len()
                && prior["scan_passed"] == passed
            {
                quality["before_verify"]=numeric(prior,"missing_from_candidates excluded_by_budget tcp_failed core_rejected handshake_failed");
            }
        }
    }
    let result = json!({"base":snapshot(&a)?,"candidate":snapshot(&b)?,"quality":quality});
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn attempts_are_aggregated_without_copying_raw_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let run = Run {
            path: temp.path().into(),
        };
        let mut summary = ops::RunSummary::new(&run, false);
        summary.attempt = 2;
        for (attempt, duration_ms) in [(1, 50), (2, 70)] {
            summary.stages.push(ops::StageRecord {
                attempt,
                duration_ms,
                name: "verify".into(),
                status: "success".into(),
                error: Some("SENSITIVE".into()),
            });
        }
        summary.write(&run).unwrap();
        util::write_json(
            &run.file("direct-session.json"),
            &json!({"path":"interface","off_ms":0,"source":"SENSITIVE"}),
        )
        .unwrap();
        let snapshot = snapshot(&run).unwrap();
        assert_eq!(snapshot["direct_session"]["off_ms"], 0);
        assert_eq!(snapshot["attempt_stages_ms"]["1"]["verify"], 50);
        assert_eq!(snapshot["attempt_stages_ms"]["2"]["verify"], 70);
        assert_eq!(snapshot["stages_ms"]["verify"], 120);
        assert!(!snapshot.to_string().contains("SENSITIVE"));
    }
    #[test]
    fn percentiles() {
        assert!(distribution(vec![]).is_null());
        let stats = distribution((1..=100).rev().collect());
        assert_eq!(
            stats,
            json!({"count":100,"p50":50,"p90":90,"p95":95,"p99":99})
        );
    }
    #[test]
    fn compare_never_leaks_keys() {
        let mut a = Quality::default();
        a.good.extend(["secret".to_string(), "gone".to_string()]);
        a.all = a.good.clone();
        let mut b = Quality::default();
        b.all.insert("secret".into());
        let row = comparison(&a, &b);
        assert_eq!(row["not_retested"], 1);
        assert_eq!(row["lost_on_common"], 1);
        assert!(!row.to_string().contains("secret"));
    }
    #[test]
    fn routing_mode_allowlist_drops_unknown_strings() {
        let temp = tempfile::tempdir().unwrap();
        let run = Run {
            path: temp.path().into(),
        };
        util::write_json(
            &run.file("scan-metrics.json"),
            &json!({"routing_mode":"direct","exit_concurrency":24}),
        )
        .unwrap();
        util::write_json(
            &run.file("verify-metrics.json"),
            &json!({
                "routing_mode":"LEAK-SECRET",
                "cores":1,
                "transport_errors":{
                    "cf/TimeoutError":2,
                    "google/URLError":1,
                    "cf/LEAK-SECRET":9,
                    "evil.example/URLError":3,
                    "gstatic/URLError":"not-a-number"
                }
            }),
        )
        .unwrap();
        let out = snapshot(&run).unwrap();
        assert_eq!(out["scan"]["routing_mode"], "direct");
        assert_eq!(out["scan"]["exit_concurrency"], 24);
        assert!(out["verify"].get("routing_mode").is_none());
        assert_eq!(out["verify"]["cores"], 1);
        assert_eq!(
            out["verify"]["transport_errors"],
            json!({"cf/TimeoutError":2,"google/URLError":1})
        );
        assert!(!out.to_string().contains("LEAK-SECRET"));
        assert!(!out.to_string().contains("evil.example"));
    }

    #[test]
    fn fetch_errors_prefer_structured_kind_with_legacy_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let run = Run {
            path: temp.path().into(),
        };
        util::write_json(
            &run.file("sources.index.json"),
            &json!([
                {"file": "ok", "error": null, "elapsed_ms": 10},
                {"file": "typed", "error": "custom text", "error_kind": "connect", "elapsed_ms": 20},
                {"file": "unknown_kind", "error": "proxy:超时", "error_kind": "LEAK", "elapsed_ms": 30},
                {"file": "legacy", "error": "proxy:HTTP 503", "elapsed_ms": 40},
                {"file": "limit", "error": "too big", "error_kind": "limit", "elapsed_ms": 50}
            ]),
        )
        .unwrap();
        let out = snapshot(&run).unwrap();
        assert_eq!(out["fetch_attempted"], 5);
        assert_eq!(
            out["fetch_errors"],
            json!({"connect": 1, "http": 1, "limit": 1, "timeout": 1})
        );
        assert!(!out.to_string().contains("LEAK"));
    }
}
