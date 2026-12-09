//! 电脑端订阅构建与下发（Clash Verge / mihomo）。
//!
//! 默认只生成预览（`data/runs/<run>/pc-preview.yaml`），加 `--apply` 才写线上
//! 订阅、同步 profile、热加载并复核；所有写操作前自动备份。与
//! `cnodes/build_pc.py` 一一对应：
//!
//! - [`build`] ↔ `build`：读 `verified.json`，组装订阅，内核 `-t` 校验后写预览；
//!   非 `--apply` 到此为止（dry-run）。
//! - [`_apply`] ↔ `_apply`：备份 → 写订阅/profile/runtime → 热加载 → 全量延迟
//!   复核 → 剔除失败节点二次下发 → GLOBAL 指向自动优选组。任何异常回滚。
//!
//! 本模块不会自行执行 `_apply`：只有 `BuildPcArgs::apply` 为真时 [`build`] 才会
//! 调用它；测试一律走 dry-run 或纯函数。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{json, Map, Value};

use crate::core;
use crate::net;
use crate::select;
use crate::types::{BuildPcArgs, Config, Node, PcInfo, Run};
use crate::util::{
    dump_yaml, load_yaml, log, read_json, stamp, truthy, value_i64, value_string, yaml_text,
};

/// `urllib.parse.quote(name, safe="")` 的等价字符集：只保留 RFC 3986 unreserved
/// （字母、数字与 `-._~`），其余一律百分号编码。
const PY_QUOTE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// `clash.test_url` 内置默认值（`config::defaults` 保证存在，这里只是兜底）。
const DEFAULT_TEST_URL: &str = "https://www.gstatic.com/generate_204";

/// 内核 `-t` 校验的最大剔除轮数（下发校验 60 次）。
const FIX_ROUNDS: usize = 60;

/// 单节点复核：每轮 7 秒超时、2 轮取最小正值。
const PRUNE_ROUNDS: usize = 2;
const PRUNE_TIMEOUT_MS: u64 = 7000;

/// 构建电脑端订阅，返回选点统计。
///
/// 非 `args.apply` 时只写 `pc-preview.yaml` 并记录 dry-run 日志；`apply` 为真时
/// 继续调用 [`_apply`] 下发（测试绝不触发）。
pub fn build(cfg: &Config, run: &Run, args: &BuildPcArgs) -> Result<PcInfo> {
    let verified_raw = read_json(&run.file("verified.json"), Value::Null)?;
    let verified = verified_nodes(&verified_raw, run)?;

    let sub_path = required_cfg_path(cfg, "clash.subscription")?;
    let sub = load_yaml(&sub_path)?;
    if !sub.is_object() || !sub.get("proxies").is_some_and(truthy) {
        bail!("线上订阅为空或格式异常");
    }

    let (mut data, info) = select::compose_pc(cfg, &verified, &sub)?;
    log(format!(
        "存活直连 {}，出口 {}",
        info.surv,
        py_counts(&info.counts)
    ));
    log(format!(
        "底座 {}：{}",
        info.bases.len(),
        py_list(&info.bases)
    ));
    log(format!("新增底座 {}", py_list(&info.new_bases)));
    log(format!("新增直连 {}", py_list(&info.new_direct)));
    if !info.dropped.is_empty() {
        log(format!("移除失效节点 {}", py_list(&info.dropped)));
    }

    let workdir = run.file("work");
    let invalid = core::fix_subscription(cfg, &mut data, &workdir, "pc", FIX_ROUNDS)?;
    if !invalid.is_empty() {
        log(format!(
            "内核校验再剔除 {} 条：{}",
            invalid.len(),
            py_list(&invalid)
        ));
    }
    _ensure_groups(&mut data);

    let preview = run.file("pc-preview.yaml");
    dump_yaml(&preview, &data)?;
    log(format!(
        "预览已写入 {}（{} 个节点，{} 个分组）",
        preview.display(),
        array_len(&data, "proxies"),
        array_len(&data, "proxy-groups")
    ));

    if !args.apply {
        log("dry-run：未改动线上订阅。确认后加 --apply 下发。");
        return Ok(info);
    }

    _apply(cfg, &mut data, run, !args.no_prune)?;
    Ok(info)
}

// ---------------------------------------------------------------------------
// verified.json
// ---------------------------------------------------------------------------

