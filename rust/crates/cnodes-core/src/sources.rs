//! 免费订阅源下载。源清单格式：名称<TAB>URL，每行一个。
//!
//! 并发下载和流式解压，成功的产物才会出现在候选池读取的目录内。

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek};
use std::path::Path;

use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use serde::Serialize;

use crate::net::{self, CopyError};
use crate::parsing::{decode_utf8_ignore, py_splitlines};
use crate::types::{Config, FetchStats};
use crate::util::{human_bytes, log, write_synced};

#[derive(Debug)]
pub(crate) struct BatchFailure {
    pub failed: usize,
    pub skipped: usize,
    outage: bool,
}

impl BatchFailure {
    pub(crate) fn is_outage(&self) -> bool {
        self.outage
    }

    #[cfg(test)]
    pub(crate) fn for_test(failed: usize, skipped: usize, outage: bool) -> Self {
        Self {
            failed,
            skipped,
            outage,
        }
    }
}
impl std::fmt::Display for BatchFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.failed == 0 {
            return f.write_str("源清单为空或没有可识别的 HTTP(S) 地址");
        }
        if self.outage {
            return write!(f,"多个源的代理与直连均连接失败，疑似网络异常。失败 {}，未尝试 {}，请检查网络及本机代理",self.failed,self.skipped);
        }
        write!(
            f,
            "全部源下载失败（{}），请检查网络/代理与源清单",
            self.failed
        )
    }
}
impl std::error::Error for BatchFailure {}

const OUTAGE_MIN_ROWS: usize = 3;

fn is_outage<T>(rows: &[T], unreachable: impl Fn(&T) -> bool) -> bool {
    rows.len() >= OUTAGE_MIN_ROWS && rows.iter().all(unreachable)
}

/// 兼容缺少结构化字段的历史 `sources.index.json` 记录。
fn legacy_both_unreachable(error: &str) -> bool {
    matches!(
        error,
        "proxy:连接失败 / direct:连接失败" | "direct:连接失败 / proxy:连接失败"
    )
}

/// 兼容缺少 `error_kind` 字段的历史 `sources.index.json` 记录。
fn legacy_fetch_error_kind(error: &str) -> net::FetchErrorKind {
    if error.contains("HTTP 4") || error.contains("HTTP 5") {
        net::FetchErrorKind::Http
    } else if error.contains("超时") {
        net::FetchErrorKind::Timeout
    } else if error.contains("连接失败") {
        net::FetchErrorKind::Connect
    } else if error.contains("gzip") {
        net::FetchErrorKind::Decode
    } else if error.contains("超过") {
        net::FetchErrorKind::Limit
    } else {
        net::FetchErrorKind::Other
    }
}

/// 解析 `sources.index.json` 单行的错误分类，优先使用结构化 `error_kind`，缺失或未知时回退旧文本匹配。
pub(crate) fn index_row_error_kind(row: &serde_json::Value) -> Option<net::FetchErrorKind> {
    if row["error"].is_null() {
        return None;
    }
    if let Some(kind) = row["error_kind"]
        .as_str()
        .and_then(net::FetchErrorKind::parse)
    {
        return Some(kind);
    }
    row["error"].as_str().map(legacy_fetch_error_kind)
}

// 仅双路径一致的连接错误有资格触发保护。HTTP 状态、超时及内容错误均继续。
fn row_both_unreachable(row: &serde_json::Value) -> bool {
    if let Some(flag) = row["both_unreachable"].as_bool() {
        return flag;
    }
    // 新版结构化记录省略 `both_unreachable: false`，存在有效 `error_kind` 时不再回退旧文本匹配。
    if row["error_kind"]
        .as_str()
        .and_then(net::FetchErrorKind::parse)
        .is_some()
    {
        return false;
    }
    row["error"].as_str().is_some_and(legacy_both_unreachable)
}

fn outage_rows(rows: &[serde_json::Value]) -> bool {
    is_outage(rows, row_both_unreachable)
}

/// 读取源清单（使用当前本地日期展开 URL 中的日期占位符）；无法读取时返回空列表。
pub fn load_sources(path: &Path) -> Vec<(String, String)> {
    load_sources_on(path, jiff::ZonedDateTime::now().date())
}

/// 读取源清单，并用给定基准日期 `today` 展开 URL 中的日期占位符；无法读取时返回空列表。
pub fn load_sources_on(path: &Path, today: jiff::civil::Date) -> Vec<(String, String)> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let text = decode_utf8_ignore(&bytes);
    let mut out = Vec::new();
    for raw_line in py_splitlines(&text) {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match split_whitespace_once(line) {
            Some((name, url)) if url.starts_with("http") => {
                out.push((name, expand_source_url(&url, today)));
            }
            _ if line.starts_with("http") => {
                out.push((
                    format!("src{}", out.len() + 1),
                    expand_source_url(line, today),
                ));
            }
            _ => {}
        }
    }
    out
}

/// 展开订阅源 URL 中的动态日期占位符（`{YYYY}`、`{MM}`、`{DD}`、`{YYYYMMDD}` 及 `:-Nd` 偏移）。
///
/// 非法、超范围或未闭合的占位符将原样保留。
pub fn expand_source_url(url: &str, today: jiff::civil::Date) -> String {
    let mut out = String::with_capacity(url.len());
    let mut rest = url;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let next_open = after_open.find('{');
        let close = after_open.find('}');
        match (close, next_open) {
            (Some(c), Some(n)) if n < c => {
                out.push('{');
                out.push_str(&after_open[..n]);
                rest = &after_open[n..];
            }
            (Some(c), _) => {
                let expr = &after_open[..c];
                if let Some(formatted) = format_date_placeholder(expr, today) {
                    out.push_str(&formatted);
                } else {
                    out.push('{');
                    out.push_str(expr);
                    out.push('}');
                }
                rest = &after_open[c + 1..];
            }
            (None, _) => {
                out.push('{');
                rest = after_open;
            }
        }
    }
    out.push_str(rest);
    out
}

