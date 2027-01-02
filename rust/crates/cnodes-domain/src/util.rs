//! 通用小工具：日志、JSON/YAML 读写、时间戳、节点键。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::{Map, Value};

use crate::types::Node;

#[derive(Default, Clone)]
pub struct LogTarget(Option<Arc<Mutex<LogWriter>>>);
struct LogWriter {
    path: PathBuf,
    file: Option<std::fs::File>,
    bytes: u64,
    limit: Option<u64>,
}
impl LogWriter {
    fn append(&mut self, line: &str) -> std::io::Result<()> {
        if self
            .limit
            .is_some_and(|limit| self.bytes > 0 && self.bytes + line.len() as u64 > limit)
        {
            self.file.take();
            let backup = self.path.with_extension("log.1");
            match std::fs::remove_file(&backup) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
            std::fs::rename(&self.path, &backup)?;
            self.bytes = 0;
        }
        if self.file.is_none() {
            self.file = Some(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)?,
            );
        }
        self.file.as_mut().unwrap().write_all(line.as_bytes())?;
        self.bytes += line.len() as u64;
        Ok(())
    }
}
static LOG_FILE: Mutex<LogTarget> = Mutex::new(LogTarget(None));
pub fn log_target() -> LogTarget {
    LOG_FILE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
pub fn set_target(target: LogTarget) {
    *LOG_FILE.lock().unwrap_or_else(|e| e.into_inner()) = target;
}
pub fn set_log(path: Option<&Path>) {
    let writer = path.map(|p| {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        Arc::new(Mutex::new(LogWriter {
            path: p.into(),
            file: None,
            bytes: p.metadata().map(|m| m.len()).unwrap_or(0),
            limit: (p.file_name() == Some(std::ffi::OsStr::new("daemon.log")))
                .then_some(5 * 1024 * 1024),
        }))
    });
    set_target(LogTarget(writer));
}
static LOG_TO_STDERR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn logs_to_stderr() {
    LOG_TO_STDERR.store(true, std::sync::atomic::Ordering::Relaxed);
}
impl LogTarget {
    pub fn log(&self, msg: impl AsRef<str>) {
        let line = format!(
            "[{}] {}\n",
            jiff::ZonedDateTime::now().strftime("%H:%M:%S"),
            msg.as_ref()
        );
        if LOG_TO_STDERR.load(std::sync::atomic::Ordering::Relaxed) {
            eprint!("{line}");
        } else {
            print!("{line}");
        }
        if let Some(writer) = &self.0 {
            let mut writer = writer.lock().unwrap_or_else(|e| e.into_inner());
            if writer.append(&line).is_err() {
                writer.file = None;
            }
        }
    }
}
pub fn log(msg: impl AsRef<str>) {
    log_target().log(msg)
}

#[test]
fn log_rotates_during_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daemon.log");
    let mut w = LogWriter {
        path: path.clone(),
        file: None,
        bytes: 0,
        limit: Some(4),
    };
    w.append("1234").unwrap();
    std::fs::write(path.with_extension("log.1"), b"old").unwrap();
    w.append("5").unwrap();
    assert_eq!(
        std::fs::read(path.with_extension("log.1")).unwrap(),
        b"1234"
    );
    assert_eq!(std::fs::read(path).unwrap(), b"5");
}

/// 以纯 RFC 3339 本地偏移格式序列化 `ZonedDateTime`（不含 `[Asia/Shanghai]` 等时区注释），
/// 确保与历史 `summary.json` / `daemon-status.json` 格式兼容。
pub fn rfc3339_local(zdt: &jiff::ZonedDateTime) -> String {
    jiff::fmt::temporal::DateTimePrinter::new()
        .timestamp_with_offset_to_string(&zdt.timestamp(), zdt.offset())
}

pub fn now_rfc3339() -> String {
    rfc3339_local(&jiff::ZonedDateTime::now())
}

pub fn now_tag() -> String {
    jiff::ZonedDateTime::now()
        .strftime("%Y%m%d-%H%M")
        .to_string()
}

pub fn stamp() -> String {
    jiff::ZonedDateTime::now()
        .strftime("%Y%m%d-%H%M%S")
        .to_string()
}

