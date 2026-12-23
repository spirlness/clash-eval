//! 候选池：解析当天全部源，合并历史基础池，算出新增连接配置。
//!
//! 按文件顺序校验和去重，与 base 对比后写 `pool.json` / `new.json` / `pool-stats.json`。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use indexmap::IndexMap;
use serde_json::{json, Value};

use crate::parsing::{is_valid, visit_sources};
use crate::types::{Config, PoolArgs, PoolInfo, Run};
use crate::util::{identity_key, log, read_json, truthy, value_string, write_json};

pub fn run(cfg: &Config, run: &Run, args: &PoolArgs) -> Result<PoolInfo> {
    let source_dir = match args.dir.as_deref().filter(|value| !value.is_empty()) {
        Some(dir) => resolve_path(cfg, dir),
        None => run.file("sources"),
    };
    let mut valid_count = 0;
    // 保留首个有效来源及其插入顺序，复用连接标识与历史池比较。
    let mut merged = IndexMap::new();
    let stats = visit_sources(&source_dir, true, |nodes| {
        for node in nodes.into_iter().filter(|node| is_valid(node, false)) {
            valid_count += 1;
            merged.entry(identity_key(&node)).or_insert(node);
        }
    });
    let raw = stats.nodes;
    log(format!("解析 {} 个文件，原始条目 {raw}", stats.files));
    log(format!(
        "基础校验通过 {}（拒绝 {}）",
        valid_count,
        raw - valid_count
    ));
    let unique = merged.len();
    let mut types: BTreeMap<String, usize> = BTreeMap::new();
    for node in merged.values() {
        let kind = node.get("type").map(value_string).unwrap_or_default();
        *types.entry(kind).or_insert(0) += 1;
    }
    log(format!(
        "凭据去重后 {}（重复 {}）",
        unique,
        valid_count - unique
    ));
    let base_path = match args.base.as_deref().filter(|value| !value.is_empty()) {
        Some(base) => resolve_path(cfg, base),
        None => cfg
            .path("paths.data", Some("data"))?
            .join("pools")
            .join("base.json"),
    };
    let base = read_base(&base_path)?;
    let new_values: Vec<_> = {
        let base_identities: HashSet<_> = base
            .iter()
            .filter_map(Value::as_object)
            .map(identity_key)
            .collect();
        merged
            .into_iter()
            .filter(|(key, _)| !base_identities.contains(key))
            .map(|(_, node)| Value::Object(node))
            .collect()
    };
    let union: Vec<_> = base.iter().chain(&new_values).collect();

    let info = PoolInfo {
        files: stats.files,
        raw,
        valid: valid_count,
        unique,
        base: base.len(),
        new: new_values.len(),
        union: union.len(),
        types,
    };

    write_json(&run.file("pool.json"), &union)?;
    write_json(&run.file("new.json"), &new_values)?;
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

    log(format!(
        "新增连接配置 {}，合并后池 {}",
        info.new, info.union
    ));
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

/// 输入路径：绝对路径原样使用，相对路径相对仓库根。
fn resolve_path(cfg: &Config, raw: &str) -> PathBuf {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        cfg.root.join(path)
    }
}