/// 把 `verified.json` 的数组转成节点列表；缺失或顶层不是数组时报错。
fn verified_nodes(raw: &Value, run: &Run) -> Result<Vec<Node>> {
    match raw {
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Object(obj) => Ok(obj.clone()),
                _ => bail!("verified.json 的节点必须是对象"),
            })
            .collect(),
        Value::Null => bail!(
            "{} 缺少 verified.json，请先运行 `cnodes verify`",
            run.name()
        ),
        _ => bail!("verified.json 顶层必须是数组"),
    }
}

// ---------------------------------------------------------------------------
// 延迟复核
// ---------------------------------------------------------------------------

/// `/proxies/<name>/delay?timeout=..&url=..`，编码规则与 `urllib.parse.quote(safe="")` 一致。
fn delay_url(test_url: &str, name: &str, timeout_ms: u64) -> String {
    let quoted_name = utf8_percent_encode(name, PY_QUOTE).to_string();
    let quoted_url = utf8_percent_encode(test_url, PY_QUOTE).to_string();
    format!("/proxies/{quoted_name}/delay?timeout={timeout_ms}&url={quoted_url}")
}

/// 从控制器响应里取 `delay`；缺失或非法（Python 里 `int()` 抛错）折算为 -1。
fn parse_delay(text: &str) -> i64 {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.get("delay").and_then(value_i64))
        .unwrap_or(-1)
}

/// 多轮结果折算：取最小正值；没有正值（含空列表）为 -1。
fn delay_best(results: &[i64]) -> i64 {
    results
        .iter()
        .copied()
        .filter(|ms| *ms > 0)
        .min()
        .unwrap_or(-1)
}

/// 对单个节点做多轮延迟测试；每一轮失败都记为 -1，不中断复核。
fn _delay(cfg: &Config, name: &str, rounds: usize, timeout_ms: u64) -> (Vec<i64>, i64) {
    let test_url = cfg.get_str("clash.test_url", DEFAULT_TEST_URL);
    let url = delay_url(&test_url, name, timeout_ms);
    let timeout = Duration::from_secs_f64(timeout_ms as f64 / 1000.0 + 6.0);
    let mut results = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        results.push(match net::api(cfg, &url, "GET", None, Some(timeout)) {
            Ok(text) => parse_delay(&text),
            Err(_) => -1,
        });
    }
    let best = delay_best(&results);
    (results, best)
}

// ---------------------------------------------------------------------------
// 分组清理
// ---------------------------------------------------------------------------

/// 逐轮删除没有成员的分组，并同步清掉其他分组里指向它们的引用；
/// 删除会让更多分组变空，因此循环到稳定。返回是否发生过删除。
fn _prune_empty_groups(data: &mut Value) -> bool {
    let mut changed = false;
    loop {
        let groups = clone_array(data, "proxy-groups");
        let empty: BTreeSet<String> = groups
            .iter()
            .filter(|group| !group.get("proxies").is_some_and(truthy))
            .filter_map(node_name)
            .collect();
        if empty.is_empty() {
            return changed;
        }
        let kept: Vec<Value> = groups
            .into_iter()
            .filter(|group| node_name(group).is_none_or(|name| !empty.contains(&name)))
            .collect();
        if let Some(obj) = data.as_object_mut() {
            obj.insert("proxy-groups".to_string(), Value::Array(kept));
        }
        remove_group_members(data, &empty);
        changed = true;
    }
}

/// `dialer-proxy` 指向的组/节点必须存在，否则丢弃该链路节点；丢弃后若分组
/// 变空则继续清理。最多 20 轮（与 Python 一致）。
fn _ensure_groups(data: &mut Value) {
    for _ in 0..20 {
        let groups: BTreeSet<String> = clone_array(data, "proxy-groups")
            .iter()
            .filter_map(node_name)
            .collect();
        let names: BTreeSet<String> = clone_array(data, "proxies")
            .iter()
            .filter_map(node_name)
            .collect();

        let mut dropped: BTreeSet<String> = BTreeSet::new();
        let mut keep: Vec<Value> = Vec::new();
        for proxy in clone_array(data, "proxies") {
            if let Some(reference) = proxy.get("dialer-proxy").filter(|value| truthy(value)) {
                let reference = value_string(reference);
                if !groups.contains(&reference) && !names.contains(&reference) {
                    let name = node_name(&proxy).unwrap_or_default();
                    log(format!(
                        "  丢弃链路节点 {name}（依赖的 {reference} 不存在）"
                    ));
                    dropped.insert(name);
                    continue;
                }
            }
            keep.push(proxy);
        }
        if dropped.is_empty() {
            return;
        }
        if let Some(obj) = data.as_object_mut() {
            obj.insert("proxies".to_string(), Value::Array(keep));
        }
        remove_group_members(data, &dropped);
        _prune_empty_groups(data);
    }
}

