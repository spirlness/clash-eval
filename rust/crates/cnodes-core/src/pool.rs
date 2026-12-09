//! 候选池：解析当天全部源，合并历史基础池，算出当天新增端点。
//!
//! 与 Python `cnodes/pool.py` 对齐：`parse_dir` → `is_valid` → `merge_unique`
//! → 与 base 对比 → 写 `pool.json` / `new.json` / `pool-stats.json`。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::parsing::{is_valid, merge_unique, parse_dir};
use crate::types::{Config, Node, PoolArgs, PoolInfo, Run};
use crate::util::{endpoint_key, log, read_json, truthy, value_string, write_json};

pub fn run(cfg: &Config, run: &Run, args: &PoolArgs) -> Result<PoolInfo> {
    let source_dir = match args.dir.as_deref().filter(|value| !value.is_empty()) {
        Some(dir) => resolve_path(cfg, dir),
        None => run.file("sources"),
    };
    let (nodes, stats) = parse_dir(&source_dir, true);
    log(format!(
        "解析 {} 个文件，原始条目 {}",
        stats.files,
        nodes.len()
    ));

    let valid: Vec<Node> = nodes
        .iter()
        .filter(|node| is_valid(node, false))
        .cloned()
        .collect();
    log(format!(
        "基础校验通过 {}（拒绝 {}）",
        valid.len(),
        nodes.len() - valid.len()
    ));

    let (merged, duplicates) = merge_unique(valid);
    log(format!(
        "凭据去重后 {}（重复 {}）",
        merged.len(),
        duplicates
    ));

    let base_path = match args.base.as_deref().filter(|value| !value.is_empty()) {
        Some(base) => resolve_path(cfg, base),
        None => cfg
            .path("paths.data", Some("data"))?
            .join("pools")
            .join("base.json"),
    };
    let base = read_base(&base_path)?;
    let base_endpoints: HashSet<(String, i64)> = base.iter().filter_map(endpoint_of).collect();
    let new_nodes: Vec<Node> = merged
        .iter()
        .filter(|node| !base_endpoints.contains(&endpoint_key(node)))
        .cloned()
        .collect();

    let base_count = base.len();
    let mut union_values = base;
    union_values.extend(new_nodes.iter().cloned().map(Value::Object));
    let union_count = union_values.len();
    let new_values: Vec<Value> = new_nodes.iter().cloned().map(Value::Object).collect();

    let mut types: BTreeMap<String, usize> = BTreeMap::new();
    for node in &merged {
        let kind = node.get("type").map(value_string).unwrap_or_default();
        *types.entry(kind).or_insert(0) += 1;
    }

    let info = PoolInfo {
        files: stats.files,
        raw: nodes.len(),
        valid: merged.len() + duplicates,
        unique: merged.len(),
        base: base_count,
        new: new_values.len(),
        union: union_count,
        types,
    };

    write_json(&run.file("pool.json"), &Value::Array(union_values))?;
    write_json(&run.file("new.json"), &Value::Array(new_values))?;
    write_json(
        &run.file("pool-stats.json"),
        &json!({
            "files": info.files,
            "raw": info.raw,
            "valid": info.valid,
            "unique": info.unique,
            "base": info.base,
            "new": info.new,
            "union": info.union,
            "types": info.types,
        }),
    )?;

    log(format!("新增端点 {}，合并后池 {}", info.new, info.union));
    log(format!("类型：{:?}", info.types));
    Ok(info)
}

/// 读取历史基础池；文件不存在返回空数组，非空且非数组时报错。
fn read_base(path: &Path) -> Result<Vec<Value>> {
    let value = read_json(path, Value::Array(Vec::new()))?;
    match value {
        Value::Array(items) => Ok(items),
        other if !truthy(&other) => Ok(Vec::new()),
        _ => bail!("基础池格式错误（应为数组）：{}", path.display()),
    }
}

fn endpoint_of(value: &Value) -> Option<(String, i64)> {
    value.as_object().map(endpoint_key)
}

/// 输入路径：绝对路径原样使用，相对路径相对仓库根。
fn resolve_path(cfg: &Config, raw: &str) -> PathBuf {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        cfg.root.join(path)
    }
}