pub fn today() -> String {
    jiff::ZonedDateTime::now().strftime("%Y%m%d").to_string()
}

/// 生成密码学安全的小写十六进制随机令牌（`num_bytes` 字节 → `2 * num_bytes` 字符）。
pub fn random_hex_token(num_bytes: usize) -> Result<String> {
    use ring::rand::{SecureRandom, SystemRandom};

    let mut bytes = vec![0u8; num_bytes];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("系统随机数生成器不可用"))?;
    let mut out = String::with_capacity(num_bytes * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// 读取 JSON；文件不存在时返回 `default`，解析失败时报错（与 Python 一致）。
pub fn read_json(path: &Path, default: Value) -> Result<Value> {
    if !path.exists() {
        return Ok(default);
    }
    let bytes = std::fs::read(path)?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// 原子写入 JSON（先写 `.tmp` 再替换）。
/// 以 Python 文本模式（`open(..., "w", encoding="utf-8")`）的换行语义写文件。
///
/// Python 的 `Path.write_text` / `open("w")` 在 Windows 上会把每个 `\n` 翻译成
/// `os.linesep`（`\r\n`）。手机端产物要与 Python 逐字节一致，必须复现这一行为；
/// 在非 Windows 平台等价于直接写 `\n`（Python 同样如此）。
pub fn write_text(path: &Path, text: &str) -> std::io::Result<()> {
    let translated = if cfg!(windows) {
        text.replace('\n', "\r\n")
    } else {
        text.to_string()
    };
    std::fs::write(path, translated)
}

// On Windows a short-lived reader without FILE_SHARE_DELETE can block replacement.
// Retry only the atomic rename, never truncate the destination or repeat a side effect.
fn persist_sibling(mut staged: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    let mut delays = [10, 25, 50, 100, 200].into_iter();
    loop {
        match staged.persist(path) {
            Ok(_) => return Ok(()),
            Err(error) => {
                if cfg!(windows) && matches!(error.error.raw_os_error(), Some(5 | 32 | 33)) {
                    if let Some(ms) = delays.next() {
                        staged = error.file;
                        std::thread::sleep(std::time::Duration::from_millis(ms));
                        continue;
                    }
                }
                return Err(error.error)
                    .with_context(|| format!("原子替换失败：{}", path.display()));
            }
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn json_replacement_waits_for_transient_reader() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("summary.json");
    std::fs::write(&dest, "0").unwrap();
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&dest)
        .unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(45));
        drop(reader)
    });
    write_json(&dest, &1).unwrap();
    release.join().unwrap();
    assert_eq!(std::fs::read_to_string(dest).unwrap(), "1");
}

pub fn write_json(path: &Path, obj: &impl serde::Serialize) -> Result<PathBuf> {
    use std::io::{BufWriter, Write};

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = BufWriter::new(temporary.as_file_mut());
        serde_json::to_writer_pretty(&mut writer, obj)?;
        writer.flush()?;
    }
    persist_sibling(temporary, path)?;
    Ok(path.to_path_buf())
}

/// Write recovery data to a unique sibling file and flush it before replacing the target.
pub fn write_synced(path: &Path, mut contents: impl std::io::Read) -> Result<()> {
    let parent = path.parent().context("写入目标缺少父目录")?;
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    std::io::copy(&mut contents, &mut temporary)?;
    temporary.as_file().sync_all()?;
    persist_sibling(temporary, path)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

/// 读取 YAML 并转换成 JSON 值。
pub fn load_yaml(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path)?;
    let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text)?;
    yaml_to_json(value)
}

/// 原子写入 YAML（使用唯一同目录临时文件 + Windows 替换重试）。
pub fn dump_yaml(path: &Path, obj: &Value) -> Result<PathBuf> {
    use std::io::Write;

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(yaml_text(obj)?.as_bytes())?;
    temporary.flush()?;
    persist_sibling(temporary, path)?;
    Ok(path.to_path_buf())
}