/// 按名字删除 proxies 项（找不到名字的项保留，避免误删）。
fn remove_proxies(data: &mut Value, names: &BTreeSet<String>) {
    if let Some(items) = data.get_mut("proxies").and_then(Value::as_array_mut) {
        items.retain(|proxy| node_name(proxy).is_none_or(|name| !names.contains(&name)));
    }
}

/// 从所有分组里摘掉指定名字的成员。
fn remove_group_members(data: &mut Value, names: &BTreeSet<String>) {
    if let Some(groups) = data.get_mut("proxy-groups").and_then(Value::as_array_mut) {
        for group in groups {
            if let Some(members) = group.get_mut("proxies").and_then(Value::as_array_mut) {
                members.retain(|member| member.as_str().is_none_or(|name| !names.contains(name)));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 下发（只实现，不在测试中执行）
// ---------------------------------------------------------------------------

/// 下发涉及的三份线上文件（备份、写入与回滚总是成套出现）。
#[derive(Clone, Copy)]
struct OnlineFiles<'a> {
    subscription: &'a Path,
    profile: &'a Path,
    runtime: &'a Path,
}

impl OnlineFiles<'_> {
    fn all(&self) -> [&Path; 3] {
        [self.subscription, self.profile, self.runtime]
    }
}

/// 备份并下发订阅；`prune` 时做全量延迟复核与二次下发。任何异常都从备份回滚
/// 三个文件，并在可能时重 PUT 旧 runtime。
fn _apply(cfg: &Config, data: &mut Value, run: &Run, prune: bool) -> Result<()> {
    let sub_path = required_cfg_path(cfg, "clash.subscription")?;
    let profile_path = required_cfg_path(cfg, "clash.profile")?;
    let runtime_path = required_cfg_path(cfg, "clash.runtime")?;
    let files = OnlineFiles {
        subscription: &sub_path,
        profile: &profile_path,
        runtime: &runtime_path,
    };

    let backup_parent = if cfg.get_bool("paths.backup", false) {
        cfg.path("paths.backup", None)?
    } else {
        run.file("backup")
    };
    let backup_dir = backup_parent.join(format!("clash-verge-maint-{}", stamp()));
    std::fs::create_dir_all(&backup_dir)?;

    let mut backups: Vec<(&Path, PathBuf)> = Vec::new();
    for src in files.all() {
        if src.exists() {
            let bak = backup_path(&backup_dir, src);
            std::fs::copy(src, &bak)?;
            backups.push((src, bak));
        }
    }
    log(format!("已备份到 {}", backup_dir.display()));

    let old_runtime = if runtime_path.exists() {
        Some(load_yaml(&runtime_path)?)
    } else {
        None
    };

    if let Err(err) = apply_online(cfg, data, &files, prune) {
        log("下发失败，回滚到备份……");
        let mut restore_errors: Vec<String> = Vec::new();
        for (src, bak) in &backups {
            if let Err(error) = std::fs::copy(bak, src) {
                restore_errors.push(format!("{}: {error}", src.display()));
            }
        }
        if let Some(old) = old_runtime.as_ref().filter(|value| truthy(value)) {
            if let Ok(text) = yaml_text(old) {
                let payload = json!({ "payload": text });
                let _ = net::api(
                    cfg,
                    "/configs?force=true",
                    "PUT",
                    Some(&payload),
                    Some(Duration::from_secs(40)),
                );
            }
        }
        if restore_errors.is_empty() {
            return Err(err);
        }
        return Err(err.context(format!("回滚未完全成功：{}", restore_errors.join("；"))));
    }

    if let Err(error) = set_global(cfg, data) {
        log(format!("设置 GLOBAL 失败：{error}"));
    }
    std::thread::sleep(Duration::from_secs(1));
    log(format!("GLOBAL = {}", global_now(cfg)));
    log(format!(
        "线上节点 {}，分组 {}",
        array_len(data, "proxies"),
        groups_summary(data)
    ));
    Ok(())
}

/// 下发主体：首轮写文件并热加载 → 可选的全量复核与二次下发。
fn apply_online(
    cfg: &Config,
    data: &mut Value,
    files: &OnlineFiles<'_>,
    prune: bool,
) -> Result<()> {
    write_and_push(cfg, data, files, true)?;
    std::thread::sleep(Duration::from_secs(2));

    if !prune {
        return Ok(());
    }

    log("全量复核：");
    let names: Vec<String> = clone_array(data, "proxies")
        .iter()
        .filter_map(node_name)
        .collect();
    let mut bad: Vec<String> = Vec::new();
    for name in &names {
        let (rs, best) = _delay(cfg, name, PRUNE_ROUNDS, PRUNE_TIMEOUT_MS);
        let best_text = if best > 0 {
            best.to_string()
        } else {
            "FAIL".to_string()
        };
        log(format!("  {name:<34} {:<16} {best_text}", py_int_list(&rs)));
        if best <= 0 {
            bad.push(name.clone());
        }
    }
    if bad.is_empty() {
        return Ok(());
    }

    log(format!("剔除失效 {}", py_list(&bad)));
    let bad_set: BTreeSet<String> = bad.iter().cloned().collect();
    remove_proxies(data, &bad_set);
    remove_group_members(data, &bad_set);
    _prune_empty_groups(data);
    _ensure_groups(data);
    if array_len(data, "proxies") == 0 || array_len(data, "proxy-groups") == 0 {
        bail!("复核后订阅为空，取消下发");
    }

    write_and_push(cfg, data, files, false)?;
    std::thread::sleep(Duration::from_secs(1));
    Ok(())
}

/// 写订阅 → 同步 profile → 用新数据覆盖 runtime 的三个键 → 热加载。
/// 首轮（`reset_flags`）同时重建 mode/tun/find-process-mode；二次下发只覆盖节点。
fn write_and_push(
    cfg: &Config,
    data: &Value,
    files: &OnlineFiles<'_>,
    reset_flags: bool,
) -> Result<()> {
    dump_yaml(files.subscription, data)?;
    std::fs::copy(files.subscription, files.profile)?;

    let mut runtime = if reset_flags {
        load_runtime(files.runtime)?
    } else {
        // 二次下发时 runtime 必然已由首轮写好；缺失按 Python 语义直接报错回滚。
        load_yaml(files.runtime)?
    };
    merge_runtime(&mut runtime, data)?;
    if reset_flags {
        set_runtime_flags(cfg, &mut runtime)?;
    }
    dump_yaml(files.runtime, &runtime)?;
    push_runtime(cfg, &runtime)
}

/// 读取 runtime 配置；文件不存在时视为空对象（与 Python 一致）。
fn load_runtime(path: &Path) -> Result<Value> {
    if path.exists() {
        load_yaml(path)
    } else {
        Ok(Value::Object(Map::new()))
    }
}

/// 用新订阅覆盖 runtime 的 `proxies` / `proxy-groups` / `rules`。
fn merge_runtime(runtime: &mut Value, data: &Value) -> Result<()> {
    let obj = runtime
        .as_object_mut()
        .ok_or_else(|| anyhow!("runtime 配置格式异常"))?;
    for key in ["proxies", "proxy-groups", "rules"] {
        let value = data
            .get(key)
            .cloned()
            .ok_or_else(|| anyhow!("订阅缺少 {key}"))?;
        obj.insert(key.to_string(), value);
    }
    Ok(())
}

/// `find-process-mode=off`、`mode=global`、`tun.enable=clash.tun`。
fn set_runtime_flags(cfg: &Config, runtime: &mut Value) -> Result<()> {
    let obj = runtime
        .as_object_mut()
        .ok_or_else(|| anyhow!("runtime 配置格式异常"))?;
    obj.insert("find-process-mode".to_string(), json!("off"));
    obj.insert("mode".to_string(), json!("global"));
    let tun = obj
        .entry("tun".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let tun = tun
        .as_object_mut()
        .ok_or_else(|| anyhow!("runtime 配置的 tun 字段格式异常"))?;
    tun.insert(
        "enable".to_string(),
        Value::Bool(cfg.get_bool("clash.tun", true)),
    );
    Ok(())
}

/// `PUT /configs?force=true` + `PATCH /configs {mode: global}`。
fn push_runtime(cfg: &Config, runtime: &Value) -> Result<()> {
    let payload = json!({ "payload": yaml_text(runtime)? });
    net::api(
        cfg,
        "/configs?force=true",
        "PUT",
        Some(&payload),
        Some(Duration::from_secs(40)),
    )?;
    net::api(
        cfg,
        "/configs",
        "PATCH",
        Some(&json!({ "mode": "global" })),
        None,
    )?;
    Ok(())
}

/// 把 GLOBAL 指向 `pc.group_auto`（存在时），否则第一个分组。
fn set_global(cfg: &Config, data: &Value) -> Result<()> {
    let groups = data
        .get("proxy-groups")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("没有 proxy-groups"))?;
    let names: Vec<String> = groups.iter().filter_map(node_name).collect();
    let auto = cfg
        .get("pc.group_auto")
        .filter(|value| truthy(value))
        .map(value_string);
    let target = auto
        .filter(|name| names.iter().any(|candidate| candidate == name))
        .or_else(|| names.first().cloned())
        .ok_or_else(|| anyhow!("没有可用的分组"))?;
    net::api(
        cfg,
        "/proxies/GLOBAL",
        "PUT",
        Some(&json!({ "name": target })),
        None,
    )?;
    Ok(())
}

/// 查询 GLOBAL 当前指向；失败记 `?`，字段缺失等价 Python 的 `None`。
fn global_now(cfg: &Config) -> String {
    match net::api(cfg, "/proxies/GLOBAL", "GET", None, None) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) => value
                .get("now")
                .map(value_string)
                .unwrap_or_else(|| "None".to_string()),
            Err(_) => "?".to_string(),
        },
        Err(_) => "?".to_string(),
    }
}