fn format_date_placeholder(expr: &str, today: jiff::civil::Date) -> Option<String> {
    let (token, offset_days) = match expr.split_once(":-") {
        Some((token, suffix)) => {
            let days_str = suffix.strip_suffix('d')?;
            if days_str.is_empty() || !days_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let days: u64 = days_str.parse().ok()?;
            if days > 30 {
                return None;
            }
            (token, days)
        }
        None => (expr, 0),
    };
    let target = today
        .checked_sub(jiff::Span::new().days(offset_days as i64))
        .ok()?;
    let fmt = match token {
        "YYYY" => "%Y",
        "MM" => "%m",
        "DD" => "%d",
        "YYYYMMDD" => "%Y%m%d",
        _ => return None,
    };
    Some(target.strftime(fmt).to_string())
}

/// 并发下载全部源到 `outdir`；gzip 内容自动解压。
pub fn fetch_all(
    cfg: &Config,
    sources: &[(String, String)],
    outdir: &Path,
    workers: Option<usize>,
) -> Result<FetchStats> {
    fetch_all_until(cfg, sources, outdir, workers, &|| false)
}

/// 可中断版本的批量订阅源下载。
pub(crate) fn fetch_all_until(
    cfg: &Config,
    sources: &[(String, String)],
    outdir: &Path,
    workers: Option<usize>,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<FetchStats> {
    let clients = net::FetchClients::new(cfg, None);
    fetch_all_with(
        cfg,
        sources,
        outdir,
        workers,
        cancelled,
        |url, directory, limit| clients.fetch_file_until(url, directory, limit, cancelled),
    )
}

/// `fetcher` 返回已下载的原始临时文件与其字节数。
fn fetch_all_with<F>(
    cfg: &Config,
    sources: &[(String, String)],
    outdir: &Path,
    workers: Option<usize>,
    cancelled: &(impl Fn() -> bool + Sync),
    fetcher: F,
) -> Result<FetchStats>
where
    F: Fn(&str, &Path, u64) -> Result<(tempfile::NamedTempFile, u64)> + Sync,
{
    let max_download = net::download_limit(cfg)?;
    let max_decoded = net::size_limit(cfg, "fetch.max_decoded_bytes", 16 * 1024 * 1024)?;
    std::fs::create_dir_all(outdir)
        .with_context(|| format!("创建源目录失败：{}", outdir.display()))?;
    let parent = outdir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = tempfile::Builder::new()
        .prefix(".cnodes-fetch-")
        .tempdir_in(parent)
        .context("创建下载暂存目录失败")?;
    let mut index_name = outdir.file_name().context("源目录缺少名称")?.to_os_string();
    index_name.push(".index.json");
    let filenames = source_filenames(sources);
    let deferred = if cfg.get_bool("fetch.backoff", false) {
        history(cfg)
            .into_iter()
            .filter_map(|(file, h)| {
                let age = h.latest?.elapsed().ok()?;
                (h.streak >= 3 && age.as_secs() < 3600 * (1 << h.streak.saturating_sub(3).min(4)))
                    .then_some(file)
            })
            .collect::<HashSet<_>>()
    } else {
        HashSet::new()
    };
    let skip = filenames.iter().filter(|f| deferred.contains(*f)).count();
    if skip > 0 && skip < sources.len() {
        log(format!("历史失败退避 {skip} 个源"))
    }
    let workers = match workers {
        Some(workers) if workers > 0 => workers,
        _ => cfg.concurrency()?.fetch.workers.max(1),
    };

    let indices: Vec<usize> = (0..sources.len())
        .filter(|&index| skip == sources.len() || !deferred.contains(&filenames[index]))
        .collect();
    let weights = latest_source_weights(cfg);
    let mut order = lpt_schedule_order(indices, &filenames, &weights);
    let worker_count = workers.min(order.len().max(1));

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(worker_count)
        .build()
        .context("创建下载线程池失败")?;
    let fetch_one = |index: usize| -> Option<SourceResult<'_>> {
        if cancelled() {
            return None;
        }
        let (name, url) = &sources[index];
        let file = &filenames[index];
        let start = std::time::Instant::now();
        let mut row = SourceResult {
            elapsed_ms: 0,
            input_index: index + 1,
            name,
            file,
            downloaded_bytes: None,
            written_bytes: None,
            error: None,
            error_kind: None,
            both_unreachable: false,
        };
        let result = fetcher(url, staging.path(), max_download).and_then(|(raw, bytes)| {
            row.downloaded_bytes = Some(bytes);
            store_body(
                raw,
                bytes,
                &outdir.join(file),
                staging.path(),
                max_decoded,
                cancelled,
            )
        });
        match result {
            Ok(bytes) => row.written_bytes = Some(bytes),
            Err(error) => {
                if let Some(typed) = error.downcast_ref::<net::FetchError>() {
                    row.error_kind = Some(typed.kind);
                    row.both_unreachable = typed.both_unreachable;
                } else {
                    row.error_kind = Some(net::FetchErrorKind::Other);
                }
                row.error = Some(format!("{error:#}"));
            }
        }
        row.elapsed_ms = start.elapsed().as_millis() as u64;
        Some(row)
    };
    let batch = |order: &[usize]| {
        let cursor = std::sync::atomic::AtomicUsize::new(0);
        pool.install(|| {
            (0..worker_count)
                .into_par_iter()
                .flat_map_iter(|_| {
                    let mut local = Vec::new();
                    loop {
                        if cancelled() {
                            break;
                        }
                        let Some(&index) =
                            order.get(cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                        else {
                            break;
                        };
                        let Some(row) = fetch_one(index) else {
                            break;
                        };
                        local.push(row);
                    }
                    local
                })
                .collect::<Vec<SourceResult<'_>>>()
        })
    };
    let mut results = Vec::new();
    if cfg.get_bool("fetch.outage_guard", false) && order.len() > worker_count.max(3) + 3 {
        // 首波使用完整并发，跨主机的历史成功源分到首轮与确认轮，无重复下载。
        // 流式门控：任意首波源非双路径不可达即刻放行剩余队列，避免被首波慢源卡成同步屏障。
        let mut hosts = HashSet::new();
        let trusted: Vec<_> = order
            .iter()
            .copied()
            .filter(|&i| {
                weights
                    .get(&filenames[i])
                    .is_some_and(SourceWeight::has_data)
                    && url::Url::parse(&sources[i].1)
                        .ok()
                        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
                        .is_some_and(|h| hosts.insert(h))
            })
            .take(6)
            .collect();
        if trusted.len() == 6 {
            order.retain(|i| !trusted.contains(i));
            let mut first = trusted[..3].to_vec();
            first.extend(order.drain(..worker_count.saturating_sub(3)));
            struct OutageGateState {
                queue: std::collections::VecDeque<usize>,
                confirm: Vec<usize>,
                remaining: Vec<usize>,
                probe_remaining: usize,
                gate_open: bool,
                confirm_phase: bool,
                cooling_down: bool,
                abort: bool,
            }
            let gate = std::sync::Mutex::new(OutageGateState {
                probe_remaining: first.len(),
                queue: first.into_iter().collect(),
                confirm: trusted[3..].to_vec(),
                remaining: std::mem::take(&mut order),
                gate_open: false,
                confirm_phase: false,
                cooling_down: false,
                abort: false,
            });
            let cvar = std::sync::Condvar::new();
            results = pool.install(|| {
                (0..worker_count)
                    .into_par_iter()
                    .flat_map_iter(|_| {
                        let mut local = Vec::new();
                        loop {
                            if cancelled() {
                                cvar.notify_all();
                                break;
                            }
                            let (index, is_probe) = {
                                let mut state = gate.lock().unwrap_or_else(|e| e.into_inner());
                                loop {
                                    if cancelled() || state.abort {
                                        cvar.notify_all();
                                        return local;
                                    }
                                    if let Some(next) = state.queue.pop_front() {
                                        let probe = !state.gate_open;
                                        break (next, probe);
                                    }
                                    if state.gate_open || state.cooling_down {
                                        if state.gate_open {
                                            return local;
                                        }
                                        let (guard, _) = cvar
                                            .wait_timeout(
                                                state,
                                                std::time::Duration::from_millis(25),
                                            )
                                            .unwrap_or_else(|e| e.into_inner());
                                        state = guard;
                                        continue;
                                    }
                                    if state.probe_remaining == 0 {
                                        if !state.confirm_phase {
                                            state.confirm_phase = true;
                                            state.cooling_down = true;
                                            drop(state);
                                            let deadline = std::time::Instant::now()
                                                + std::time::Duration::from_millis(150);
                                            while std::time::Instant::now() < deadline {
                                                if cancelled() {
                                                    cvar.notify_all();
                                                    return local;
                                                }
                                                let left = deadline.saturating_duration_since(
                                                    std::time::Instant::now(),
                                                );
                                                std::thread::sleep(
                                                    left.min(std::time::Duration::from_millis(25)),
                                                );
                                            }
                                            let mut st =
                                                gate.lock().unwrap_or_else(|e| e.into_inner());
                                            st.cooling_down = false;
                                            if cancelled() || st.gate_open {
                                                cvar.notify_all();
                                                state = st;
                                                continue;
                                            }
                                            let confirm = std::mem::take(&mut st.confirm);
                                            st.probe_remaining = confirm.len();
                                            st.queue.extend(confirm);
                                            cvar.notify_all();
                                            state = st;
                                            continue;
                                        }
                                        state.abort = true;
                                        cvar.notify_all();
                                        return local;
                                    }
                                    let (guard, _) = cvar
                                        .wait_timeout(state, std::time::Duration::from_millis(25))
                                        .unwrap_or_else(|e| e.into_inner());
                                    state = guard;
                                }
                            };
                            let Some(row) = fetch_one(index) else {
                                cvar.notify_all();
                                break;
                            };
                            let healthy = !row.both_unreachable;
                            local.push(row);
                            if is_probe {
                                let mut state = gate.lock().unwrap_or_else(|e| e.into_inner());
                                if state.probe_remaining > 0 {
                                    state.probe_remaining -= 1;
                                }
                                if healthy && !state.gate_open {
                                    state.gate_open = true;
                                    let remaining = std::mem::take(&mut state.remaining);
                                    state.queue.extend(remaining);
                                    if !state.confirm_phase {
                                        let confirm = std::mem::take(&mut state.confirm);
                                        state.queue.extend(confirm);
                                    }
                                    cvar.notify_all();
                                } else if state.probe_remaining == 0 && !state.gate_open {
                                    cvar.notify_all();
                                }
                            }
                        }
                        local
                    })
                    .collect::<Vec<SourceResult<'_>>>()
            });
        } else if !order.is_empty() && !cancelled() {
            results.extend(batch(&order));
        }
    } else if !order.is_empty() && !cancelled() {
        results.extend(batch(&order));
    }
    drop(pool);
    if cancelled() {
        bail!("收到停机信号，取消订阅源下载");
    }
    results.sort_unstable_by_key(|row| row.input_index);
    write_synced(
        &parent.join(index_name),
        serde_json::to_vec_pretty(&results)?.as_slice(),
    )
    .context("写入订阅源下载索引失败")?;

    let mut stats = FetchStats::default();
    let outage = is_outage(&results, |r| r.both_unreachable);
    for row in results {
        let name = row.name;
        match row.error {
            Some(error) => {
                stats.fail += 1;
                stats.errors.push(format!("{name}: {error}"));
                log(format!("  FAIL {name:<22} {error}"));
            }
            None => {
                let size = row.written_bytes.unwrap_or(0);
                stats.ok += 1;
                stats.bytes += size;
                log(format!("  OK   {name:<22} {}", human_bytes(size)));
            }
        }
    }
    log(format!(
        "下载完成：成功 {}，失败 {}，共 {}",
        stats.ok,
        stats.fail,
        human_bytes(stats.bytes)
    ));
    if stats.ok == 0 {
        return Err(BatchFailure {
            failed: stats.fail,
            skipped: sources.len() - stats.fail,
            outage,
        }
        .into());
    }
    Ok(stats)
}

#[derive(Serialize)]
struct SourceResult<'a> {
    elapsed_ms: u64,
    input_index: usize,
    name: &'a str,
    file: &'a str,
    downloaded_bytes: Option<u64>,
    written_bytes: Option<u64>,
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_kind: Option<net::FetchErrorKind>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    both_unreachable: bool,
}