/// YAML 文本（保留键顺序、UTF-8）。
///
/// serde_yaml_ng 按 YAML 1.2 决定标量引号：字符串 `off`/`yes`/`1_000` 会被写成
/// 裸标量，而 YAML 1.1 解析器（此前的 PyYAML、部分下游工具）会把它们解析成
/// 布尔/数字。订阅会被反复读回；若 `find-process-mode: off` 被读成 `false`，
/// mihomo 会直接报 `invalid find process mode`。因此这里对**字符串**节点复现
/// PyYAML 的引号规则：
///
/// 1. 先把会歧义的字符串换成唯一占位符（布尔/数字等非字符串标量不受影响）；
/// 2. 序列化后再把占位符替换成单引号标量。
pub fn yaml_text(obj: &Value) -> Result<String> {
    if !has_yaml11_ambiguous(obj) {
        return Ok(serde_yaml_ng::to_string(obj)?);
    }
    let mut prepared = obj.clone();
    let nonce = format!(
        "cnodesq{}{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let mut quotes: Vec<(String, String)> = Vec::new();
    quote_ambiguous_strings(&mut prepared, &nonce, &mut quotes);

    let text = serde_yaml_ng::to_string(&prepared)?;
    if quotes.is_empty() {
        return Ok(text);
    }
    restore_quotes(&text, &nonce, quotes)
}

/// 只读零分配检查 JSON 树中是否存在 YAML 1.1 会误解析的字符串值或键。
fn has_yaml11_ambiguous(value: &Value) -> bool {
    match value {
        Value::String(text) => yaml11_ambiguous(text),
        Value::Array(items) => items.iter().any(has_yaml11_ambiguous),
        Value::Object(map) => map
            .iter()
            .any(|(key, item)| yaml11_ambiguous(key) || has_yaml11_ambiguous(item)),
        _ => false,
    }
}

fn restore_quotes(text: &str, nonce: &str, mut quotes: Vec<(String, String)>) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut tail = text;
    let mut count = 0;
    while let Some(pos) = tail.find(nonce) {
        out.push_str(&tail[..pos]);
        tail = &tail[pos..];
        let index = tail
            .get(nonce.len() + 1..nonce.len() + 17)
            .and_then(|s| usize::from_str_radix(s, 16).ok())
            .context("YAML 引号占位符格式错误")?;
        let (token, quoted) = quotes.get_mut(index).context("YAML 引号占位符越界")?;
        if quoted.is_empty() || !tail.starts_with(token.as_str()) {
            bail!("YAML 引号占位符冲突");
        }
        out.push_str(quoted);
        quoted.clear();
        count += 1;
        tail = &tail[token.len()..];
    }
    if count != quotes.len() {
        bail!("YAML 引号占位符缺失");
    }
    out.push_str(tail);
    Ok(out)
}

/// 递归把 YAML 1.1 会解析成非字符串的字符串值/键替换成占位符。
fn quote_ambiguous_strings(value: &mut Value, nonce: &str, quotes: &mut Vec<(String, String)>) {
    match value {
        Value::String(text) => {
            if yaml11_ambiguous(text) {
                *text = push_quote(nonce, quotes, text);
            }
        }
        Value::Array(items) => {
            for item in items {
                quote_ambiguous_strings(item, nonce, quotes);
            }
        }
        Value::Object(map) => {
            if map.keys().any(|k| yaml11_ambiguous(k)) {
                let old = std::mem::take(map);
                for (key, mut item) in old {
                    quote_ambiguous_strings(&mut item, nonce, quotes);
                    let key = if yaml11_ambiguous(&key) {
                        push_quote(nonce, quotes, &key)
                    } else {
                        key
                    };
                    map.insert(key, item);
                }
            } else {
                for item in map.values_mut() {
                    quote_ambiguous_strings(item, nonce, quotes);
                }
            }
        }
        _ => {}
    }
}

/// 登记一处替换，返回占位符文本。
///
/// 索引补零到固定宽度：令牌之间互不为前缀，避免回填阶段 `_1` 误匹配
/// `_10`/`_11` 等造成的"占位符冲突"误报（回填要求每个令牌恰好出现一次）。
fn push_quote(nonce: &str, quotes: &mut Vec<(String, String)>, text: &str) -> String {
    let token = format!("{nonce}_{:016x}", quotes.len());
    quotes.push((token.clone(), format!("'{}'", text.replace('\'', "''"))));
    token
}

