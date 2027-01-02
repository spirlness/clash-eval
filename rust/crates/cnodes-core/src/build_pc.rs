//! 电脑端订阅构建与下发（Clash Verge / mihomo）。
//!
//! 默认只生成预览（`data/runs/<run>/pc-preview.yaml`），加 `--apply` 才写线上
//! 订阅、同步 profile、热加载并复核；所有写操作前自动备份并记录事务日志：
//!
//! - [`build`]：读 `verified.json`，组装订阅，内核 `-t` 校验后写预览；
//!   非 `--apply` 到此为止（dry-run）。
//! - `_apply`：备份 → 写订阅/profile/runtime → 热加载 → 全量延迟
//!   复核 → 剔除失败节点二次下发 → GLOBAL 指向自动优选组并校验目标状态。任何异常回滚。
//!
//! 本模块不会自行执行 `_apply`：只有 `BuildPcArgs::apply` 为真时 [`build`] 才会
//! 调用它；测试一律走 dry-run 或纯函数。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{json, Map, Value};

use crate::core;
use crate::net;
use crate::select;
use crate::state;
use crate::transaction::{self, ControllerState, RestoreController, Transaction};
use crate::types::{BuildPcArgs, Config, Node, PcInfo, Run};
use crate::util::{dump_yaml, load_yaml, log, read_json, truthy, value_string, yaml_text};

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

/// 单节点复核：每轮 5 秒超时、最多 2 轮，首轮正延迟即短路。
const PRUNE_ROUNDS: usize = 2;
const PRUNE_TIMEOUT_MS: u64 = 5000;

/// 开始下发或维护前恢复上次未完成事务，防止部分新配置继续留在线上。
pub fn recover_pending(cfg: &Config) -> Result<()> {
    recover_inner(cfg).context(cnodes_domain::result::Failure::Recovery)
}
fn recover_inner(cfg: &Config) -> Result<()> {
    let mut reload = |files: &[transaction::FileBackup], controller: Option<&ControllerState>| {
        reload_recovered_runtime(cfg, files, controller, &mut |value| {
            restore_runtime(cfg, value, controller)
        })
    };
    for parent in backup_parents(cfg)? {
        transaction::recover_checked(
            &parent,
            &mut |files, prior| validate_recovery(cfg, files, prior),
            &mut reload,
        )?;
    }
    Ok(())
}
/// 电脑端下发事务的只读检查结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingApplyState {
    Clean,
    Pending(usize),
    Corrupted(String),
}

pub fn pending_state(cfg: &Config) -> Result<PendingApplyState> {
    let mut pending_count = 0usize;
    let mut first_corrupted: Option<String> = None;
    for parent in backup_parents(cfg)? {
        if !parent.try_exists()? {
            continue;
        }
        for entry in std::fs::read_dir(&parent)? {
            let entry = entry?;
            let path = entry.path();
            let journal = path.join(transaction::JOURNAL_NAME);
            if !journal.try_exists()? {
                continue;
            }
            let dir_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown");
            match crate::util::read_json(&journal, Value::Null) {
                Ok(doc) => match doc["state"].as_str() {
                    Some("committed" | "restored") => {}
                    Some("pending") => pending_count += 1,
                    _ => {
                        if first_corrupted.is_none() {
                            first_corrupted = Some(format!("{dir_name}（状态字段缺失或无效）"));
                        }
                    }
                },
                Err(_) => {
                    if first_corrupted.is_none() {
                        first_corrupted = Some(format!("{dir_name}（JSON 读取或解析失败）"));
                    }
                }
            }
        }
    }
    if let Some(detail) = first_corrupted {
        Ok(PendingApplyState::Corrupted(detail))
    } else if pending_count > 0 {
        Ok(PendingApplyState::Pending(pending_count))
    } else {
        Ok(PendingApplyState::Clean)
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn pending(cfg: &Config) -> Result<bool> {
    Ok(!matches!(pending_state(cfg)?, PendingApplyState::Clean))
}
fn normalize_path_key(path: &Path) -> PathBuf {
    let mut key = path.to_owned();
    if cfg!(windows) {
        key.as_mut_os_str().make_ascii_lowercase();
    }
    key
}

fn runtime_backup<'a>(
    cfg: &Config,
    files: &'a [transaction::FileBackup],
) -> Result<&'a transaction::FileBackup> {
    let target = required_cfg_path(cfg, "clash.runtime")?;
    let key = normalize_path_key(&target);
    files
        .iter()
        .find(|file| file.existed && normalize_path_key(&file.target) == key)
        .with_context(|| format!("事务缺少当前 runtime 的旧版本：{}", target.display()))
}

