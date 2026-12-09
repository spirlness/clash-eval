//! 免费订阅源下载。源清单格式：名称<TAB>URL，每行一个。
//!
//! 与 Python `cnodes/sources.py` 对齐：并发下载、gzip 自动解压、文件名清洗、
//! 失败聚合。单源处理抽成可注入抓取闭包的私有函数，便于测试。

use std::io::Read;
use std::path::Path;

use anyhow::{bail, Context, Result};
use rayon::prelude::*;

use crate::parsing::{decode_utf8_ignore, py_splitlines};
use crate::types::{Config, FetchStats};
use crate::util::{human_bytes, log};

/// 读取源清单；无法读取时返回空列表。
pub fn load_sources(path: &Path) -> Vec<(String, String)> {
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
            Some((name, url)) if url.starts_with("http") => out.push((name, url)),
            _ if line.starts_with("http") => {
                out.push((format!("src{}", out.len() + 1), line.to_string()));
            }
            _ => {}
        }
    }
    out
}

/// 并发下载全部源到 `outdir`；gzip 内容自动解压。
pub fn fetch_all(
    cfg: &Config,
    sources: &[(String, String)],
    outdir: &Path,
    workers: Option<usize>,
) -> Result<FetchStats> {
    fetch_all_with(cfg, sources, outdir, workers, |url| {
        crate::net::fetch(url, cfg, None)
    })
}

/// `fetch_all` 的可注入版本：`fetcher` 返回原始字节（未解压）。
fn fetch_all_with<F>(
    cfg: &Config,
    sources: &[(String, String)],
    outdir: &Path,
    workers: Option<usize>,
    fetcher: F,
) -> Result<FetchStats>
where
    F: Fn(&str) -> Result<Vec<u8>> + Sync,
{
    std::fs::create_dir_all(outdir)
        .with_context(|| format!("创建源目录失败：{}", outdir.display()))?;
    let workers = match workers {
        Some(workers) if workers > 0 => workers,
        _ => cfg.get_i64("fetch.workers", 6).max(1) as usize,
    };

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .context("创建下载线程池失败")?;
    let fetcher = &fetcher;
    let results: Vec<SourceResult> = pool.install(|| {
        sources
            .par_iter()
            .map(|(name, url)| fetch_one(name, url, outdir, fetcher))
            .collect()
    });

    let mut stats = FetchStats::default();
    for (name, size, error) in results {
        match error {
            Some(error) => {
                stats.fail += 1;
                stats.errors.push(format!("{name}: {error}"));
                log(format!("  FAIL {name:<22} {error}"));
            }
            None => {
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
        bail!("全部源下载失败，请检查网络/代理与源清单");
    }
    Ok(stats)
}

type SourceResult = (String, u64, Option<String>);

/// 单源下载：抓取 → gzip 解压（按魔数）→ 清洗文件名 → 落盘。
fn fetch_one(
    name: &str,
    url: &str,
    outdir: &Path,
    fetcher: &(dyn Fn(&str) -> Result<Vec<u8>> + Sync),
) -> SourceResult {
    match fetch_and_store(name, url, outdir, fetcher) {
        Ok(size) => (name.to_string(), size, None),
        Err(error) => (name.to_string(), 0, Some(format!("{error}"))),
    }
}

fn fetch_and_store(
    name: &str,
    url: &str,
    outdir: &Path,
    fetcher: &(dyn Fn(&str) -> Result<Vec<u8>> + Sync),
) -> Result<u64> {
    let raw = fetcher(url)?;
    let raw = if raw.starts_with(&[0x1f, 0x8b]) {
        gunzip(&raw)?
    } else {
        raw
    };
    let file_name = safe_filename(name);
    std::fs::write(outdir.join(file_name), &raw)?;
    Ok(raw.len() as u64)
}

/// gzip 解压；多成员流与 Python `gzip.decompress` 对齐。
fn gunzip(raw: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = flate2::read::MultiGzDecoder::new(raw);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    Ok(out)
}

/// Python `SAFE_RE.sub("_", name)[:60] or "src"`。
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
    let truncated: String = out.chars().take(60).collect();
    if truncated.is_empty() {
        "src".to_string()
    } else {
        truncated
    }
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
    use super::*;

    fn cfg_with_root(root: &Path) -> Config {
        Config {
            data: crate::config::defaults(),
            source: None,
            root: root.to_path_buf(),
        }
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
        let stats = fetch_all_with(&cfg, &sources, &dir.path().join("out"), Some(2), |url| {
            if url.ends_with('3') {
                bail!("boom: {url}");
            }
            if url.ends_with('1') {
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                std::io::Write::write_all(&mut encoder, b"hello gzip").unwrap();
                Ok(encoder.finish().unwrap())
            } else {
                Ok(b"plain body".to_vec())
            }
        })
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
    }
}