/// 字符串若会被 PyYAML（YAML 1.1）解析成布尔/数字/日期/空值，返回 true。
fn yaml11_ambiguous(text: &str) -> bool {
    static INT_RE: OnceLock<Regex> = OnceLock::new();
    static FLOAT_RE: OnceLock<Regex> = OnceLock::new();
    static DATE_RE: OnceLock<Regex> = OnceLock::new();

    if text.chars().any(char::is_control) {
        return false;
    }
    match text.len() {
        0 => return true,
        1 if matches!(text.as_bytes()[0], b'y' | b'Y' | b'n' | b'N' | b'~') => return true,
        2 if text.eq_ignore_ascii_case("no") || text.eq_ignore_ascii_case("on") => return true,
        3 if text.eq_ignore_ascii_case("yes") || text.eq_ignore_ascii_case("off") => return true,
        4 if text.eq_ignore_ascii_case("true")
            || text.eq_ignore_ascii_case("null")
            || text.eq_ignore_ascii_case(".inf")
            || text.eq_ignore_ascii_case(".nan") =>
        {
            return true;
        }
        5 if text.eq_ignore_ascii_case("false")
            || text.eq_ignore_ascii_case("+.inf")
            || text.eq_ignore_ascii_case("-.inf") =>
        {
            return true;
        }
        _ => {}
    }
    if !matches!(
        text.as_bytes().first(),
        Some(b'0'..=b'9' | b'+' | b'-' | b'.')
    ) {
        return false;
    }
    let int_re = INT_RE.get_or_init(|| {
        Regex::new(
            r"^[-+]?(0b[01_]+|0[0-7_]+|0x[0-9a-fA-F_]+|0|[1-9][0-9_]*|[1-9][0-9_]*(:[0-5]?[0-9])+)$",
        )
        .expect("内置整数正则必须合法")
    });
    let float_re = FLOAT_RE.get_or_init(|| {
        Regex::new(
            r"^[-+]?((\.[0-9]+|[0-9][0-9_]*\.[0-9_]*)([eE][-+]?[0-9]+)?|[0-9][0-9_]*(:[0-5]?[0-9])+\.[0-9_]*)$",
        )
        .expect("内置浮点正则必须合法")
    });
    // PyYAML 的时间戳：2001-12-15 或 2001-12-15 2:59:43.10 -5（排除控制字符）。
    let date_re = DATE_RE.get_or_init(|| {
        Regex::new(
            r"^[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}(([Tt]|[ \t]+)[0-9]{1,2}:[0-9]{2}:[0-9]{2}[0-9.:+\-TtZz \t]*)?$",
        )
        .expect("内置日期正则必须合法")
    });
    int_re.is_match(text) || float_re.is_match(text) || date_re.is_match(text)
}

fn yaml_to_json(value: serde_yaml_ng::Value) -> Result<Value> {
    use serde_yaml_ng::Value as Y;
    Ok(match value {
        Y::Null => Value::Null,
        Y::Bool(b) => Value::Bool(b),
        Y::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::from(i)
            } else if let Some(u) = n.as_u64() {
                Value::from(u)
            } else if let Some(f) = n.as_f64() {
                Value::from(f)
            } else {
                Value::Null
            }
        }
        Y::String(s) => Value::String(s),
        Y::Sequence(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(yaml_to_json(item)?);
            }
            Value::Array(out)
        }
        Y::Mapping(mapping) => {
            let mut out: Map<String, Value> = Map::new();
            for (key, item) in mapping {
                let key = match key {
                    Y::String(s) => s,
                    Y::Number(n) => n.to_string(),
                    Y::Bool(b) => b.to_string(),
                    Y::Null => "null".to_string(),
                    other => bail!("不支持的 YAML 键类型：{other:?}"),
                };
                out.insert(key, yaml_to_json(item)?);
            }
            Value::Object(out)
        }
        Y::Tagged(tagged) => yaml_to_json(tagged.value)?,
    })
}

/// 端点键：`(server.lower(), port)`。
pub fn endpoint_key(node: &Node) -> (String, i64) {
    (
        node.get("server")
            .map(value_string)
            .unwrap_or_default()
            .to_lowercase(),
        node.get("port").and_then(value_i64).unwrap_or(0),
    )
}