fn store_body(
    mut raw: tempfile::NamedTempFile,
    bytes: u64,
    target: &Path,
    staging: &Path,
    limit: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<u64> {
    if cancelled() {
        bail!("已中断");
    }
    let mut signature = [0; 2];
    if bytes >= 2 {
        raw.rewind().context("读取下载临时文件失败")?;
        raw.read_exact(&mut signature)
            .context("读取下载临时文件失败")?;
    }
    let (complete, size) = if signature == [0x1f, 0x8b] {
        raw.rewind().context("读取 gzip 临时文件失败")?;
        let mut decoder = flate2::read::MultiGzDecoder::new(raw.as_file_mut());
        let mut decoded =
            tempfile::NamedTempFile::new_in(staging).context("创建解压临时文件失败")?;
        let size = match net::copy_limited_until_cancel(
            &mut decoder,
            &mut decoded,
            limit,
            None,
            cancelled,
        ) {
            Ok(size) => size,
            Err(CopyError::Limit) => {
                return Err(net::FetchError::new(
                    net::FetchErrorKind::Limit,
                    format!("解压后内容超过 {limit} 字节"),
                )
                .into());
            }
            Err(CopyError::Read(err)) => {
                return Err(net::FetchError::new(
                    net::FetchErrorKind::Decode,
                    format!("gzip 解压失败: {err}"),
                )
                .into());
            }
            Err(CopyError::Write(err)) => return Err(err).context("写入解压临时文件失败"),
            Err(CopyError::Timeout) => {
                return Err(
                    net::FetchError::new(net::FetchErrorKind::Timeout, "gzip 解压超时").into(),
                );
            }
            Err(CopyError::Cancelled) => bail!("已中断"),
        };
        (decoded, size)
    } else {
        if bytes > limit {
            return Err(net::FetchError::new(
                net::FetchErrorKind::Limit,
                format!("订阅内容超过 {limit} 字节"),
            )
            .into());
        }
        (raw, bytes)
    };
    if cancelled() {
        bail!("已中断");
    }
    complete
        .as_file()
        .sync_all()
        .context("刷写订阅源临时文件失败")?;
    complete
        .persist(target)
        .map_err(|err| err.error)
        .context("发布订阅源文件失败")?;
    Ok(size)
}

/// Reserve original names first, then suffix conflicts in manifest order.
fn source_filenames(sources: &[(String, String)]) -> Vec<String> {
    let names: Vec<_> = sources
        .iter()
        .map(|(name, _)| safe_filename(name))
        .collect();
    let mut reserved: HashSet<_> = names.iter().map(|name| name.to_ascii_lowercase()).collect();
    let mut next_suffix = HashMap::new();
    names
        .into_iter()
        .map(|name| {
            let number = next_suffix.entry(name.to_ascii_lowercase()).or_insert(1);
            if *number == 1 {
                *number = 2;
                return name;
            }
            loop {
                let unique = format!("{name}--{number}");
                *number += 1;
                if reserved.insert(unique.to_ascii_lowercase()) {
                    return unique;
                }
            }
        })
        .collect()
}

/// Keep compatible names when possible and account for Windows filename aliases.
fn safe_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut previous_replaced = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
            previous_replaced = false;
        } else if !previous_replaced {
            out.push('_');
            previous_replaced = true;
        }
    }
    out.truncate(60.min(out.len()));
    let name = out.trim_end_matches('.');
    if name.is_empty() {
        return "src".to_string();
    }
    let prefix = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(prefix.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|device| {
            prefix
                .strip_prefix(*device)
                .is_some_and(|suffix| suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit())
        })
    {
        return format!("_{name}");
    }
    name.to_string()
}