fn validate_recovery(
    cfg: &Config,
    files: &[transaction::FileBackup],
    prior: Option<&ControllerState>,
) -> Result<()> {
    if prior.is_some_and(|p| p.endpoint != net::controller_endpoint(cfg)) {
        bail!(
            "事务属于其他 Clash 控制器（记录为 {}，当前配置为 {}），请用原配置执行 `cnodes --config <原配置> recover`",
            prior.map(|p| p.endpoint.as_str()).unwrap_or("unknown"),
            net::controller_endpoint(cfg)
        );
    }
    let mut expected = std::collections::BTreeSet::new();
    for key in ["clash.subscription", "clash.profile", "clash.runtime"] {
        // 旧版纯文件事务可能只配置订阅。
        if prior.is_none() && cfg.get_str(key, "").trim().is_empty() {
            continue;
        }
        if !expected.insert(normalize_path_key(&required_cfg_path(cfg, key)?)) {
            bail!("当前下发目标重复");
        }
    }
    if files.is_empty()
        || files.len() != expected.len()
        || files
            .iter()
            .any(|f| !expected.remove(&normalize_path_key(&f.target)))
    {
        bail!("事务目标与当前配置不一致，请勿修改 clash.subscription/profile/runtime，改用原配置执行 `cnodes --config <原配置> recover`");
    }
    if !cfg.get_str("clash.runtime", "").trim().is_empty() {
        let f = runtime_backup(cfg, files)?;
        if !load_yaml(&f.backup)?.is_object() {
            bail!("runtime 备份格式异常");
        }
    }
    Ok(())
}

pub(crate) fn backup_parents(cfg: &Config) -> Result<Vec<std::path::PathBuf>> {
    let data = cfg.path("paths.data", Some("data"))?;
    let mut parents = vec![data.join("backups")];
    // 旧版运行名可包含任意层目录，跳过链接和已经找到的事务目录。
    let mut dirs = vec![state::runs_root(cfg)];
    while let Some(root) = dirs.pop() {
        let entries = match std::fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("读取运行目录 {}", root.display())),
        };
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if entry.metadata()?.file_attributes() & 0x400 != 0 {
                    continue;
                }
            }
            let path = entry.path();
            if entry.file_name() == "backup" {
                parents.push(path.clone());
            }
            if !path.join(transaction::JOURNAL_NAME).try_exists()? {
                dirs.push(path);
            }
        }
    }
    if !cfg.get_str("paths.backup", "").trim().is_empty() {
        parents.push(cfg.path("paths.backup", None)?);
    }
    parents.sort();
    parents.dedup();
    Ok(parents)
}
/// 文件恢复后把备份中的旧 runtime 重新热加载，避免控制器继续运行新配置。
fn reload_recovered_runtime(
    cfg: &Config,
    files: &[transaction::FileBackup],
    prior: Option<&ControllerState>,
    push: &mut PushHook<'_>,
) -> Result<()> {
    if let Some(prior) = prior {
        if prior.endpoint != net::controller_endpoint(cfg) {
            bail!(
                "事务属于其他 Clash 控制器（记录为 {}，当前配置为 {}），请用原配置执行 `cnodes --config <原配置> recover`",
                prior.endpoint,
                net::controller_endpoint(cfg)
            );
        }
    } else if cfg.get_str("clash.runtime", "").trim().is_empty() {
        // Legacy file-only transactions may not include a runtime.
        return Ok(());
    }
    let file = runtime_backup(cfg, files)?;
    let old = load_yaml(&file.backup)
        .with_context(|| format!("读取旧 runtime 备份失败：{}", file.backup.display()))?;
    push(&old)?;
    log("未完成下发已回滚，旧 runtime 已重新加载");
    Ok(())
}

/// 构建电脑端订阅，返回选点统计。
///
/// 非 `args.apply` 时只写 `pc-preview.yaml` 并记录 dry-run 日志；`apply` 为真时
/// 继续调用 [`_apply`] 下发（测试绝不触发）。开始前会恢复上次未完成的下发事务。
pub fn build(cfg: &Config, run: &Run, args: &BuildPcArgs) -> Result<PcInfo> {
    recover_pending(cfg)?;
    let raw = read_json(&run.file("verified.json"), Value::Null)?;
    let verified = verified_nodes(raw, run)?;
    let batch =
        cnodes_domain::node::VerifiedBatch::from_records(verified, &cfg.data["verify"]["require"]);
    build_checked(cfg, run, args, &batch, &|| Ok(()))
}

pub(crate) fn build_checked(
    cfg: &Config,
    run: &Run,
    args: &BuildPcArgs,
    batch: &cnodes_domain::node::VerifiedBatch,
    check: &dyn Fn() -> Result<()>,
) -> Result<PcInfo> {
    let verified = batch.nodes();
    check()?;

    let sub_path = required_cfg_path(cfg, "clash.subscription")?;
    let sub = load_yaml(&sub_path)?;
    if !sub.is_object() || !sub.get("proxies").is_some_and(truthy) {
        bail!("线上订阅为空或格式异常");
    }

    let (mut data, info) = select::compose_pc(cfg, verified, &sub)?;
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
    if array_len(&data, "proxies") == 0 || array_len(&data, "proxy-groups") == 0 {
        bail!("订阅为空或没有有效分组，取消写入（未改动线上订阅）");
    }

    let preview = run.file("pc-preview.yaml");
    dump_yaml(&preview, &data)?;
    log(format!(
        "预览已写入 {}（{} 个节点，{} 个分组）",
        preview.display(),
        array_len(&data, "proxies"),
        array_len(&data, "proxy-groups")
    ));

    if !args.apply {
        log("dry-run：已生成预览。确认后加 --apply 下发。");
        return Ok(info);
    }

    check()?;
    _apply(cfg, &mut data, !args.no_prune)?;
    Ok(info)
}

// ---------------------------------------------------------------------------
// verified.json
// ---------------------------------------------------------------------------

