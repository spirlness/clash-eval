//! 候选池：解析当天全部源，合并历史基础池，算出新增连接配置。
//!
//! 按文件顺序校验和去重，与 base 对比后写 `pool.json` / `new.json` / `pool-stats.json`。

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use indexmap::IndexMap;
use serde::{Serialize, Serializer};
use serde_json::{json, Value};

use crate::parsing::{is_valid, visit_sources};
use crate::types::{Config, Node, PoolArgs, PoolInfo, Run};
use crate::util::{identity_key, log, read_json, truthy, value_string, write_json};

/// 顺序串联两个节点切片以流式序列化，避免分配合并后的 `Vec<&Value>`。
struct ChainedSlice<'a>(&'a [Value], &'a [Value]);

impl Serialize for ChainedSlice<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_seq(self.0.iter().chain(self.1.iter()))
    }
}

/// 统计协议类型分布；字符串键优先按 `&str` 原地递增，减少重复 `String` 分配。
fn count_types<'a>(nodes: impl IntoIterator<Item = &'a Node>) -> BTreeMap<String, usize> {
    let mut types: BTreeMap<String, usize> = BTreeMap::new();
    for node in nodes {
        let kind: Cow<'_, str> = match node.get("type") {
            Some(Value::String(s)) => Cow::Borrowed(s.as_str()),
            Some(value) => Cow::Owned(value_string(value)),
            None => Cow::Borrowed(""),
        };
        if let Some(count) = types.get_mut(kind.as_ref()) {
            *count += 1;
        } else {
            types.insert(kind.into_owned(), 1);
        }
    }
    types
}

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
    let types = count_types(merged.values());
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
    let mut in_base = vec![false; merged.len()];
    for obj in base.iter().filter_map(Value::as_object) {
        if let Some(idx) = merged.get_index_of(&identity_key(obj)) {
            in_base[idx] = true;
        }
    }
    let new_values: Vec<Value> = merged
        .into_iter()
        .enumerate()
        .filter_map(|(idx, (_, node))| (!in_base[idx]).then_some(Value::Object(node)))
        .collect();
    let union_len = base.len() + new_values.len();

    let info = PoolInfo {
        files: stats.files,
        raw,
        valid: valid_count,
        unique,
        base: base.len(),
        new: new_values.len(),
        union: union_len,
        types,
    };

    write_json(&run.file("pool.json"), &ChainedSlice(&base, &new_values))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;
    use serde_json::Map;

    fn node(value: Value) -> Node {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn chained_slice_serializes_identically_to_vec() {
        let a = [json!({"id": 1}), json!({"id": 2})];
        let b = [json!({"id": 3})];
        for (left, right) in [
            (&[][..], &[][..]),
            (&a[..], &[][..]),
            (&[][..], &b[..]),
            (&a[..], &b[..]),
        ] {
            let expected: Vec<&Value> = left.iter().chain(right.iter()).collect();
            assert_eq!(
                serde_json::to_string_pretty(&ChainedSlice(left, right)).unwrap(),
                serde_json::to_string_pretty(&expected).unwrap()
            );
        }
    }

    #[test]
    fn count_types_handles_strings_missing_and_non_strings() {
        let nodes = vec![
            node(json!({"type": "trojan"})),
            node(json!({"type": "trojan"})),
            node(json!({"type": "vless"})),
            node(json!({"type": 42})),
            node(json!({"type": 42})),
            node(json!({"type": null})),
            Map::new(),
        ];
        let counts = count_types(&nodes);
        let expected: BTreeMap<String, usize> =
            [("", 1), ("42", 2), ("None", 1), ("trojan", 2), ("vless", 1)]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
        assert_eq!(counts, expected);
    }

    #[test]
    fn pool_run_dedups_against_base_and_preserves_order() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            data: config::defaults(),
            source: None,
            root: dir.path().to_path_buf(),
        };
        let run = Run {
            path: dir.path().join("run"),
        };
        let sources = run.file("sources");
        std::fs::create_dir_all(&sources).unwrap();
        std::fs::write(
            sources.join("01.txt"),
            "trojan://p-base@BASE.example.com:443#dup-of-base\n\
             trojan://p-1@one.example.com:443#first-new\n\
             vless://11111111-1111-4111-8111-111111111111@two.example.com:443?type=tcp&security=tls#second-new\n",
        )
        .unwrap();
        std::fs::write(
            sources.join("02.txt"),
            "trojan://p-1@one.example.com:443#dup-new\n\
             trojan://p-3@three.example.com:443#third-new\n",
        )
        .unwrap();

        let base_path = dir.path().join("base.json");
        let base = json!([
            {
                "name": "unrelated-base",
                "type": "trojan",
                "server": "legacy.example.com",
                "port": 443,
                "password": "old"
            },
            {
                "name": "matched-base",
                "type": "trojan",
                "server": "base.example.com",
                "port": 443,
                "password": "p-base"
            }
        ]);
        std::fs::write(&base_path, base.to_string()).unwrap();

        let info = run_pool_for_test(&cfg, &run, &base_path);
        assert_eq!(
            (info.files, info.raw, info.valid, info.unique),
            (2, 5, 5, 4)
        );
        assert_eq!((info.base, info.new, info.union), (2, 3, 5));
        assert_eq!(info.types.get("trojan"), Some(&3));
        assert_eq!(info.types.get("vless"), Some(&1));

        let read = |name: &str| -> Value {
            serde_json::from_slice(&std::fs::read(run.file(name)).unwrap()).unwrap()
        };
        let new_json = read("new.json");
        let new_names: Vec<&str> = new_json
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["name"].as_str().unwrap())
            .collect();
        assert_eq!(new_names, vec!["first-new", "second-new", "third-new"]);

        let pool_json = read("pool.json");
        let pool_names: Vec<&str> = pool_json
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            pool_names,
            vec![
                "unrelated-base",
                "matched-base",
                "first-new",
                "second-new",
                "third-new"
            ]
        );
        assert_eq!(read("pool-stats.json")["union"], json!(5));
        assert_eq!(read("pool-stats.json")["new"], json!(3));
    }

    fn run_pool_for_test(cfg: &Config, run: &Run, base_path: &Path) -> PoolInfo {
        run_inner(
            cfg,
            run,
            &PoolArgs {
                base: Some(base_path.to_string_lossy().into_owned()),
                ..PoolArgs::default()
            },
        )
    }

    fn run_inner(cfg: &Config, run: &Run, args: &PoolArgs) -> PoolInfo {
        super::run(cfg, run, args).unwrap()
    }
}