/// Python `str.split(None, 1)`：按第一段空白切成至多两段。
fn split_whitespace_once(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    match line.find(char::is_whitespace) {
        Some(index) => {
            let rest = line[index..].trim_start();
            if rest.is_empty() {
                Some((line[..index].to_string(), String::new()))
            } else {
                Some((line[..index].to_string(), rest.to_string()))
            }
        }
        None => Some((line.to_string(), String::new())),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn cfg_with_root(root: &Path) -> Config {
        Config {
            data: crate::config::defaults(),
            source: None,
            root: root.to_path_buf(),
        }
    }

    fn stage_bytes(directory: &Path, bytes: &[u8]) -> Result<(tempfile::NamedTempFile, u64)> {
        let mut raw = tempfile::NamedTempFile::new_in(directory)?;
        raw.write_all(bytes)?;
        Ok((raw, bytes.len() as u64))
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn load_sources_parses_name_url_and_bare_url() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sources.txt");
        std::fs::write(
            &path,
            "# comment\n\nfoo\thttps://example.com/a\nbar   http://example.com/b \nhttps://example.com/c\nbad\nname not-a-url\n",
        )
        .unwrap();
        let got = load_sources(&path);
        assert_eq!(
            got,
            vec![
                ("foo".to_string(), "https://example.com/a".to_string()),
                ("bar".to_string(), "http://example.com/b".to_string()),
                ("src3".to_string(), "https://example.com/c".to_string()),
            ]
        );
    }

    #[test]
    fn fetch_all_injected_gzip_and_failures() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg_with_root(dir.path());
        let sources = vec![
            ("one".to_string(), "http://example.com/1".to_string()),
            (
                "two/../name".to_string(),
                "http://example.com/2".to_string(),
            ),
            ("bad".to_string(), "http://example.com/3".to_string()),
        ];
        let stats = fetch_all_with(
            &cfg,
            &sources,
            &dir.path().join("out"),
            Some(2),
            &|| false,
            |url, staging, _| {
                if url.ends_with('3') {
                    bail!("boom: {url}");
                }
                if url.ends_with('1') {
                    stage_bytes(staging, &gzip(b"hello gzip"))
                } else {
                    stage_bytes(staging, b"plain body")
                }
            },
        )
        .unwrap();
        assert_eq!(stats.ok, 2);
        assert_eq!(stats.fail, 1);
        assert_eq!(stats.bytes, 10 + 10);
        assert_eq!(stats.errors.len(), 1);
        assert!(stats.errors[0].starts_with("bad: "));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("out/one")).unwrap(),
            "hello gzip"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("out/two_.._name")).unwrap(),
            "plain body"
        );
    }

    #[test]
    fn safe_filename_matches_python_rules() {
        assert_eq!(safe_filename("a b/c"), "a_b_c");
        assert_eq!(safe_filename("中文"), "_");
        assert_eq!(safe_filename(""), "src");
        assert_eq!(safe_filename(".hidden-file"), ".hidden-file");
        assert_eq!(safe_filename(&"x".repeat(80)).len(), 60);
        assert_eq!(safe_filename("..."), "src");
        assert_eq!(safe_filename("AUX.txt"), "_AUX.txt");
        assert_eq!(safe_filename("name."), "name");
    }

    #[test]
    fn filenames_that_collide_after_truncation_get_distinct_outputs() {
        let base = "a".repeat(60);
        let files = source_filenames(&[
            (format!("{base}one"), String::new()),
            (format!("{base}two"), String::new()),
        ]);
        assert_eq!(files, [base.clone(), format!("{base}--2")]);
    }

    #[test]
    fn parallel_sources_keep_distinct_files_and_an_index() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("sources");
        let cfg = cfg_with_root(root.path());
        let inputs: Vec<_> = ["Name", "NAME.", "name--2", "n/a", "n?a"]
            .iter()
            .enumerate()
            .map(|(idx, name)| {
                (
                    name.to_string(),
                    format!("http://example.invalid/{idx}?secret=test"),
                )
            })
            .collect();
        let stats = fetch_all_with(
            &cfg,
            &inputs,
            &out,
            Some(4),
            &|| false,
            |url, staging, _| {
                let path = url.split('?').next().unwrap();
                stage_bytes(staging, path.rsplit('/').next().unwrap().as_bytes())
            },
        )
        .unwrap();
        assert_eq!(stats.ok, 5);
        let manifest = std::fs::read_to_string(root.path().join("sources.index.json")).unwrap();
        assert!(!manifest.contains("secret=test"));
        let rows: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        for (index, file) in ["Name", "NAME--3", "name--2", "n_a", "n_a--2"]
            .iter()
            .enumerate()
        {
            assert_eq!(
                std::fs::read_to_string(out.join(file)).unwrap(),
                index.to_string()
            );
            assert_eq!(rows[index]["input_index"], index + 1);
            assert_eq!(rows[index]["file"], *file);
            assert_eq!(rows[index]["written_bytes"], 1);
        }
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 5);
    }

    #[test]
    fn expand_source_url_formats_today_and_day_offsets() {
        let d1 = jiff::civil::date(2026, 12, 17);
        assert_eq!(
            expand_source_url("https://example.com/{YYYY}/{MM}/{DD}/{YYYYMMDD}.yaml", d1),
            "https://example.com/2026/12/17/20261217.yaml"
        );
        let d2 = jiff::civil::date(2026, 1, 1);
        assert_eq!(
            expand_source_url(
                "https://example.com/{YYYY:-1d}/{MM:-1d}/0-{YYYYMMDD:-1d}.yaml",
                d2
            ),
            "https://example.com/2025/12/0-20251231.yaml"
        );
        let d3 = jiff::civil::date(2024, 3, 1);
        assert_eq!(
            expand_source_url("https://example.com/{YYYYMMDD:-1d}.yaml", d3),
            "https://example.com/20240229.yaml"
        );
        assert_eq!(
            expand_source_url(
                "https://example.com/{foo}/{YYYY:-31d}/{YYYY:+1d}/{a{YYYY}}/{YYYY",
                d1
            ),
            "https://example.com/{foo}/{YYYY:-31d}/{YYYY:+1d}/{a2026}/{YYYY"
        );
    }

    #[test]
    fn load_sources_on_expands_templated_urls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sources.txt");
        std::fs::write(
            &path,
            "daily\thttps://example.com/{YYYY}/{MM}/{YYYYMMDD}.yaml\nhttps://example.com/{YYYYMMDD:-1d}.txt\n",
        )
        .unwrap();
        let today = jiff::civil::date(2026, 12, 17);
        let got = load_sources_on(&path, today);
        assert_eq!(
            got,
            vec![
                (
                    "daily".to_string(),
                    "https://example.com/2026/12/20261217.yaml".to_string()
                ),
                (
                    "src2".to_string(),
                    "https://example.com/20261216.txt".to_string()
                ),
            ]
        );
    }

    #[test]
    fn decoded_limit_and_gzip_errors_leave_no_partial_output() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("sources");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("over"), "previous").unwrap();
        let mut cfg = cfg_with_root(root.path());
        cfg.data["fetch"]["max_decoded_bytes"] = 8.into();
        let names = ["exact", "over", "plain", "broken"];
        let inputs: Vec<_> = names
            .iter()
            .map(|name| (name.to_string(), name.to_string()))
            .collect();
        let stats = fetch_all_with(
            &cfg,
            &inputs,
            &out,
            Some(4),
            &|| false,
            |url, staging, _| {
                let bytes = match url {
                    "exact" => [gzip(b"abcd"), gzip(b"efgh")].concat(),
                    "over" => [gzip(b"abcdefgh"), gzip(b"i")].concat(),
                    "plain" => b"abcdefghi".to_vec(),
                    _ => {
                        let mut broken = gzip(b"abc");
                        broken.pop();
                        broken
                    }
                };
                stage_bytes(staging, &bytes)
            },
        )
        .unwrap();
        assert_eq!((stats.ok, stats.fail, stats.bytes), (1, 3, 8));
        assert!(stats
            .errors
            .iter()
            .any(|error| error.contains("解压后内容超过 8 字节")));
        assert!(stats
            .errors
            .iter()
            .any(|error| error.contains("订阅内容超过 8 字节")));
        assert!(stats
            .errors
            .iter()
            .any(|error| error.contains("gzip 解压失败")));
        assert_eq!(std::fs::read(out.join("exact")).unwrap(), b"abcdefgh");
        assert_eq!(std::fs::read(out.join("over")).unwrap(), b"previous");
        assert_eq!(std::fs::read_dir(out).unwrap().count(), 2);
    }

    #[test]
    fn fetch_all_stops_early_when_cancelled() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("sources");
        let cfg = cfg_with_root(root.path());
        let inputs: Vec<_> = (0..4)
            .map(|i| (format!("s{i}"), format!("http://example.invalid/{i}")))
            .collect();
        let cancelled = AtomicBool::new(false);
        let calls = AtomicUsize::new(0);
        let err = fetch_all_with(
            &cfg,
            &inputs,
            &out,
            Some(1),
            &|| cancelled.load(Ordering::SeqCst),
            |_, staging, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                cancelled.store(true, Ordering::SeqCst);
                stage_bytes(staging, b"ok")
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("取消"), "{err}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(!root.path().join("sources.index.json").exists());
    }

    #[test]
    fn store_body_cancels_gzip_decompression_without_persisting() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = tempfile::tempdir().unwrap();
        let staging = root.path().join("staging");
        let out = root.path().join("sources");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let gz = gzip(&vec![b'x'; 64 * 1024]);
        let (raw, bytes) = stage_bytes(&staging, &gz).unwrap();
        let checks = AtomicUsize::new(0);
        let target = out.join("big");
        // 前几次检查放行，进入解压循环后触发取消。
        let err = store_body(raw, bytes, &target, &staging, 1024 * 1024, &|| {
            checks.fetch_add(1, Ordering::SeqCst) >= 2
        })
        .unwrap_err();
        assert!(err.to_string().contains("已中断"), "{err}");
        assert!(!target.exists());
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SourceWeight {
    bytes: u64,
    elapsed_ms: u64,
}