/// 连接身份包含全部凭据与协议配置，忽略显示名称、字段顺序和流水线元数据。
/// 仅在内存中比较，禁止记录到日志。
pub fn identity_key(node: &Node) -> String {
    let drop_tcp_network = matches!(nstr(node, "type"), Some("vless" | "vmess" | "trojan"))
        && nstr(node, "network") == Some("tcp");
    let lower_uuid = nstr(node, "uuid").map(str::to_ascii_lowercase);
    let mut comparable = Map::with_capacity(node.len());
    for (key, value) in node {
        if key.starts_with('_')
            || key == "name"
            || key == "server"
            || key == "port"
            || (key == "uuid" && lower_uuid.is_some())
            || (key == "network" && drop_tcp_network)
        {
            continue;
        }
        comparable.insert(key.clone(), value.clone());
    }
    let (server, port) = endpoint_key(node);
    comparable.insert("server".into(), Value::from(server));
    comparable.insert("port".into(), Value::from(port));
    if let Some(uuid) = lower_uuid {
        comparable.insert("uuid".into(), Value::from(uuid));
    }
    let mut value = Value::Object(comparable);
    value.sort_all_objects();
    value.to_string()
}

pub fn https_verified(node: &Node) -> bool {
    crate::quality::passes(node)
}

/// 去掉 `_` 前缀的流水线元数据。
pub fn strip_meta(node: &Node) -> Node {
    node.iter()
        .filter(|(key, _)| !key.starts_with('_'))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Python 真值语义（与 `config::truthy` 相同）。
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// 把 JSON 标量转成字符串，近似 Python 的 `str()`。
pub fn value_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        other => other.to_string(),
    }
}

/// 把 JSON 值转成整数，近似 Python 的 `int()`。
pub fn value_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| s.trim().parse::<f64>().ok().map(|f| f as i64)),
        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
        _ => None,
    }
}

/// 把 JSON 值转成浮点数。
pub fn value_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 节点字段快捷读取（与 Python `p.get(...)` 对齐）
// ---------------------------------------------------------------------------

pub fn nstr<'a>(node: &'a Node, key: &str) -> Option<&'a str> {
    match node.get(key) {
        Some(Value::String(s)) => Some(s.as_str()),
        _ => None,
    }
}

pub fn nstr_or(node: &Node, key: &str, default: &str) -> String {
    nstr(node, key).unwrap_or(default).to_string()
}

pub fn ni64(node: &Node, key: &str) -> Option<i64> {
    node.get(key).and_then(value_i64)
}

pub fn ni64_or(node: &Node, key: &str, default: i64) -> i64 {
    ni64(node, key).unwrap_or(default)
}

pub fn nf64_or(node: &Node, key: &str, default: f64) -> f64 {
    node.get(key).and_then(value_f64).unwrap_or(default)
}

pub fn nbool(node: &Node, key: &str) -> bool {
    node.get(key).map(truthy).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// 杂项
// ---------------------------------------------------------------------------

pub fn chunks<T>(items: &[T], size: usize) -> impl Iterator<Item = &[T]> {
    items.chunks(size.max(1))
}

pub fn human_bytes(n: u64) -> String {
    let mut value = n as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1024.0 || unit == "GB" {
            return format!("{value:.1}{unit}");
        }
        value /= 1024.0;
    }
    format!("{value:.1}GB")
}

