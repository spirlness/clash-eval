use super::*;

fn sample(items: &[(usize, &str)]) -> Sample {
    items
        .iter()
        .map(|(n, cc)| (n.to_string(), cc.to_string()))
        .collect()
}

#[test]
fn exit_pin_is_versioned_and_never_self_approved() {
    assert_eq!(pinned_exit_digest(&json!({})).unwrap(), LEGACY_EXIT_DIGEST);
    assert_ne!(EXIT_DIGEST, LEGACY_EXIT_DIGEST);
    assert_eq!(
        pinned_exit_digest(&json!({"exit_fixture_sha256":EXIT_DIGEST})).unwrap(),
        EXIT_DIGEST
    );
    for bad in [json!(null), json!(""), json!("0".repeat(64))] {
        assert!(pinned_exit_digest(&json!({"exit_fixture_sha256":bad})).is_err());
    }
}

#[test]
fn extra_success_does_not_offset_lost_node() {
    let a = sample(&[(1, "DE"), (2, "US")]);
    let b = sample(&[(1, "DE"), (3, "US"), (4, "JP")]);
    let gates = compare(&[a.clone(), b.clone(), b, a], 4).gates;
    assert_eq!(gates["no_count_loss"], true);
    assert_eq!(gates["stable_nodes_retained"], false);
}

#[test]
fn disappearing_region() {
    let a = sample(&[(1, "DE"), (2, "US")]);
    let b = sample(&[(1, "DE"), (2, "DE")]);
    assert_eq!(
        compare(&[a.clone(), b.clone(), b, a], 2).gates["stable_regions_retained"],
        false
    );
}

#[test]
fn lost_count() {
    let a = sample(&[(1, "DE"), (2, "US")]);
    let mut samples = std::array::from_fn(|_| a.clone());
    assert!(compare(&samples, 2)
        .gates
        .as_object()
        .unwrap()
        .values()
        .all(|v| v == true));
    samples[2].remove("2");
    assert_eq!(compare(&samples, 2).gates["no_count_loss"], false);
}

#[test]
fn exit_count_can_hide_stable_node_loss() {
    let a = sample(&[(1, "DE"), (2, "US")]);
    let stats = compare(
        &[
            a.clone(),
            sample(&[(1, "DE"), (3, "US")]),
            sample(&[(1, "DE"), (4, "US")]),
            a,
        ],
        4,
    );
    assert_eq!((stats.stable, stats.retained), (2, 1));
}

#[test]
fn union_hides_instability() {
    let set = |n: usize| (0..n).map(|i| (i.to_string(), "US".to_owned())).collect();
    let stats = compare(&[set(20), set(10), set(30), set(20)], 30);
    assert!(stats.gates.as_object().unwrap().values().all(|v| v == true));
    assert_eq!(stats.repeatability["candidate_rates"], json!([0.5, 1.0]));
    let a = sample(&[(1, "US"), (2, "DE")]);
    let stats = compare(
        &[a.clone(), sample(&[(1, "US")]), sample(&[(2, "DE")]), a],
        2,
    );
    assert_eq!(stats.retained, 2);
    assert_eq!(stats.repeatability["both_rate"], 0.0);
    assert_eq!(stats.repeatability["small_sample"], true);
    assert_eq!(
        stats.repeatability["missing_regions"],
        json!([["DE"], ["US"]])
    );
}

#[test]
fn region_changes_cover_candidate_only_and_baseline() {
    let a = sample(&[(1, "US"), (2, "DE")]);
    let b1 = sample(&[(1, "JP"), (2, "DE"), (3, "SG")]);
    let b2 = sample(&[(1, "US"), (2, "FR"), (3, "HK")]);
    let info = compare(&[a.clone(), b1, b2, a], 3).repeatability;
    assert_eq!(info["changed_region_between_candidates"], 3);
    assert_eq!(info["changed_region_from_baseline"], json!([1, 1]));
}

#[test]
fn strict_deadline() -> Result<()> {
    assert!(within_deadline(419.999, 419900.)?);
    assert!(!within_deadline(420., 419950.)?);
    assert!(!within_deadline(419.9, 420000.)?);
    assert!(within_deadline(317., 400000.).is_err());
    assert!(within_deadline(405., 400000.).is_err());
    Ok(())
}