impl SourceWeight {
    fn has_data(&self) -> bool {
        self.bytes > 0
    }

    fn schedule_key(self) -> (u64, u64, u64) {
        (self.elapsed_ms / 1000, self.bytes, self.elapsed_ms)
    }
}

/// 读取最近一次存在 `sources.index.json` 的运行，提取各源字节数与耗时用于大源优先排程。
fn latest_source_weights(cfg: &Config) -> HashMap<String, SourceWeight> {
    use serde_json::Value;

    let mut weights = HashMap::new();
    for run in crate::state::list_runs(cfg).into_iter().take(20) {
        let Ok(Value::Array(rows)) =
            crate::util::read_json(&run.file("sources.index.json"), Value::Null)
        else {
            continue;
        };
        if rows.is_empty() || outage_rows(&rows) {
            continue;
        }
        for row in rows {
            let Some(file) = row["file"].as_str() else {
                continue;
            };
            let bytes = row["written_bytes"]
                .as_u64()
                .or_else(|| row["downloaded_bytes"].as_u64())
                .unwrap_or(0);
            let elapsed_ms = row["elapsed_ms"].as_u64().unwrap_or(0);
            if row["error"].is_null() {
                weights
                    .entry(file.to_string())
                    .or_insert(SourceWeight { bytes, elapsed_ms });
            }
        }
        if !weights.is_empty() {
            break;
        }
    }
    weights
}