/// 把 `verified.json` 的数组按值移入节点列表；缺失或顶层不是数组时报错。
fn verified_nodes(raw: Value, run: &Run) -> Result<Vec<Node>> {
    match raw {
        Value::Array(items) => items
            .into_iter()
            .map(|item| match item {
                Value::Object(obj) => Ok(obj),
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

/// 多轮结果折算：取最小正值；没有正值（含空列表）为 -1。
fn delay_best(results: &[i64]) -> i64 {
    results
        .iter()
        .copied()
        .filter(|ms| *ms > 0)
        .min()
        .unwrap_or(-1)
}

/// Errors propagate through the existing transaction, never into the prune set.
fn recheck_node(
    cfg: &Config,
    name: &str,
    rounds: usize,
    timeout_ms: u64,
) -> Result<(Vec<i64>, i64)> {
    let url = delay_url(
        &cfg.get_str("clash.test_url", DEFAULT_TEST_URL),
        name,
        timeout_ms,
    );
    let timeout = Duration::from_millis(timeout_ms.saturating_add(6000));
    let mut results = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let observation = net::controller_request(cfg, &url, "GET", None, Some(timeout))
            .and_then(|resp| crate::delay::decode(resp).map_err(anyhow::Error::from));
        match observation {
            Ok(sample) => {
                let ms = sample.ms();
                results.push(ms);
                if ms > 0 {
                    // 首轮测得明确正延迟即已证在线存活，不再白跑后续轮次。
                    break;
                }
            }
            Err(err) => {
                // A healthy config endpoint alone cannot validate a failed probe.
                net::api(cfg, "/configs", "GET", None, Some(Duration::from_secs(2)))
                    .context("复核中控制器不可用")?;
                if results.iter().any(|&ms| ms > 0) {
                    // 前序轮次已测得明确正延迟，节点已证存活；偶发模糊错误不再触发整次事务回滚。
                    break;
                }
                if results.is_empty() && rounds > 1 {
                    // The only safe outcome after an ambiguous first response is a positive probe.
                    let second = net::controller_request(cfg, &url, "GET", None, Some(timeout))
                        .and_then(|resp| crate::delay::decode(resp).map_err(anyhow::Error::from))
                        .context("复核证据不足，取消剔除")?;
                    if second.ms() > 0 {
                        return Ok((vec![second.ms()], second.ms()));
                    }
                }
                return Err(err.context("复核证据不足，取消剔除"));
            }
        }
    }
    let best = delay_best(&results);
    Ok((results, best))
}

// ---------------------------------------------------------------------------
// 分组清理
// ---------------------------------------------------------------------------

/// 逐轮删除没有成员的分组，并同步清掉其他分组里指向它们的引用；
/// 删除会让更多分组变空，因此循环到稳定。返回是否发生过删除。
fn _prune_empty_groups(data: &mut Value) -> bool {
    let mut changed = false;
    loop {
        let empty: BTreeSet<String> = match data.get("proxy-groups").and_then(Value::as_array) {
            Some(groups) => {
                // 常见无变更路径：先不可变检查，零克隆、零集合分配直接返回。
                if !groups.iter().any(|group| {
                    !group.get("proxies").is_some_and(truthy) && node_name_str(group).is_some()
                }) {
                    return changed;
                }
                groups
                    .iter()
                    .filter(|group| !group.get("proxies").is_some_and(truthy))
                    .filter_map(node_name)
                    .collect()
            }
            None => return changed,
        };
        if empty.is_empty() {
            return changed;
        }
        if let Some(groups) = data.get_mut("proxy-groups").and_then(Value::as_array_mut) {
            groups.retain(|group| node_name_str(group).is_none_or(|name| !empty.contains(name)));
        }
        remove_group_members(data, &empty);
        changed = true;
    }
}

/// `dialer-proxy` 指向的组/节点必须存在，否则丢弃该链路节点；丢弃后若分组
/// 变空则继续清理。最多 20 轮（与 Python 一致）。
fn _ensure_groups(data: &mut Value) {
    for _ in 0..20 {
        let (dropped, drop_flags): (BTreeSet<String>, Vec<bool>) = {
            let Some(proxies) = data.get("proxies").and_then(Value::as_array) else {
                return;
            };
            // 无任何非空 dialer-proxy 时零克隆、零分配直接返回。
            if !proxies
                .iter()
                .any(|proxy| proxy.get("dialer-proxy").is_some_and(truthy))
            {
                return;
            }
            let groups: BTreeSet<&str> = data
                .get("proxy-groups")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(node_name_str).collect())
                .unwrap_or_default();
            let names: BTreeSet<&str> = proxies.iter().filter_map(node_name_str).collect();

            let mut dropped = BTreeSet::new();
            let mut drop_flags = Vec::new();
            for (idx, proxy) in proxies.iter().enumerate() {
                if let Some(reference) = proxy
                    .get("dialer-proxy")
                    .and_then(|v| truthy(v).then_some(v))
                {
                    let ref_str = value_string(reference);
                    if !groups.contains(ref_str.as_str()) && !names.contains(ref_str.as_str()) {
                        let name = node_name(proxy).unwrap_or_default();
                        log(format!("  丢弃链路节点 {name}（依赖的 {ref_str} 不存在）"));
                        dropped.insert(name);
                        if drop_flags.is_empty() {
                            drop_flags.resize(proxies.len(), false);
                        }
                        drop_flags[idx] = true;
                    }
                }
            }
            (dropped, drop_flags)
        };
        if dropped.is_empty() {
            return;
        }
        if let Some(proxies) = data.get_mut("proxies").and_then(Value::as_array_mut) {
            let mut idx = 0usize;
            proxies.retain(|_| {
                let keep = !drop_flags[idx];
                idx += 1;
                keep
            });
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

impl OnlineFiles<'_> {}

type PushHook<'a> = dyn FnMut(&Value) -> Result<()> + 'a;

/// 备份并下发订阅；`prune` 时做全量延迟复核与二次下发。任何异常都从备份回滚
/// 三个文件，并在可能时重 PUT 旧 runtime。
#[derive(Debug, Clone, PartialEq, Eq)]
struct TargetState {
    mode: String,
    tun: bool,
}

fn target_state_from_runtime(runtime: &Value) -> Result<TargetState> {
    let mode = runtime["mode"]
        .as_str()
        .filter(|mode| !mode.is_empty())
        .context("目标 runtime 缺少 mode")?
        .to_string();
    let tun = runtime["tun"]["enable"]
        .as_bool()
        .context("目标 runtime 缺少布尔值 tun.enable")?;
    Ok(TargetState { mode, tun })
}

fn _apply(cfg: &Config, data: &mut Value, prune: bool) -> Result<()> {
    let live = controller_state(cfg).context("无法记录下发前的 Clash 控制器状态")?;
    let mut push = |runtime: &Value| push_runtime(cfg, runtime);
    let mut set =
        |data: &Value, expected: &TargetState| apply_and_verify_target(cfg, data, expected);
    let mut restore = |files: &[transaction::FileBackup], controller: Option<&ControllerState>| {
        reload_recovered_runtime(cfg, files, controller, &mut |value| {
            restore_runtime(cfg, value, controller)
        })
    };
    _apply_with(
        cfg,
        data,
        prune,
        live,
        ApplyHooks {
            push: &mut push,
            set: &mut set,
            restore: &mut restore,
        },
    )
}

struct ApplyHooks<'a> {
    push: &'a mut PushHook<'a>,
    set: &'a mut dyn FnMut(&Value, &TargetState) -> Result<()>,
    restore: &'a mut RestoreController<'a>,
}

fn _apply_with(
    cfg: &Config,
    data: &mut Value,
    prune: bool,
    live: ControllerState,
    hooks: ApplyHooks<'_>,
) -> Result<()> {
    let sub_path = required_cfg_path(cfg, "clash.subscription")?;
    let profile_path = required_cfg_path(cfg, "clash.profile")?;
    let runtime_path = required_cfg_path(cfg, "clash.runtime")?;
    if !load_yaml(&runtime_path)
        .with_context(|| format!("下发需要可恢复的现有 runtime {}", runtime_path.display()))?
        .is_object()
    {
        bail!("现有 runtime 配置格式异常：{}", runtime_path.display());
    }
    let files = OnlineFiles {
        subscription: &sub_path,
        profile: &profile_path,
        runtime: &runtime_path,
    };

    let backup_parent =
        std::path::absolute(if cfg.get_str("paths.backup", "").trim().is_empty() {
            cfg.path("paths.data", Some("data"))?.join("backups")
        } else {
            cfg.path("paths.backup", None)?
        })?;
    let targets = vec![sub_path.clone(), profile_path.clone(), runtime_path.clone()];
    let transaction = Transaction::begin_with_controller(&backup_parent, &targets, Some(live))?;
    log(format!("已备份到 {}", transaction.directory().display()));

    let outcome = apply_online(cfg, data, &files, prune, &transaction, hooks.push)
        .and_then(|expected| (hooks.set)(data, &expected).context("设置 GLOBAL 失败"))
        .and_then(|()| transaction.commit().context("提交下发事务失败"));
    if let Err(err) = outcome {
        log("下发失败，回滚到备份……");
        if let Err(restore_error) = transaction.restore(hooks.restore) {
            return Err(err
                .context(format!(
                    "回滚未完全成功，保留事务清单 {}：{restore_error:#}",
                    transaction
                        .directory()
                        .join(transaction::JOURNAL_NAME)
                        .display()
                ))
                .context(crate::result::Failure::Recovery));
        }
        return Err(err.context(crate::result::Failure::RolledBack));
    }

    log(format!(
        "线上节点 {}，分组 {}",
        array_len(data, "proxies"),
        groups_summary(data)
    ));
    Ok(())
}

fn recheck<T: Send>(
    names: &[String],
    workers: usize,
    probe: impl Fn(&str) -> T + Sync,
) -> Result<Vec<T>> {
    use rayon::prelude::*;
    let progress = crate::progress::Progress::new("复核", names.len());
    let results = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()?
        .install(|| {
            names
                .par_iter()
                .map(|name| {
                    let result = probe(name);
                    progress.tick();
                    result
                })
                .collect::<Vec<_>>()
        });
    Ok(results)
}

/// 热加载后的就绪等待：先睡最短生效窗口，再轮询控制器 `/configs` 直到响应或到达上限。
fn wait_after_reload(cfg: &Config, min_wait: Duration, max_wait: Duration) {
    let deadline = std::time::Instant::now() + max_wait;
    if !min_wait.is_zero() {
        std::thread::sleep(min_wait.min(max_wait));
    }
    loop {
        if net::api(
            cfg,
            "/configs",
            "GET",
            None,
            Some(Duration::from_millis(500)),
        )
        .is_ok()
        {
            return;
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100).min(left));
    }
}

/// 下发主体：首轮写文件并热加载 → 可选的全量复核与二次下发。
fn apply_online(
    cfg: &Config,
    data: &mut Value,
    files: &OnlineFiles<'_>,
    prune: bool,
    transaction: &Transaction,
    push: &mut PushHook<'_>,
) -> Result<TargetState> {
    let expected = write_and_push(cfg, data, files, true, transaction, push)?;
    wait_after_reload(cfg, Duration::from_millis(400), Duration::from_secs(2));

    if !prune {
        return Ok(expected);
    }

    log("全量复核：");
    let names: Vec<String> = clone_array(data, "proxies")
        .iter()
        .filter_map(node_name)
        .collect();
    let mut bad: Vec<String> = Vec::new();
    let workers = usize::from(cfg.concurrency()?.pc.recheck_workers.clamp(1, 16));
    let results = recheck(&names, workers, |name| {
        recheck_node(cfg, name, PRUNE_ROUNDS, PRUNE_TIMEOUT_MS)
    })?;
    for (name, result) in names.iter().zip(results) {
        let (rs, best) = result?;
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
        return Ok(expected);
    }

    net::api(cfg, "/configs", "GET", None, None).context("复核后控制器不可用，取消剔除")?;
    log(format!("剔除失效 {}", py_list(&bad)));
    let bad_set: BTreeSet<String> = bad.iter().cloned().collect();
    remove_proxies(data, &bad_set);
    remove_group_members(data, &bad_set);
    _prune_empty_groups(data);
    _ensure_groups(data);
    if array_len(data, "proxies") == 0 || array_len(data, "proxy-groups") == 0 {
        bail!("复核后订阅为空，取消下发");
    }

    let expected = write_and_push(cfg, data, files, false, transaction, push)?;
    wait_after_reload(cfg, Duration::from_millis(250), Duration::from_secs(1));
    Ok(expected)
}

/// 写订阅 → 同步 profile → 用新数据覆盖 runtime 的三个键 → 热加载。
/// 首轮（`reset_flags`）同时重建 mode/tun/find-process-mode；二次下发只覆盖节点。
fn write_and_push(
    cfg: &Config,
    data: &Value,
    files: &OnlineFiles<'_>,
    reset_flags: bool,
    transaction: &Transaction,
    push: &mut PushHook<'_>,
) -> Result<TargetState> {
    // 所有 YAML 在修改任何目标前完成序列化，避免半份新配置。
    let subscription = yaml_text(data)?;
    let mut runtime = load_yaml(files.runtime)?;
    merge_runtime(&mut runtime, data)?;
    if reset_flags {
        set_runtime_flags(cfg, &mut runtime)?;
    }
    let runtime_text = yaml_text(&runtime)?;
    let expected = target_state_from_runtime(&runtime)?;
    transaction.replace(files.subscription, subscription.as_bytes())?;
    transaction.replace(files.profile, subscription.as_bytes())?;
    transaction.replace(files.runtime, runtime_text.as_bytes())?;
    push(&runtime)?;
    Ok(expected)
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
    load_online_runtime(cfg, runtime)?;
    net::api(
        cfg,
        "/configs",
        "PATCH",
        Some(&json!({ "mode": "global" })),
        None,
    )?;
    Ok(())
}

fn load_online_runtime(cfg: &Config, runtime: &Value) -> Result<()> {
    let payload = json!({ "payload": yaml_text(runtime)? });
    net::api(
        cfg,
        "/configs?force=true",
        "PUT",
        Some(&payload),
        Some(Duration::from_secs(40)),
    )?;
    Ok(())
}

fn controller_state(cfg: &Config) -> Result<ControllerState> {
    read_state(cfg, None)
}
fn read_state(cfg: &Config, timeout: Option<Duration>) -> Result<ControllerState> {
    let config: Value = serde_json::from_str(&net::api(cfg, "/configs", "GET", None, timeout)?)?;
    Ok(ControllerState {
        endpoint: net::controller_endpoint(cfg),
        mode: config["mode"]
            .as_str()
            .filter(|mode| !mode.is_empty())
            .context("控制器未返回 mode")?
            .to_string(),
        tun: config["tun"]["enable"]
            .as_bool()
            .context("控制器未返回布尔值 tun.enable")?,
        global: global_selection(cfg, timeout)?,
    })
}

fn restore_runtime(cfg: &Config, runtime: &Value, prior: Option<&ControllerState>) -> Result<()> {
    load_online_runtime(cfg, runtime)?;
    if let Some(prior) = prior {
        net::api(
            cfg,
            "/configs",
            "PATCH",
            Some(&json!({
                "mode": prior.mode, "tun": {"enable": prior.tun}
            })),
            None,
        )?;
        net::api(
            cfg,
            "/proxies/GLOBAL",
            "PUT",
            Some(&json!({"name": prior.global})),
            None,
        )?;
        wait_for_controller_state(
            cfg,
            &prior.mode,
            prior.tun,
            &prior.global,
            "回滚后控制器状态读回失败",
            "Clash 控制器尚未恢复原 mode、TUN 或 GLOBAL",
        )?;
    }
    Ok(())
}

/// 把 GLOBAL 指向 `pc.group_auto`（存在时），否则第一个分组。
fn set_global(cfg: &Config, data: &Value) -> Result<String> {
    let groups = data
        .get("proxy-groups")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("没有 proxy-groups"))?;
    let names: Vec<String> = groups.iter().filter_map(node_name).collect();
    let auto = cfg
        .get_value("pc.group_auto")
        .and_then(|v| truthy(&v).then_some(v))
        .map(|v| value_string(&v));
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
    Ok(target)
}

fn wait_for_controller_state(
    cfg: &Config,
    expected_mode: &str,
    expected_tun: bool,
    expected_global: &str,
    read_err_msg: &str,
    mismatch_msg: &str,
) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut attempts = 0usize;
    let mut last_err: Option<anyhow::Error> = None;
    let mut last_mismatch = false;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if attempts > 0 && left < Duration::from_millis(50) {
            break;
        }
        attempts += 1;
        let timeout = Some(left.clamp(Duration::from_millis(50), Duration::from_secs(2)));
        match read_state(cfg, timeout) {
            Ok(current)
                if current.mode == expected_mode
                    && current.tun == expected_tun
                    && current.global == expected_global =>
            {
                return Ok(());
            }
            Ok(_) => {
                last_mismatch = true;
                last_err = None;
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100).min(left));
    }
    if !last_mismatch {
        if let Some(err) = last_err {
            return Err(err.context(read_err_msg.to_string()));
        }
    }
    bail!("{mismatch_msg}")
}