pub fn sleep_until(deadline: Instant) {
    let now = Instant::now();
    if deadline > now {
        std::thread::sleep(deadline - now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roundtrip(value: &Value) -> Value {
        let text = yaml_text(value).expect("生成 YAML");
        let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text).expect("YAML 可解析");
        yaml_to_json(parsed).expect("转 JSON")
    }

    #[test]
    fn quotes_yaml11_ambiguous_strings_but_not_scalars() {
        let value = json!({
            "find-process-mode": "off",
            "port": 443,
            "enabled": true,
            "name": "443",
            "empty": "",
            "date": "2026-12-09",
            "items": ["on", "plain"],
        });
        let text = yaml_text(&value).expect("生成 YAML");
        assert!(text.contains("find-process-mode: 'off'"), "{text}");
        assert!(text.contains("port: 443"), "{text}");
        assert!(text.contains("enabled: true"), "{text}");
        assert!(text.contains("name: '443'"), "{text}");
        assert!(text.contains("empty: ''"), "{text}");
        assert!(text.contains("date: '2026-12-09'"), "{text}");
        assert!(text.contains("- 'on'"), "{text}");
        assert!(text.contains("- plain"), "{text}");
        assert_eq!(roundtrip(&value), value);
    }

    #[test]
    fn quotes_ambiguous_keys_and_keeps_order() {
        let value = json!({"off": 1, "z": 2, "a": 3});
        let text = yaml_text(&value).expect("生成 YAML");
        assert!(text.contains("'off': 1"), "{text}");
        let lines: Vec<&str> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert!(lines[0].starts_with("'off':"), "{text}");
        assert!(lines[1].starts_with("z:"), "{text}");
        assert!(lines[2].starts_with("a:"), "{text}");
        assert_eq!(roundtrip(&value), value);
    }

    #[test]
    fn quotes_more_than_ten_ambiguous_strings() {
        // 回归：索引 >= 10 时 `_1` 曾是 `_10` 的前缀，回填阶段误报占位符冲突。
        let mut map = serde_json::Map::new();
        for i in 0..25 {
            map.insert(format!("k{i}"), json!(i.to_string()));
        }
        let value = Value::Object(map);
        let text = yaml_text(&value).expect("生成 YAML");
        assert!(text.contains("k1: '1'"), "{text}");
        assert!(text.contains("k10: '10'"), "{text}");
        assert!(text.contains("k24: '24'"), "{text}");
        assert!(!text.contains("cnodesq"), "占位符未全部回填：{text}");
        assert_eq!(roundtrip(&value), value);
    }

    #[test]
    fn random_hex_token_is_unique_and_lowercase_hex() {
        let a = random_hex_token(16).expect("生成随机密钥 a");
        let b = random_hex_token(16).expect("生成随机密钥 b");
        assert_eq!(a.len(), 32);
        assert_eq!(b.len(), 32);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
    }

    #[test]
    fn rfc3339_local_omits_tz_annotation_and_roundtrips_with_legacy_formats() {
        let now = jiff::ZonedDateTime::now();
        let formatted = rfc3339_local(&now);
        assert!(
            !formatted.contains('[') && !formatted.contains(']'),
            "{formatted}"
        );
        let parsed: jiff::Timestamp = formatted.parse().expect("可被 jiff::Timestamp 无损解析");
        assert_eq!(parsed, now.timestamp());

        let legacy_offset: jiff::Timestamp = "2027-01-02T12:00:02.096433700+08:00"
            .parse()
            .expect("兼容历史 +08:00 格式");
        let legacy_utc: jiff::Timestamp = "2027-01-02T04:00:02.096433700Z"
            .parse()
            .expect("兼容历史 Z 格式");
        assert_eq!(legacy_offset, legacy_utc);
    }
}

#[test]
fn yaml_quotes_are_single_use_and_preserve_types() {
    let mut q = Vec::new();
    let t = push_quote("nonce", &mut q, "off");
    assert!(restore_quotes(&t.repeat(2), "nonce", q.clone()).is_err());
    assert!(restore_quotes("", "nonce", q).is_err());
    let value = serde_json::json!({"off":["off","off","yes","001","测试","a'b",false,1]});
    let text = yaml_text(&value).unwrap();
    assert_eq!(text.matches("'off'").count(), 3);
    assert_eq!(serde_yaml_ng::from_str::<Value>(&text).unwrap(), value);
}

#[test]
fn yaml_text_handles_control_chars_in_date_prefix_safely() {
    let value = serde_json::json!({"note": "2026-12-23 12:00:00\nnext-line: true"});
    let text = yaml_text(&value).expect("控制字符日期字符串应安全序列化");
    let decoded: Value = serde_yaml_ng::from_str(&text).expect("应能无损回读");
    assert_eq!(decoded, value);
}

#[test]
fn yaml11_ambiguous_matches_keywords_special_floats_and_literals() {
    for kw in [
        "", "y", "Y", "yes", "YES", "n", "N", "no", "No", "true", "TRUE", "false", "False", "on",
        "ON", "off", "Off", "~", "null", "NULL", ".inf", "+.INF", "-.Inf", ".nan", ".NaN",
    ] {
        assert!(yaml11_ambiguous(kw), "expected ambiguous: {kw:?}");
    }
    for lit in [
        "0",
        "42",
        "-1_000",
        "0x1f",
        "0b101",
        "0777",
        "1.5",
        ".5",
        "1.0e3",
        "2026-12-23",
    ] {
        assert!(yaml11_ambiguous(lit), "expected ambiguous literal: {lit:?}");
    }
    for plain in [
        "plain",
        "example.com",
        "vless",
        "proxy-node",
        "y\n",
        "true\t",
        "2026-12-23\n",
    ] {
        assert!(!yaml11_ambiguous(plain), "expected unambiguous: {plain:?}");
    }
}

#[test]
fn yaml_text_fast_path_without_ambiguous_strings_roundtrips() {
    let value = serde_json::json!({
        "type": "vless",
        "server": "example.com",
        "port": 443,
        "tls": true,
        "nested": {"flow": "xtls-rprx-vision", "list": ["alpha", "beta"]}
    });
    assert!(!has_yaml11_ambiguous(&value));
    let text = yaml_text(&value).expect("无歧义树应走零克隆快速路径");
    assert_eq!(serde_yaml_ng::from_str::<Value>(&text).unwrap(), value);
}

#[test]
fn identity_key_preserves_non_string_uuid_and_normalizes_string_uuid() {
    let with_str: Node = serde_json::json!({
        "_src": "s1",
        "name": "n1",
        "type": "vless",
        "server": "EXAMPLE.COM",
        "port": "443",
        "uuid": "550E8400-E29B-41D4-A716-446655440000",
        "network": "tcp"
    })
    .as_object()
    .unwrap()
    .clone();
    let with_str_norm: Node = serde_json::json!({
        "name": "n2",
        "type": "vless",
        "server": "example.com",
        "port": 443,
        "uuid": "550e8400-e29b-41d4-a716-446655440000"
    })
    .as_object()
    .unwrap()
    .clone();
    assert_eq!(identity_key(&with_str), identity_key(&with_str_norm));

    let num_uuid: Node = serde_json::json!({
        "name": "n1",
        "type": "vless",
        "server": "example.com",
        "port": 443,
        "uuid": 12345
    })
    .as_object()
    .unwrap()
    .clone();
    let null_uuid: Node = serde_json::json!({
        "name": "n1",
        "type": "vless",
        "server": "example.com",
        "port": 443,
        "uuid": null
    })
    .as_object()
    .unwrap()
    .clone();
    let missing_uuid: Node = serde_json::json!({
        "name": "n1",
        "type": "vless",
        "server": "example.com",
        "port": 443
    })
    .as_object()
    .unwrap()
    .clone();
    let num_key: Value = serde_json::from_str(&identity_key(&num_uuid)).unwrap();
    let null_key: Value = serde_json::from_str(&identity_key(&null_uuid)).unwrap();
    let missing_key: Value = serde_json::from_str(&identity_key(&missing_uuid)).unwrap();
    assert_eq!(num_key.get("uuid"), Some(&serde_json::json!(12345)));
    assert_eq!(null_key.get("uuid"), Some(&Value::Null));
    assert!(missing_key.get("uuid").is_none());
}

#[test]
fn read_json_returns_default_when_missing_and_parses_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.json");
    assert_eq!(
        read_json(&missing, serde_json::json!({"ok": false})).unwrap(),
        serde_json::json!({"ok": false})
    );
    let present = dir.path().join("present.json");
    std::fs::write(&present, r#"{"k":"中文","n":42}"#).unwrap();
    assert_eq!(
        read_json(&present, Value::Null).unwrap(),
        serde_json::json!({"k": "中文", "n": 42})
    );
    let bad = dir.path().join("bad.json");
    std::fs::write(&bad, b"\xff\xfe").unwrap();
    assert!(read_json(&bad, Value::Null).is_err());
}