/// 按历史大小与耗时降序排程（LPT），同权重按原清单下标升序保持确定性。
fn lpt_schedule_order(
    mut indices: Vec<usize>,
    filenames: &[String],
    weights: &HashMap<String, SourceWeight>,
) -> Vec<usize> {
    indices.sort_by(|&a, &b| {
        let wa = weights.get(&filenames[a]).copied().unwrap_or_default();
        let wb = weights.get(&filenames[b]).copied().unwrap_or_default();
        // 优先调度历史慢源。同一耗时档保留大文件优先和稳定的下标顺序。
        wb.schedule_key()
            .cmp(&wa.schedule_key())
            .then_with(|| a.cmp(&b))
    });
    indices
}

#[derive(Default)]
struct Health {
    attempts: usize,
    failures: usize,
    streak: usize,
    latest: Option<std::time::SystemTime>,
    ms: u64,
    timed: usize,
    passed: usize,
    verified: usize,
}
fn history(cfg: &Config) -> HashMap<String, Health> {
    use serde_json::Value;
    let mut stats = HashMap::<String, Health>::new();
    for run in crate::state::list_runs(cfg).into_iter().take(20) {
        let path = run.file("sources.index.json");
        let Ok(Value::Array(rows)) = crate::util::read_json(&path, Value::Null) else {
            continue;
        };
        if outage_rows(&rows) {
            continue;
        }
        let at = path.metadata().and_then(|m| m.modified()).ok();
        for row in rows {
            let Some(file) = row["file"].as_str() else {
                continue;
            };
            let entry = stats.entry(file.to_string()).or_default();
            if entry.attempts == 0 {
                entry.latest = at
            }
            if !row["error"].is_null() {
                entry.failures += 1;
                if entry.attempts == entry.streak {
                    entry.streak += 1
                }
            }
            if let Some(ms) = row["elapsed_ms"].as_u64() {
                entry.ms = entry.ms.saturating_add(ms);
                entry.timed += 1
            }
            entry.attempts += 1;
        }
        if let Ok(Value::Array(nodes)) =
            crate::util::read_json(&run.file("verified.json"), Value::Null)
        {
            for n in nodes {
                if let Some(h) = n["_src"]
                    .as_str()
                    .map(|key| key.strip_prefix("src:").unwrap_or(key))
                    .and_then(|key| stats.get_mut(key))
                {
                    h.verified += 1;
                    h.passed += usize::from(n["_https_ok"] == true)
                }
            }
        }
    }
    stats
}
pub fn report(cfg: &Config, detailed: bool) {
    let mut rows: Vec<_> = history(cfg).into_iter().collect();
    rows.sort_by(|a, b| b.1.streak.cmp(&a.1.streak).then(a.0.cmp(&b.0)));
    log(format!(
        "近 20 次运行 {} 个源，连续失败至少 3 次 {}",
        rows.len(),
        rows.iter().filter(|(_, s)| s.streak >= 3).count()
    ));
    for (name, h) in rows {
        if detailed || h.streak > 0 {
            log(format!(
                "{} 成功 {}/{} 连败 {} 平均耗时 {} HTTPS {}/{}",
                name,
                h.attempts - h.failures,
                h.attempts,
                h.streak,
                h.ms.checked_div(h.timed as u64)
                    .map(|v| format!("{v}ms"))
                    .unwrap_or_else(|| "未记录".to_string()),
                h.passed,
                h.verified
            ))
        }
    }
}