/// 备份目录里与源文件同名的目标路径；没有文件名（如盘符根）时与 Python
/// `src.name == ""` 一样落到备份目录本身，随后的复制会自然失败。
fn backup_path(backup_dir: &Path, src: &Path) -> PathBuf {
    match src.file_name() {
        Some(name) => backup_dir.join(name),
        None => backup_dir.to_path_buf(),
    }
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

/// 必填配置项按仓库根解析成路径；缺失时的提示与 Python `Config.require` 一致。
fn required_cfg_path(cfg: &Config, dotted: &str) -> Result<PathBuf> {
    cfg.require(dotted)?;
    cfg.path(dotted, None)
}

/// 读取顶层数组的克隆；缺失或不是数组时视为空列表。
fn clone_array(data: &Value, key: &str) -> Vec<Value> {
    data.get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn array_len(data: &Value, key: &str) -> usize {
    data.get(key)
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0)
}

fn node_name(node: &Value) -> Option<String> {
    node.get("name").and_then(Value::as_str).map(str::to_string)
}

/// Python `str(list[str])` 风格：`['a', 'b']`。
fn py_list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|item| py_quote(item)).collect();
    format!("[{}]", inner.join(", "))
}

/// Python `str(list[int])` 风格：`[123, -1]`。
fn py_int_list(items: &[i64]) -> String {
    let inner: Vec<String> = items.iter().map(i64::to_string).collect();
    format!("[{}]", inner.join(", "))
}