fn verify_target_state(cfg: &Config, expected: &TargetState, target: &str) -> Result<()> {
    wait_for_controller_state(
        cfg,
        &expected.mode,
        expected.tun,
        target,
        "控制器目标状态读回失败，取消提交",
        "控制器 mode、TUN 或 GLOBAL 未达到目标，取消提交",
    )
}

fn apply_and_verify_target(cfg: &Config, data: &Value, expected: &TargetState) -> Result<()> {
    let target = set_global(cfg, data)?;
    verify_target_state(cfg, expected, &target)?;
    log(format!("GLOBAL = {target}"));
    Ok(())
}

fn global_selection(cfg: &Config, timeout: Option<Duration>) -> Result<String> {
    let response: Value =
        serde_json::from_str(&net::api(cfg, "/proxies/GLOBAL", "GET", None, timeout)?)?;
    response["now"]
        .as_str()
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .context("控制器未返回 GLOBAL 的当前选择")
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

/// 必填配置项按仓库根解析成路径；缺失时的提示与 Python `Config.require` 一致。
fn required_cfg_path(cfg: &Config, dotted: &str) -> Result<PathBuf> {
    cfg.require(dotted)?;
    Ok(std::path::absolute(cfg.path(dotted, None)?)?)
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

fn node_name_str(node: &Value) -> Option<&str> {
    node.get("name").and_then(Value::as_str)
}

fn node_name(node: &Value) -> Option<String> {
    node_name_str(node).map(str::to_string)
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
    use crate::config;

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
    fn recovers_deeply_nested_legacy_backup() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut cfg = Config::new(config::defaults(), None, tmp.path().to_owned());
        let target = cfg.root.join("subscription.yaml");
        cfg.data["clash"]["subscription"] = json!(target);
        std::fs::write(&target, b"original")?;
        let parent = state::runs_root(&cfg).join("a/b/c/backup");
        let tx = Transaction::begin(&parent, std::slice::from_ref(&target))?;
        tx.replace(&target, b"partial")?;
        assert!(pending(&cfg)?);
        recover_pending(&cfg)?;
        assert_eq!(std::fs::read(target)?, b"original");
        assert!(!pending(&cfg)?);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn recovery_accepts_runtime_case_change_through_reload() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut cfg = Config::new(config::defaults(), None, tmp.path().to_owned());
        let runtime = cfg.root.join("Runtime.yaml");
        cfg.data["clash"]["runtime"] = json!("runtime.yaml");
        let parent = cfg.root.join("data/backups");
        std::fs::write(&runtime, b"mode: rule\n")?;
        let tx = Transaction::begin(&parent, std::slice::from_ref(&runtime))?;
        tx.replace(&runtime, b"mode: global\n")?;
        let mut pushed = Vec::new();
        transaction::recover_checked(
            &parent,
            &mut |files, prior| validate_recovery(&cfg, files, prior),
            &mut |files, prior| {
                reload_recovered_runtime(&cfg, files, prior, &mut |value| {
                    pushed.push(value.clone());
                    Ok(())
                })
            },
        )?;
        assert_eq!(pushed, [json!({"mode": "rule"})]);
        assert_eq!(std::fs::read(runtime)?, b"mode: rule\n");
        assert!(!pending(&cfg)?);
        Ok(())
    }

    #[test]
    fn recovery_reloads_old_runtime_through_push_hook() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let runtime = tmp.path().join("runtime.yaml");
        std::fs::write(&runtime, b"mode: rule\nrules:\n  - MATCH,DIRECT\n").unwrap();
        let mut data = config::defaults();
        data["clash"]["runtime"] = json!(runtime.to_string_lossy());
        let cfg = Config {
            data,
            source: None,
            root: tmp.path().to_path_buf(),
        };
        let files = vec![transaction::FileBackup {
            target: runtime.clone(),
            backup: runtime.clone(),
            existed: true,
        }];
        let mut pushed = Vec::new();
        reload_recovered_runtime(&cfg, &files, None, &mut |value| {
            pushed.push(value.clone());
            Ok(())
        })
        .expect("应重新加载旧 runtime");
        assert_eq!(pushed.len(), 1);
        assert_eq!(pushed[0]["mode"], json!("rule"));
    }

    #[test]
    fn apply_push_failure_restores_all_three_files() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let subscription = tmp.path().join("subscription.yaml");
        let profile = tmp.path().join("profile.yaml");
        let runtime = tmp.path().join("runtime.yaml");
        std::fs::write(&subscription, b"subscription-old").unwrap();
        std::fs::write(&profile, b"profile-old").unwrap();
        std::fs::write(&runtime, b"mode: rule\nrules:\n  - MATCH,DIRECT\n").unwrap();

        let mut data = config::defaults();
        data["clash"]["subscription"] = json!(subscription.to_string_lossy());
        data["clash"]["profile"] = json!(profile.to_string_lossy());
        data["clash"]["runtime"] = json!(runtime.to_string_lossy());
        let cfg = Config {
            data,
            source: None,
            root: tmp.path().to_path_buf(),
        };
        let mut subscription_data = json!({
            "proxies": [node("P1", None)],
            "proxy-groups": [group("Main", &["P1"])],
            "rules": ["MATCH,DIRECT"],
        });

        let mut push = |_: &Value| Err(anyhow!("push boom"));
        let mut restored = false;
        let mut restore = |files: &[transaction::FileBackup],
                           controller: Option<&ControllerState>| {
            assert_eq!(controller.unwrap().mode, "rule");
            reload_recovered_runtime(&cfg, files, controller, &mut |runtime| {
                assert_eq!(runtime["mode"], json!("rule"), "回滚应重新推送旧 runtime");
                restored = true;
                Ok(())
            })
        };
        let mut set = |_: &Value, _: &TargetState| Ok(());

        let err = _apply_with(
            &cfg,
            &mut subscription_data,
            false,
            ControllerState {
                endpoint: net::controller_endpoint(&cfg),
                mode: "rule".into(),
                tun: true,
                global: "DIRECT".into(),
            },
            ApplyHooks {
                push: &mut push,
                set: &mut set,
                restore: &mut restore,
            },
        )
        .expect_err("热加载失败必须返回错误");
        assert!(format!("{err:#}").contains("push boom"), "{err}");
        assert_eq!(std::fs::read(&subscription).unwrap(), b"subscription-old");
        assert_eq!(std::fs::read(&profile).unwrap(), b"profile-old");
        assert_eq!(
            std::fs::read(&runtime).unwrap(),
            b"mode: rule\nrules:\n  - MATCH,DIRECT\n"
        );
        assert!(restored, "失败后应重新推送旧 runtime");
        assert!(tmp.path().join("data/backups").is_dir());
        assert!(!pending(&cfg).unwrap());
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
    fn bounded_parallel_probes_preserve_identity() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let names: Vec<_> = (0..16).map(|i| i.to_string()).collect();
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let results = recheck(&names, 4, |name| {
            peak.fetch_max(active.fetch_add(1, SeqCst) + 1, SeqCst);
            std::thread::sleep(Duration::from_millis(10));
            active.fetch_sub(1, SeqCst);
            name.to_owned()
        })
        .unwrap();
        assert_eq!(results, names);
        assert!((2..=4).contains(&peak.load(SeqCst)));
    }

    fn mock_controller_config(addr: std::net::SocketAddr) -> Config {
        let mut data = config::defaults();
        data["clash"]["controller"] = json!(format!("http://{addr}"));
        Config {
            data,
            source: None,
            root: std::env::temp_dir(),
        }
    }

    #[test]
    fn recheck_node_short_circuits_after_first_positive_sample() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let cfg = mock_controller_config(server.server_addr().to_ip().unwrap());
        let delay_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let delay_calls_bg = std::sync::Arc::clone(&delay_calls);
        let handle = std::thread::spawn(move || {
            let req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            delay_calls_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            req.respond(tiny_http::Response::from_string(r#"{"delay":120}"#).with_status_code(200))
                .unwrap();
        });
        let (rounds, best) = recheck_node(&cfg, "P1", 2, 1000).unwrap();
        assert_eq!(rounds, vec![120]);
        assert_eq!(best, 120);
        handle.join().unwrap();
        assert_eq!(delay_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn recheck_node_retries_second_round_after_negative_first_sample() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let cfg = mock_controller_config(server.server_addr().to_ip().unwrap());
        let handle = std::thread::spawn(move || {
            for round in 0..2 {
                let req = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                let (code, body) = if round == 0 {
                    (503, r#"{"message":"An error occurred in the delay test"}"#)
                } else {
                    (200, r#"{"delay":180}"#)
                };
                req.respond(tiny_http::Response::from_string(body).with_status_code(code))
                    .unwrap();
            }
        });
        let (rounds, best) = recheck_node(&cfg, "P1", 2, 1000).unwrap();
        assert_eq!(rounds, vec![-1, 180]);
        assert_eq!(best, 180);
        handle.join().unwrap();
    }

    #[test]
    fn wait_after_reload_returns_promptly_once_controller_responds() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let cfg = mock_controller_config(server.server_addr().to_ip().unwrap());
        let handle = std::thread::spawn(move || {
            let req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            req.respond(
                tiny_http::Response::from_string(r#"{"mode":"global","tun":{"enable":true}}"#)
                    .with_status_code(200),
            )
            .unwrap();
        });
        let started = std::time::Instant::now();
        wait_after_reload(&cfg, Duration::from_millis(50), Duration::from_secs(2));
        let elapsed = started.elapsed();
        handle.join().unwrap();
        assert!(
            elapsed < Duration::from_millis(500),
            "等待耗时过长：{elapsed:?}"
        );
    }

    #[test]
    fn recheck_node_aborts_when_first_round_failed_and_second_is_503() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let cfg = mock_controller_config(server.server_addr().to_ip().unwrap());
        let handle = std::thread::spawn(move || {
            let mut delay_calls = 0usize;
            for _ in 0..3 {
                let req = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                let (code, body) = if req.url().starts_with("/configs") {
                    (200, r#"{"mode":"global","tun":{"enable":true}}"#)
                } else {
                    delay_calls += 1;
                    if delay_calls == 1 {
                        (503, r#"{"message":"An error occurred in the delay test"}"#)
                    } else {
                        (503, "")
                    }
                };
                req.respond(tiny_http::Response::from_string(body).with_status_code(code))
                    .unwrap();
            }
        });
        let err = recheck_node(&cfg, "P1", 2, 1000).unwrap_err();
        assert!(format!("{err:#}").contains("复核证据不足"), "{err:#}");
        handle.join().unwrap();
    }

    #[test]
    fn verify_target_state_tolerates_transient_read_error_within_deadline() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let cfg = mock_controller_config(server.server_addr().to_ip().unwrap());
        let expected = TargetState {
            mode: "global".into(),
            tun: true,
        };
        let handle = std::thread::spawn(move || {
            let mut config_calls = 0usize;
            while let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(5)) {
                let is_global = req.url().starts_with("/proxies/GLOBAL");
                let (code, body) = if req.url().starts_with("/configs") {
                    config_calls += 1;
                    if config_calls == 1 {
                        (503, "")
                    } else {
                        (200, r#"{"mode":"global","tun":{"enable":true}}"#)
                    }
                } else {
                    (200, r#"{"now":"Auto"}"#)
                };
                req.respond(tiny_http::Response::from_string(body).with_status_code(code))
                    .unwrap();
                if config_calls >= 2 && is_global {
                    break;
                }
            }
        });
        verify_target_state(&cfg, &expected, "Auto").unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn verify_target_state_fails_on_persistent_mismatch() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let cfg = mock_controller_config(server.server_addr().to_ip().unwrap());
        let expected = TargetState {
            mode: "global".into(),
            tun: true,
        };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_flag = std::sync::Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(200)) {
                    let body = if req.url().starts_with("/configs") {
                        r#"{"mode":"rule","tun":{"enable":true}}"#
                    } else {
                        r#"{"now":"Auto"}"#
                    };
                    let _ =
                        req.respond(tiny_http::Response::from_string(body).with_status_code(200));
                }
            }
        });
        let err = verify_target_state(&cfg, &expected, "Auto").unwrap_err();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(err.to_string().contains("未达到目标"), "{err}");
        handle.join().unwrap();
    }

    #[test]
    fn ensure_groups_handles_noop_chain_and_unnamed_dangling_node() {
        let mut clean = json!({
            "proxies": [node("P1", None)],
            "proxy-groups": [group("Main", &["P1"])],
        });
        let snapshot = clean.clone();
        _ensure_groups(&mut clean);
        assert_eq!(clean, snapshot);

        let mut cascaded = json!({
            "proxies": [
                {"type": "vless", "server": "x.example", "port": 443, "dialer-proxy": "NO_SUCH"},
                node("A", Some("NO_SUCH")),
                node("B", Some("A")),
                node("C", None),
            ],
            "proxy-groups": [
                group("OnlyA", &["A"]),
                group("OnlyB", &["B", "OnlyA"]),
                group("Main", &["OnlyB", "C"]),
            ],
        });
        _ensure_groups(&mut cascaded);
        assert_eq!(proxy_names(&cascaded), vec!["C"]);
        assert_eq!(group_names(&cascaded), vec!["Main"]);
        assert_eq!(cascaded["proxy-groups"][0]["proxies"], json!(["C"]));
    }

    #[test]
    fn verified_nodes_moves_objects_and_validates_shape() {
        let run = Run {
            path: PathBuf::from("data/runs/test"),
        };
        let nodes = verified_nodes(json!([{"name": "n1", "port": 443}]), &run).unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["name"], "n1");
        assert!(verified_nodes(Value::Null, &run).is_err());
        assert!(verified_nodes(json!({}), &run).is_err());
        assert!(verified_nodes(json!(["bad"]), &run).is_err());
    }
}
