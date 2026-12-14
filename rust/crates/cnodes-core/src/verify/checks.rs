use super::*;
pub(super) fn is_transport(entry: &Value) -> bool {
    entry[0] == 0
        && matches!(
            entry[1].as_str(),
            Some("TimeoutError" | "ConnectionResetError" | "URLError")
        )
}

pub(super) fn retryable(results: &Map<String, Value>, require: &Value) -> bool {
    let Some(rules) = require.as_object() else {
        return false;
    };
    let mut transport = false;
    for (key, want) in rules {
        let Some(entry) = results.get(key) else {
            return false;
        };
        if is_transport(entry) {
            transport = true;
        } else if !same_status(&entry[0], want) {
            return false;
        }
    }
    transport
}

/// 并发请求已选站点，按检查计划顺序返回 `_https` 结构。
pub(super) fn run_checks(
    sites: &[Check],
    check: impl Fn(&str) -> std::result::Result<u16, String> + Sync,
) -> Map<String, Value> {
    let entries: Vec<_> = sites
        .par_iter()
        .map(|&(key, url)| {
            let start = Instant::now();
            let entry = match check(url) {
                Ok(status) => json!([status, start.elapsed().as_millis() as u64]),
                Err(name) => json!([0, name]),
            };
            (key.to_string(), entry)
        })
        .collect();
    entries.into_iter().collect()
}

/// 单次 HTTPS 请求；成功返回状态码，失败返回 Python 风格的异常名。
pub(super) fn check_once(
    client: &reqwest::blocking::Client,
    url: &str,
) -> std::result::Result<u16, String> {
    let mut response = match client.get(url).send() {
        Ok(response) => response,
        Err(err) => return Err(error_name(&err)),
    };
    let status = response.status().as_u16();
    // Preserve status codes so HTTP rejections never trigger transport retries.
    if !(200..300).contains(&status) {
        return Ok(status);
    }
    // Python `r.read(64)`：读失败（如读取超时）也算检查失败。
    let mut buf = [0u8; 64];
    if let Err(err) = response.read(&mut buf) {
        return Err(io_error_name(&err));
    }
    Ok(status)
}

/// 把 reqwest 的 IO 错误映射为 Python 风格异常名。
pub(super) fn io_error_name(err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::TimedOut => "TimeoutError",
        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted => {
            "ConnectionResetError"
        }
        _ => "URLError",
    }
    .to_string()
}

pub(super) fn error_name(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "TimeoutError".to_string()
    } else {
        "URLError".to_string()
    }
}
