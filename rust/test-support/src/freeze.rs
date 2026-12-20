//! Prepare a private exit regression fixture without changing the gate's trusted hashes.
use crate::evidence::{frozen_bytes, identity, sha};
use anyhow::{ensure, Result};
use cnodes_core::util::truthy;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::Path,
};

pub fn freeze(root: &Path, anchor: &str, cutoff: &str, write: bool) -> Result<String> {
    ensure!(
        Regex::new(r"^[0-9]{8}-[0-9]{4}$")?.is_match(anchor),
        "invalid production run"
    );
    ensure!(
        Regex::new(r"^[0-9]{8}-[0-9]{6}$")?.is_match(cutoff),
        "invalid UTC cutoff"
    );
    let runs = root.join("data").join("runs");
    let compare = root.join("data").join("compare");
    let source = runs.join(anchor).join("scan.json");
    ensure!(source.is_file(), "production anchor missing");
    let pattern = Regex::new(r"^[0-9]{8}-[0-9]{4}")?;
    let mut paths = Vec::new();
    for entry in fs::read_dir(&runs)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path().join("scan.json");
        if pattern.is_match(&name) && name.as_ref() <= anchor && path.is_file() {
            paths.push(path);
        }
    }
    paths.sort();
    if compare.try_exists()? {
        let bound = format!("live-{cutoff}");
        let mut prior = Vec::new();
        for entry in fs::read_dir(&compare)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = entry
                .path()
                .join("trial")
                .join("runs")
                .join("live")
                .join("scan.json");
            if name.starts_with("live-") && name.as_ref() < bound.as_str() && path.is_file() {
                prior.push(path);
            }
        }
        prior.sort();
        paths.extend(prior);
    }

    let mut inputs = json!({});
    let mut missing = HashSet::new();
    let mut at_anchor = BTreeMap::new();
    for path in paths {
        let bytes = fs::read(&path)?;
        inputs[path.strip_prefix(root)?.to_string_lossy().as_ref()] = json!(sha(&bytes));
        for mut node in serde_json::from_slice::<Vec<Value>>(&bytes)? {
            if !truthy(&node["_exit"]) {
                missing.insert(identity(&node)?);
            }
            if path == source {
                let id = identity(&node)?;
                node.as_object_mut()
                    .unwrap()
                    .retain(|key, _| !key.starts_with('_'));
                at_anchor.insert(id, node);
            }
        }
    }
    let selected: Vec<_> = at_anchor
        .into_iter()
        .filter(|(id, _)| missing.contains(id))
        .take(21)
        .map(|(_, n)| n)
        .collect();
    ensure!(
        selected.len() == 21,
        "fewer than 21 distinct historical failures"
    );
    let bytes = frozen_bytes(Value::Array(selected));
    let digest = sha(&bytes);
    let parent = compare.join("exit-fixtures");
    let folder = parent.join(&anchor[..8]);
    let pool = folder.join("pool.json");
    if write {
        fs::create_dir_all(parent)?;
        fs::create_dir(&folder)
            .map_err(|_| anyhow::anyhow!("cannot create a new fixture directory"))?;
        let manifest = json!({
            "anchor": source.strip_prefix(root)?, "before_utc": cutoff,
            "sha256": digest, "inputs": inputs,
        });
        fs::write(pool, bytes)?;
        cnodes_core::util::write_text(
            &folder.join("manifest.json"),
            &serde_json::to_string_pretty(&manifest)?,
        )?;
    } else if pool.try_exists()? {
        ensure!(fs::read(pool)? == bytes, "frozen sample changed");
    }
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence::read;

    #[test]
    fn rotation_uses_distinct_failures_before_cutoff_and_cannot_overwrite() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let anchor = "20261219-1055";
        let cutoff = "20261219-130000";
        let run = root.join("data/runs").join(anchor);
        let old = root.join("data/compare/live-20261219-125959-old/trial/runs/live");
        let new = root.join("data/compare/live-20261219-130000-new/trial/runs/live");
        for dir in [&run, &old, &new] {
            fs::create_dir_all(dir)?;
        }
        let mut anchor_nodes: Vec<_> = (1..=24)
            .map(|i| {
                json!({
                    "server": "例子.测试", "name": "测试🙂", "port": i,
                    "_exit": "US", "opts": {"b": i, "a": null},
                })
            })
            .collect();
        let history: Vec<_> = (2..=25)
            .map(|i| json!({"server":"例子.测试","port":i,"opts":{"b":i,"a":null}}))
            .collect();
        fs::write(run.join("scan.json"), serde_json::to_vec(&anchor_nodes)?)?;
        fs::write(new.join("scan.json"), serde_json::to_vec(&history)?)?;
        let duplicated = [&history[..20], &history[..20]].concat();
        fs::write(old.join("scan.json"), serde_json::to_vec(&duplicated)?)?;
        assert!(freeze(root, anchor, cutoff, true).is_err());
        fs::write(old.join("scan.json"), serde_json::to_vec(&history)?)?;
        let digest = freeze(root, anchor, cutoff, false)?;
        assert_eq!(
            digest,
            "4591afce4942d6f89758922ad6d95f454cc4ba302416264c5025d77c70dc34ef"
        );
        let folder = root.join("data/compare/exit-fixtures/20261219");
        assert!(!folder.exists());
        anchor_nodes.reverse();
        fs::write(run.join("scan.json"), serde_json::to_vec(&anchor_nodes)?)?;
        assert_eq!(freeze(root, anchor, cutoff, true)?, digest);
        let sample = read(folder.join("pool.json"))?;
        assert_eq!(sample.as_array().unwrap().len(), 21);
        assert!(sample
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n.get("_exit").is_none() && (2..=24).contains(&n["port"].as_i64().unwrap())));
        assert_eq!(
            read(folder.join("manifest.json"))?["inputs"]
                .as_object()
                .unwrap()
                .len(),
            2
        );
        assert!(freeze(root, anchor, cutoff, true).is_err());
        assert_eq!(freeze(root, anchor, cutoff, false)?, digest);
        fs::write(folder.join("pool.json"), "[]")?;
        assert!(freeze(root, anchor, cutoff, false).is_err());
        Ok(())
    }
}