#[test]
fn bad_status_and_duplicate_identities_cannot_pass() {
    let mut node = json!({"_https_ok":true,"_https":{"google":[204],"cf":[200]}});
    assert!(results(vec![node.clone()]).is_err());
    node["_https"]["gstatic"] = json!([204.0]);
    assert_eq!(results(vec![node.clone()]).unwrap().1.len(), 1);
    assert!(results(vec![node.clone(), node.clone()]).is_err());
    node["_exit"] = json!("us");
    assert!(results(vec![node]).is_err());
}

#[test]
fn empty_baseline_cannot_pass() {
    let stats = compare(&Default::default(), 0);
    assert_eq!(stats.gates["baseline_nonempty"], false);
    assert!(stats.repeatability["both_rate"].is_null());
    assert_eq!(stats.repeatability["within_version_flips"], json!([0, 0]));
}

#[test]
fn cohort_diagnostics_tracks_duplicate_endpoints_and_flips() -> Result<()> {
    let inputs = vec![
        json!({"server":"Shared.Example","port":443,"uuid":"1"}),
        json!({"server":"shared.example","port":"443","uuid":"2"}),
        json!({"server":"other.example","port":443,"uuid":"3"}),
    ];
    let ids: Vec<_> = inputs.iter().map(identity).collect::<Result<_>>()?;
    let pick = |idxs: &[usize]| -> Sample {
        idxs.iter()
            .map(|&i| (ids[i].clone(), "DE".to_owned()))
            .collect()
    };
    let samples = [
        pick(&[0, 1, 2]),
        pick(&[0, 1, 2]),
        pick(&[2]),
        pick(&[0, 1]),
    ];
    let cmp = compare(&samples, inputs.len());
    assert_eq!(cmp.gates["no_count_loss"], false);
    assert_eq!(cmp.repeatability["within_version_flips"], json!([1, 2]));
    let diag = cohort_diagnostics(&inputs, &samples, &endpoint_map(&inputs)?);
    assert_eq!(diag["total_nodes"], 3);
    assert_eq!(diag["unique_endpoints"], 2);
    assert_eq!(diag["duplicate_endpoint_nodes"], 1);
    assert_eq!(diag["passed_unique_endpoints"], json!([2, 2, 1, 1]));
    assert_eq!(diag["count_diff"], -1);
    assert_eq!(diag["endpoint_sum_diff"], 0);
    assert_eq!(diag["within_version_node_flips"], json!([1, 2]));
    assert_eq!(diag["within_version_endpoint_flips"], json!([1, 1]));
    Ok(())
}

#[test]
fn exit_replay_rejects_changed_bytes_and_missing_rows() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let pool: Vec<_> = (1..=21)
        .map(|i| json!({"port":i,"server":"node.example"}))
        .collect();
    let bytes = serde_json::to_vec(&pool)?;
    let digest = sha(&bytes);
    let mut rows = Vec::new();
    for (i, side) in SIDES.iter().enumerate() {
        let name = format!("missing{}{side}", i + 1);
        let dir = tmp.path().join(&name);
        fs::create_dir(&dir)?;
        fs::write(dir.join("pool.json"), &bytes)?;
        let mut scan = pool.clone();
        scan[0]["_exit"] = json!("US");
        fs::write(dir.join("scan.json"), serde_json::to_vec(&scan)?)?;
        rows.push(json!({"slot":name,"stage":"scan","side":side,"rc":0,"unchanged":true,"fallback":false,"count":21}));
    }
    let check = |rows: &[Value]| exit_check(tmp.path(), rows, "missing", &digest);
    let report = check(&rows)?;
    assert_eq!(report["retained"], 1);
    assert_eq!(report["unknown_rates"][0], 20.0 / 21.0);
    assert!(check(&rows[1..]).is_err());
    fs::write(
        tmp.path().join("missing2B/pool.json"),
        serde_json::to_vec_pretty(&pool)?,
    )?;
    assert!(check(&rows).is_err());
    Ok(())
}