fn py_quote(item: &str) -> String {
    let escaped = item.replace('\\', "\\\\").replace('\'', "\\'");
    format!("'{escaped}'")
}

/// Python `str(dict)` 风格（`PcInfo::counts` 是有序 map，按地区名排序输出）。
fn py_counts(counts: &BTreeMap<String, usize>) -> String {
    let inner: Vec<String> = counts
        .iter()
        .map(|(key, value)| format!("{}: {}", py_quote(key), value))
        .collect();
    format!("{{{}}}", inner.join(", "))
}

/// 分组明细：`名称(成员数), ...`。
fn groups_summary(data: &Value) -> String {
    clone_array(data, "proxy-groups")
        .iter()
        .map(|group| {
            let name = group.get("name").map(value_string).unwrap_or_default();
            let count = group
                .get("proxies")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            format!("{name}({count})")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------------------
// 单元测试：私有 helper（E2E 见 tests/build_pc.rs）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn group(name: &str, members: &[&str]) -> Value {
        json!({ "name": name, "type": "select", "proxies": members })
    }

    fn node(name: &str, dialer: Option<&str>) -> Value {
        let mut node = json!({
            "name": name,
            "type": "vless",
            "server": "example.com",
            "port": 443,
        });
        if let Some(dialer) = dialer {
            node["dialer-proxy"] = json!(dialer);
        }
        node
    }

    fn group_names(data: &Value) -> Vec<String> {
        clone_array(data, "proxy-groups")
            .iter()
            .filter_map(node_name)
            .collect()
    }

    fn proxy_names(data: &Value) -> Vec<String> {
        clone_array(data, "proxies")
            .iter()
            .filter_map(node_name)
            .collect()
    }

    #[test]
    fn prune_empty_groups_cascades() {
        let mut data = json!({
            "proxies": [],
            "proxy-groups": [group("A", &["B"]), group("B", &[])],
        });
        assert!(_prune_empty_groups(&mut data));
        assert!(group_names(&data).is_empty());
    }

    #[test]
    fn prune_empty_groups_keeps_non_empty() {
        let mut data = json!({
            "proxy-groups": [group("A", &["P1"]), group("B", &["P2"])],
        });
        assert!(!_prune_empty_groups(&mut data));
        assert_eq!(group_names(&data), vec!["A", "B"]);
    }

    #[test]
    fn prune_empty_groups_drops_dangling_references() {
        let mut data = json!({
            "proxy-groups": [
                group("Empty", &[]),
                group("Main", &["Empty", "DIRECT"]),
            ],
        });
        assert!(_prune_empty_groups(&mut data));
        assert_eq!(group_names(&data), vec!["Main"]);
        assert_eq!(
            data["proxy-groups"][0]["proxies"],
            json!(["DIRECT"]),
            "指向已删分组的引用必须一并清掉"
        );
    }

    #[test]
    fn ensure_groups_drops_dangling_dialer_proxy() {
        let mut data = json!({
            "proxies": [
                node("P1", Some("MISSING")),
                node("P2", None),
            ],
            "proxy-groups": [group("Main", &["P1", "P2"])],
        });
        _ensure_groups(&mut data);
        assert_eq!(proxy_names(&data), vec!["P2"]);
        assert_eq!(data["proxy-groups"][0]["proxies"], json!(["P2"]));
    }

    #[test]
    fn ensure_groups_keeps_resolvable_dialer_proxy() {
        let mut data = json!({
            "proxies": [
                node("P1", Some("Main")),
                node("P2", Some("P1")),
            ],
            "proxy-groups": [group("Main", &["P1", "P2"])],
        });
        _ensure_groups(&mut data);
        assert_eq!(proxy_names(&data), vec!["P1", "P2"]);
        assert_eq!(data["proxy-groups"][0]["proxies"], json!(["P1", "P2"]));
    }

    #[test]
    fn ensure_groups_prunes_groups_emptied_by_drops() {
        let mut data = json!({
            "proxies": [node("P1", Some("MISSING"))],
            "proxy-groups": [
                group("Link", &["P1"]),
                group("Main", &["Link", "DIRECT"]),
            ],
        });
        _ensure_groups(&mut data);
        assert!(proxy_names(&data).is_empty());
        assert_eq!(group_names(&data), vec!["Main"]);
        assert_eq!(data["proxy-groups"][0]["proxies"], json!(["DIRECT"]));
    }

    #[test]
    fn delay_url_encodes_like_python_quote() {
        let url = delay_url("https://www.gstatic.com/generate_204", "HK 01/xx+y", 7000);
        assert_eq!(
            url,
            "/proxies/HK%2001%2Fxx%2By/delay?timeout=7000&url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204"
        );
    }

    #[test]
    fn delay_url_keeps_unreserved_characters() {
        let url = delay_url("http://a.b/c", "A-z_0.9~", 1000);
        assert_eq!(
            url,
            "/proxies/A-z_0.9~/delay?timeout=1000&url=http%3A%2F%2Fa.b%2Fc"
        );
    }

    #[test]
    fn delay_best_folds_failures_to_minus_one() {
        assert_eq!(delay_best(&[120, 80]), 80);
        assert_eq!(delay_best(&[120, -1]), 120);
        assert_eq!(delay_best(&[-1, -1]), -1);
        assert_eq!(delay_best(&[]), -1);
    }

    #[test]
    fn parse_delay_handles_bad_payloads() {
        assert_eq!(parse_delay(r#"{"delay": 321}"#), 321);
        assert_eq!(parse_delay(r#"{"delay": "123"}"#), 123);
        assert_eq!(parse_delay(r#"{"delay": null}"#), -1);
        assert_eq!(parse_delay(r#"{}"#), -1);
        assert_eq!(parse_delay("not json"), -1);
    }
}