#[cfg(test)]
mod scheduling_tests {
    use super::*;
    #[test]
    fn guard_requires_independent_hosts_and_double_confirmation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut cfg = Config::new(crate::config::defaults(), None, temp.path().into());
        cfg.data["fetch"]["outage_guard"] = true.into();
        let prev = crate::state::new_run(&cfg, Some("prev"))?;
        let rows: Vec<_> = (0..14)
            .map(|i| serde_json::json!({"file":format!("s{i}"),"written_bytes":100}))
            .collect();
        crate::util::write_json(&prev.file("sources.index.json"), &rows)?;
        for (single, recover, count) in [(false, false, 6), (true, false, 14), (false, true, 14)] {
            let run = crate::state::new_run(&cfg, None)?;
            let items: Vec<_> = (0..14)
                .map(|i| {
                    (
                        format!("s{i}"),
                        format!("https://h{}.invalid/{i}", if single { 0 } else { i }),
                    )
                })
                .collect();
            let result = fetch_all_with(
                &cfg,
                &items,
                &run.file("sources"),
                Some(3),
                &|| false,
                |url, dir, _| {
                    if recover && url.ends_with("/4") {
                        return Ok((tempfile::NamedTempFile::new_in(dir)?, 0));
                    }
                    Err(net::FetchError::new(
                        net::FetchErrorKind::Connect,
                        "proxy:连接失败 / direct:连接失败",
                    )
                    .with_both_unreachable()
                    .into())
                },
            );
            if recover {
                assert_eq!(result?.fail, 13);
            } else {
                let err = result.unwrap_err();
                let failure = err.downcast_ref::<BatchFailure>().unwrap();
                assert_eq!((failure.failed, failure.skipped), (count, 14 - count));
                assert!(history(&cfg).values().all(|h| h.streak == 0));
            }
            let rows: Vec<serde_json::Value> =
                serde_json::from_slice(&std::fs::read(run.file("sources.index.json"))?)?;
            assert_eq!(rows.len(), count);
            assert!(rows
                .iter()
                .enumerate()
                .all(|(i, r)| r["input_index"] == i + 1));
        }
        Ok(())
    }

    #[test]
    fn duration_bucket_precedes_file_size() {
        let names = ["large".into(), "slow".into(), "fast".into()];
        let weights = HashMap::from([
            (
                "large".into(),
                SourceWeight {
                    bytes: 5000,
                    elapsed_ms: 300,
                },
            ),
            (
                "slow".into(),
                SourceWeight {
                    bytes: 50,
                    elapsed_ms: 4300,
                },
            ),
            (
                "fast".into(),
                SourceWeight {
                    bytes: 70,
                    elapsed_ms: 40,
                },
            ),
        ]);
        assert_eq!(
            lpt_schedule_order(vec![0, 1, 2], &names, &weights),
            [1, 0, 2]
        );
    }
    #[test]
    fn backoff_preserves_source_indexes_and_recovers() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut cfg = Config::new(crate::config::defaults(), None, temp.path().to_owned());
        cfg.data["fetch"]["backoff"] = true.into();
        let items = vec![
            ("bad".to_owned(), "a".to_owned()),
            ("good".to_owned(), "b".to_owned()),
        ];
        for i in 0..4 {
            let run = crate::state::new_run(&cfg, None)?;
            let stats = fetch_all_with(
                &cfg,
                &items,
                &run.file("sources"),
                None,
                &|| false,
                |url, dir, _| {
                    if url == "a" {
                        bail!("offline")
                    }
                    Ok((tempfile::NamedTempFile::new_in(dir)?, 0))
                },
            )?;
            assert_eq!(stats.ok, 1);
            assert_eq!(stats.fail, usize::from(i < 3));
            let rows: serde_json::Value =
                serde_json::from_slice(&std::fs::read(run.file("sources.index.json"))?)?;
            assert_eq!(rows.as_array().unwrap().last().unwrap()["input_index"], 2);
        }
        Ok(())
    }

    #[test]
    fn history_strips_src_prefix_when_counting_verified_nodes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cfg = Config::new(crate::config::defaults(), None, temp.path().to_owned());
        let run = crate::state::new_run(&cfg, Some("hist-run"))?;
        crate::util::write_json(
            &run.file("sources.index.json"),
            &serde_json::json!([
                {"file": "peasoft", "ok": true, "elapsed_ms": 120}
            ]),
        )?;
        crate::util::write_json(
            &run.file("verified.json"),
            &serde_json::json!([
                {"_src": "src:peasoft", "_https_ok": true},
                {"_src": "src:peasoft", "_https_ok": false},
                {"_src": "peasoft", "_https_ok": true}
            ]),
        )?;
        let stats = history(&cfg);
        let entry = stats.get("peasoft").expect("should have peasoft stats");
        assert_eq!(entry.verified, 3);
        assert_eq!(entry.passed, 2);
        Ok(())
    }

    #[test]
    fn lpt_order_schedules_largest_sources_first_and_preserves_manifest_index() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cfg = Config::new(crate::config::defaults(), None, temp.path().to_owned());
        let prev = crate::state::new_run(&cfg, Some("prev-run"))?;
        crate::util::write_json(
            &prev.file("sources.index.json"),
            &serde_json::json!([
                {"file": "small", "written_bytes": 100, "elapsed_ms": 50},
                {"file": "medium", "written_bytes": 2000, "elapsed_ms": 100},
                {"file": "huge", "written_bytes": 500000, "elapsed_ms": 900},
                {"file": "tied", "written_bytes": 2000, "elapsed_ms": 100}
            ]),
        )?;
        let items = vec![
            ("small".to_owned(), "u1".to_owned()),
            ("medium".to_owned(), "u2".to_owned()),
            ("huge".to_owned(), "u3".to_owned()),
            ("tied".to_owned(), "u4".to_owned()),
            ("fresh".to_owned(), "u5".to_owned()),
        ];
        let seen = std::sync::Mutex::new(Vec::new());
        let run = crate::state::new_run(&cfg, Some("next-run"))?;
        let stats = fetch_all_with(
            &cfg,
            &items,
            &run.file("sources"),
            Some(1),
            &|| false,
            |url, dir, _| {
                seen.lock().unwrap().push(url.to_string());
                Ok((tempfile::NamedTempFile::new_in(dir)?, 0))
            },
        )?;
        assert_eq!(stats.ok, 5);
        // 单线程下严格按 LPT 派发：huge -> medium -> tied（同权重按原下标）-> small -> fresh
        assert_eq!(*seen.lock().unwrap(), vec!["u3", "u2", "u4", "u1", "u5"]);
        // 落盘索引与 input_index 必须严格恢复原始清单顺序 1..=5。
        let rows: serde_json::Value =
            serde_json::from_slice(&std::fs::read(run.file("sources.index.json"))?)?;
        let rows = rows.as_array().unwrap();
        let names: Vec<&str> = rows.iter().map(|r| r["name"].as_str().unwrap()).collect();
        let indexes: Vec<u64> = rows
            .iter()
            .map(|r| r["input_index"].as_u64().unwrap())
            .collect();
        assert_eq!(names, vec!["small", "medium", "huge", "tied", "fresh"]);
        assert_eq!(indexes, vec![1, 2, 3, 4, 5]);
        Ok(())
    }

    #[test]
    fn index_row_helpers_distinguish_structured_and_legacy_rows() {
        let structured_true = serde_json::json!({
            "error": "custom text",
            "error_kind": "connect",
            "both_unreachable": true
        });
        assert_eq!(
            index_row_error_kind(&structured_true),
            Some(net::FetchErrorKind::Connect)
        );
        assert!(row_both_unreachable(&structured_true));

        // 新版结构化记录省略了 both_unreachable: false，即使文案恰好匹配旧字符串也不应误判。
        let structured_omitted_false = serde_json::json!({
            "error": "proxy:连接失败 / direct:连接失败",
            "error_kind": "connect"
        });
        assert_eq!(
            index_row_error_kind(&structured_omitted_false),
            Some(net::FetchErrorKind::Connect)
        );
        assert!(!row_both_unreachable(&structured_omitted_false));

        // 未知 error_kind 时回退旧文本兼容路径。
        let unknown_kind = serde_json::json!({
            "error": "proxy:连接失败 / direct:连接失败",
            "error_kind": "unknown_value"
        });
        assert_eq!(
            index_row_error_kind(&unknown_kind),
            Some(net::FetchErrorKind::Connect)
        );
        assert!(row_both_unreachable(&unknown_kind));

        // 缺少 error_kind 的历史记录回退旧文本匹配。
        let legacy_outage = serde_json::json!({
            "error": "direct:连接失败 / proxy:连接失败"
        });
        assert_eq!(
            index_row_error_kind(&legacy_outage),
            Some(net::FetchErrorKind::Connect)
        );
        assert!(row_both_unreachable(&legacy_outage));

        let ok_row = serde_json::json!({"error": null});
        assert_eq!(index_row_error_kind(&ok_row), None);
        assert!(!row_both_unreachable(&ok_row));
    }

    #[test]
    fn outage_guard_streams_remaining_sources_without_waiting_for_slow_first_wave() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut cfg = Config::new(crate::config::defaults(), None, temp.path().into());
        cfg.data["fetch"]["outage_guard"] = true.into();
        let prev = crate::state::new_run(&cfg, Some("prev"))?;
        let rows: Vec<_> = (0..12)
            .map(|i| {
                serde_json::json!({
                    "file": format!("s{i}"),
                    "written_bytes": 100,
                    "elapsed_ms": if i == 0 { 900 } else { 100 }
                })
            })
            .collect();
        crate::util::write_json(&prev.file("sources.index.json"), &rows)?;
        let run = crate::state::new_run(&cfg, None)?;
        let items: Vec<_> = (0..12)
            .map(|i| (format!("s{i}"), format!("https://h{i}.invalid/{i}")))
            .collect();

        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(release_rx);
        let remaining_started = std::sync::atomic::AtomicBool::new(false);
        let slow_waited = std::sync::atomic::AtomicBool::new(false);

        let stats = fetch_all_with(
            &cfg,
            &items,
            &run.file("sources"),
            Some(4),
            &|| false,
            |url, dir, _| {
                if url.ends_with("/0") {
                    slow_waited.store(true, std::sync::atomic::Ordering::SeqCst);
                    // 等待某个剩余源启动后才放行慢源；若仍是全波同步屏障则会超时失败。
                    let _ = release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(3));
                    assert!(
                        remaining_started.load(std::sync::atomic::Ordering::SeqCst),
                        "剩余源应在慢源返回前即已启动下载"
                    );
                } else if url.ends_with("/11") || url.ends_with("/10") || url.ends_with("/9") {
                    remaining_started.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = release_tx.send(());
                }
                Ok((tempfile::NamedTempFile::new_in(dir)?, 0))
            },
        )?;
        assert!(slow_waited.load(std::sync::atomic::Ordering::SeqCst));
        assert!(remaining_started.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(stats.ok, 12);
        assert_eq!(stats.fail, 0);
        Ok(())
    }
}
