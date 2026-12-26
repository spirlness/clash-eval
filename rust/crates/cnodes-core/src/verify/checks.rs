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

/// An isolated transport error is eligible for one final full check only
/// when at least two other required sites supplied the expected status.
pub(super) fn isolated_transport(results: &Map<String, Value>, require: &Value) -> bool {
    require.as_object().is_some_and(|sites| {
        sites.len() >= 3
            && retryable(results, require)
            && sites
                .keys()
                .filter(|key| is_transport(&results[*key]))
                .count()
                == 1
    })
}

#[test]
fn isolated_transport_requires_two_confirmed_sites() {
    let required = json!({"a":204,"b":204,"c":200});
    let check = |v: Value| isolated_transport(v.as_object().unwrap(), &required);
    assert!(check(json!({"a":[204,1],"b":[0,"URLError"],"c":[200,1]})));
    assert!(!check(json!({"a":[204,1],"b":[0,"URLError"],"c":[503,1]})));
    assert!(!check(
        json!({"a":[0,"TimeoutError"],"b":[0,"URLError"],"c":[200,1]})
    ));
    assert!(!check(json!({"a":[204,1],"b":[0,"URLError"]})));
    assert!(!check(
        json!({"a":[204,1],"b":[204,1],"c":[200,1],"optional":[0,"URLError"]})
    ));
}

/// 并发请求已选站点，按检查计划顺序返回 `_https` 结构。
pub(super) fn run_checks(
    sites: &[Check],
    check: impl Fn(&str) -> std::result::Result<u16, String> + Sync,
) -> Map<String, Value> {
    let run_one = |(key, url): &Check| {
        let start = Instant::now();
        let entry = match check(url) {
            Ok(status) => json!([status, start.elapsed().as_millis() as u64]),
            Err(name) => json!([0, name]),
        };
        ((*key).to_string(), entry)
    };
    let entries: Vec<_> = match sites {
        [] => Vec::new(),
        [only] => vec![run_one(only)],
        [first, rest @ ..] => std::thread::scope(|scope| {
            let handles: Vec<_> = rest
                .iter()
                .map(|site| scope.spawn(move || run_one(site)))
                .collect();
            let mut out = Vec::with_capacity(sites.len());
            out.push(run_one(first));
            for handle in handles {
                out.push(handle.join().expect("站点检查线程异常"));
            }
            out
        }),
    };
    entries.into_iter().collect()
}

/// 单次 HTTPS 请求；成功返回状态码，失败返回 Python 风格的异常名。
pub(super) fn check_once(
    client: &reqwest::blocking::Client,
    url: &str,
) -> std::result::Result<u16, String> {
    let mut response = match client
        .get(url)
        .header(reqwest::header::USER_AGENT, "cnodes-rust/1.0")
        .send()
    {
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

pub(super) const RETRY_BACKOFF: Duration = Duration::from_millis(600);

/// The second attempt replaces the entire first attempt, including its successes.
#[cfg(test)]
pub(super) fn attempt_group(
    required: &Value,
    retry: bool,
    backoff: Duration,
    attempt: impl FnMut() -> Map<String, Value>,
    ensure_active: impl FnMut() -> Result<()>,
) -> Result<(Map<String, Value>, bool)> {
    attempt_group_with_wait(
        required,
        retry,
        backoff,
        attempt,
        ensure_active,
        std::thread::sleep,
    )
}

pub(super) fn attempt_group_with_wait(
    required: &Value,
    retry: bool,
    backoff: Duration,
    mut attempt: impl FnMut() -> Map<String, Value>,
    mut ensure_active: impl FnMut() -> Result<()>,
    mut wait: impl FnMut(Duration),
) -> Result<(Map<String, Value>, bool)> {
    let first = attempt();
    if !retry || !retryable(&first, required) {
        return Ok((first, false));
    }
    ensure_active()?;
    if !backoff.is_zero() {
        wait(backoff);
        ensure_active()?;
    }
    Ok((attempt(), true))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_outcomes_never_merge_and_stop_on_cancel() {
        let required = json!({"a":204,"b":200});
        for (second, pass) in [
            (json!({"a":[204,3],"b":[200,2]}), true),
            (json!({"a":[0,"TimeoutError"],"b":[200,2]}), false),
        ] {
            let first = json!({"a":[204,3],"b":[0,"TimeoutError"]});
            let mut responses = [first, second].into_iter();
            let (result, retried) = attempt_group(
                &required,
                true,
                Duration::ZERO,
                || responses.next().unwrap().as_object().unwrap().clone(),
                || Ok(()),
            )
            .unwrap();
            assert!(retried);
            assert_eq!(https_ok(&result, &required), pass);
        }
        let failed = || {
            json!({"a":[0,"URLError"],"b":[200,4]})
                .as_object()
                .unwrap()
                .clone()
        };
        assert!(
            attempt_group(&required, true, Duration::ZERO, failed, || bail!(
                "cancelled"
            ))
            .is_err()
        );
        assert!(
            !attempt_group(&required, false, Duration::ZERO, failed, || panic!())
                .unwrap()
                .1
        );
    }

    #[test]
    fn backoff_rechecks_cancellation_before_second_attempt() {
        let required = json!({"a":204,"b":200});
        let mut attempts = 0usize;
        let mut checks = 0usize;
        let err = attempt_group(
            &required,
            true,
            Duration::from_millis(5),
            || {
                attempts += 1;
                json!({"a":[0,"TimeoutError"],"b":[200,4]})
                    .as_object()
                    .unwrap()
                    .clone()
            },
            || {
                checks += 1;
                if checks == 1 {
                    Ok(())
                } else {
                    bail!("cancelled during backoff")
                }
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled during backoff"));
        assert_eq!(attempts, 1);
        assert_eq!(checks, 2);
    }
    #[test]
    fn site_checks_overlap_and_preserve_order() {
        use std::sync::{Condvar, Mutex};
        use std::time::Duration;
        let sites = [
            ("gstatic", "a"),
            ("google", "b"),
            ("cf", "c"),
            ("github", "d"),
        ];
        for count in [3, 4] {
            let entered = Mutex::new(0);
            let ready = Condvar::new();
            let results = run_checks(&sites[..count], |_| {
                let mut active = entered.lock().unwrap();
                *active += 1;
                ready.notify_all();
                let (n, _) = ready
                    .wait_timeout_while(active, Duration::from_secs(3), |n| *n < count)
                    .unwrap();
                if *n != count {
                    return Err("serial execution".into());
                }
                Ok(204)
            });
            assert!(results.values().all(|v| v[0] == 204));
            assert!(results
                .keys()
                .map(String::as_str)
                .eq(sites[..count].iter().map(|s| s.0)));
        }
    }
}
