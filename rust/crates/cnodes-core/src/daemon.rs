//! 跨平台常驻守护模式：单进程并发运行 HTTP 订阅服务与周期维护调度器。
//!
//! - 不在守护生命周期内长期霸占跨进程维护互斥锁，仅在每轮实际执行
//!   `pipeline::maintain` 时按需获取并在该轮结束后立刻释放，允许手动 CLI 在
//!   空闲窗口正常插队运行。
//! - 日志持久化至 `<paths.data>/ops/daemon.log`（超过 5 MiB 自动轮转为
//!   `daemon.log.1`），状态快照原子写入 `<paths.data>/ops/daemon-status.json`。

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use chrono::{DateTime, Local, LocalResult, NaiveTime, TimeZone};
use serde::Serialize;

use crate::config::validate_bypass_mode;
use crate::pipeline::{self, Mode};
use crate::scheduler::normalize_time;
use crate::server::RunningServer;
use crate::types::{Config, DaemonArgs, MaintainArgs};
use crate::util::{self, log};

/// 默认维护间隔（小时）。
const DEFAULT_INTERVAL_HOURS: f64 = 6.0;

/// 优雅停机信号：供 `Ctrl-C` 处理器及外部控制方唤醒等待中的守护调度器。
#[derive(Debug, Default)]
pub struct ShutdownSignal {
    state: (Mutex<bool>, Condvar),
}

impl ShutdownSignal {
    pub fn new() -> Self {
        Self::default()
    }

    /// 触发停机；首次触发返回 `true`，重复触发返回 `false`。
    pub fn trigger(&self) -> bool {
        let (lock, cvar) = &self.state;
        let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
        if *stopped {
            return false;
        }
        *stopped = true;
        cvar.notify_all();
        true
    }

    /// 查询是否已经收到停机请求。
    pub fn is_shutdown(&self) -> bool {
        *self.state.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 在超时前持续等待，若收到停机请求立即返回 `true`。
    pub fn wait_timeout(&self, dur: Duration) -> bool {
        if dur.is_zero() {
            return self.is_shutdown();
        }
        let (lock, cvar) = &self.state;
        let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = std::time::Instant::now() + dur;
        while !*stopped {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, timeout) = cvar
                .wait_timeout(stopped, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            stopped = guard;
            if timeout.timed_out() {
                break;
            }
        }
        *stopped
    }
}

#[derive(Debug, Clone)]
enum Schedule {
    Interval(Duration, f64),
    DailyAt(String),
}

impl Schedule {
    fn from_args(args: &DaemonArgs) -> Result<Self> {
        if args.interval_hours.is_some() && args.daily_at.is_some() {
            bail!("--interval-hours 与 --daily-at 不能同时指定");
        }
        if let Some(raw_time) = args.daily_at.as_deref() {
            let normalized = normalize_time(raw_time.trim())?;
            return Ok(Self::DailyAt(normalized));
        }
        let hours = args.interval_hours.unwrap_or(DEFAULT_INTERVAL_HOURS);
        if !hours.is_finite() || hours <= 0.0 {
            bail!("--interval-hours 必须为大于 0 的有限数值：{hours}");
        }
        Ok(Self::Interval(
            Duration::from_secs_f64(hours * 3600.0),
            hours,
        ))
    }

    fn describe(&self) -> String {
        match self {
            Self::Interval(_, hours) => format!("every {hours}h"),
            Self::DailyAt(time) => format!("daily at {time}"),
        }
    }

    fn next_wait(&self, now: DateTime<Local>) -> Result<(DateTime<Local>, Duration)> {
        match self {
            Self::Interval(dur, _) => {
                let delta = chrono::Duration::from_std(*dur)
                    .unwrap_or_else(|_| chrono::Duration::seconds(1));
                Ok((now + delta, *dur))
            }
            Self::DailyAt(hhmm) => duration_until_next_daily(now, hhmm),
        }
    }
}

/// 计算距离下一次每日定时点（本地时间 `HH:MM`）的目标时刻与等待时长。
pub fn duration_until_next_daily(
    now: DateTime<Local>,
    hhmm: &str,
) -> Result<(DateTime<Local>, Duration)> {
    let normalized = normalize_time(hhmm)?;
    let mut parts = normalized.split(':');
    let hour: u32 = parts.next().unwrap_or("0").parse()?;
    let minute: u32 = parts.next().unwrap_or("0").parse()?;
    let target_time = NaiveTime::from_hms_opt(hour, minute, 0)
        .ok_or_else(|| anyhow::anyhow!("无效时间：{normalized}"))?;

    let resolve_on_date = |date: chrono::NaiveDate| -> Result<DateTime<Local>> {
        let naive = date.and_time(target_time);
        match Local.from_local_datetime(&naive) {
            LocalResult::Single(dt) => Ok(dt),
            LocalResult::Ambiguous(early, _) => Ok(early),
            LocalResult::None => {
                // 极少数 DST 跳变空档，向后推移 1 小时。
                let shifted = naive + chrono::Duration::hours(1);
                Local
                    .from_local_datetime(&shifted)
                    .earliest()
                    .ok_or_else(|| anyhow::anyhow!("无法解析本地时间：{shifted}"))
            }
        }
    };

    let mut target = resolve_on_date(now.date_naive())?;
    if target <= now {
        let tomorrow = now
            .date_naive()
            .succ_opt()
            .ok_or_else(|| anyhow::anyhow!("日期超出范围"))?;
        target = resolve_on_date(tomorrow)?;
    }

    let wait = (target - now)
        .to_std()
        .unwrap_or_else(|_| Duration::from_secs(1));
    Ok((target, wait))
}

#[derive(Debug, Clone, Serialize)]
struct DaemonStatus {
    pid: u32,
    started_at: String,
    listen_addr: String,
    sub_url: String,
    clash_url: String,
    schedule: String,
    runs_completed: usize,
    runs_failed: usize,
    last_run_at: Option<String>,
    last_status: String,
    last_error: Option<String>,
    next_run_at: Option<String>,
    state: String,
}

struct DaemonLogGuard {
    target: util::LogTarget,
}

impl Drop for DaemonLogGuard {
    fn drop(&mut self) {
        util::set_target(self.target.clone());
    }
}

struct LogResetGuard;

impl Drop for LogResetGuard {
    fn drop(&mut self) {
        util::set_log(None);
    }
}

fn parse_mode(raw: &str) -> Result<Mode> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("daily") {
        return Ok(Mode::Daily);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "quick" => Ok(Mode::Quick),
        "full" => Ok(Mode::Full),
        "custom" => Ok(Mode::Custom),
        other => bail!("无效维护模式：{other}（可选 quick/daily/full/custom）"),
    }
}

fn has_phone_output(root: &Path) -> bool {
    let Ok(active) = crate::phone_output::active_dir(root) else {
        return false;
    };
    let has_shadowrocket = active
        .join("shadowrocket-sub.txt")
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 0);
    let has_clash = active
        .join("clash.yaml")
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 0);
    has_shadowrocket && has_clash
}

fn write_status(path: &Path, status: &DaemonStatus) {
    if let Err(err) = util::write_json(path, status) {
        log(format!(
            "!! 写入守护状态文件失败（{}）：{err:#}",
            path.display()
        ));
    }
}

/// 启动跨平台守护主循环。返回 `Ok(true)` 表示因停机信号退出，`Ok(false)` 表示达到 `--max-runs` 正常结束。
pub fn run_with_lock<L, G>(
    cfg: &Config,
    args: &DaemonArgs,
    shutdown: Arc<ShutdownSignal>,
    mut acquire_lock: L,
) -> Result<bool>
where
    L: FnMut() -> Result<G>,
{
    let schedule = Schedule::from_args(args)?;
    let mode = parse_mode(&args.mode)?;
    if let Some(bypass) = args.bypass.as_deref() {
        validate_bypass_mode(bypass)?;
    }

    let ops_dir = cfg.path("paths.data", Some("data"))?.join("ops");
    std::fs::create_dir_all(&ops_dir)?;
    let daemon_log = ops_dir.join("daemon.log");
    let status_path = ops_dir.join("daemon-status.json");
    util::set_log(Some(&daemon_log));
    let _reset_log = LogResetGuard;

    let (mut server, effective) = RunningServer::spawn_with_config(cfg, &args.serve)?;

    let mut status = DaemonStatus {
        pid: std::process::id(),
        started_at: Local::now().to_rfc3339(),
        listen_addr: server.listen_addr.clone(),
        sub_url: crate::phone_output::redacted_url(&server.sub_url),
        clash_url: crate::phone_output::redacted_url(&server.clash_url),
        schedule: schedule.describe(),
        runs_completed: 0,
        runs_failed: 0,
        last_run_at: None,
        last_status: "idle".to_string(),
        last_error: None,
        next_run_at: None,
        state: "running".to_string(),
    };
    write_status(&status_path, &status);

    log(format!(
        "守护模式已就绪：调度策略 {}，维护模式 {:?}，apply={}，日志文件 {}",
        status.schedule,
        mode,
        args.apply,
        daemon_log.display()
    ));

    // 启动即自愈残留的 TUN 恢复日志与下发事务，避免 --no-initial-run 期间长时间滞留异常状态。
    match acquire_lock() {
        Ok(_lock) => {
            if let Err(err) = crate::tun::recover_pending(&effective) {
                log(format!("!! 守护启动恢复残留 TUN 失败：{err:#}"));
            }
            if let Err(err) = crate::build_pc::recover_pending(&effective) {
                log(format!("!! 守护启动恢复残留 PC 下发事务失败：{err:#}"));
            }
        }
        Err(err) => {
            log(format!("!! 守护启动无法获取维护锁执行残留恢复：{err:#}"));
        }
    }

    let mut run_immediately =
        !args.no_initial_run && (args.run_on_start || !has_phone_output(&server.directory));
    let mut attempted_runs = 0usize;

    if args.max_runs == Some(0) {
        status.state = "stopped".to_string();
        write_status(&status_path, &status);
        server.stop();
        return Ok(shutdown.is_shutdown());
    }

    loop {
        if shutdown.is_shutdown() {
            break;
        }

        if !run_immediately {
            let (next_dt, wait_dur) = schedule.next_wait(Local::now())?;
            status.state = "sleeping".to_string();
            status.next_run_at = Some(next_dt.to_rfc3339());
            write_status(&status_path, &status);
            log(format!(
                "下次定时维护：{}（等待 {} 秒）",
                next_dt.format("%Y-%m-%d %H:%M:%S"),
                wait_dur.as_secs()
            ));
            if shutdown.wait_timeout(wait_dur) {
                break;
            }
        }
        run_immediately = false;
        if shutdown.is_shutdown() {
            break;
        }

        attempted_runs += 1;
        status.state = "maintaining".to_string();
        status.next_run_at = None;
        write_status(&status_path, &status);

        let maintain_args = MaintainArgs {
            throughput: args.throughput,
            sources: args.sources.clone(),
            apply: args.apply,
            run: None,
            bypass: args.bypass.clone(),
            min_interval_mins: 0,
        };

        log(format!("开始第 {attempted_runs} 轮维护..."));
        let outcome = {
            let _log_guard = DaemonLogGuard {
                target: util::log_target(),
            };
            acquire_lock().and_then(|_lock| {
                pipeline::maintain_until(&effective, maintain_args, mode, false, &|| {
                    shutdown.is_shutdown()
                })
            })
        };

        status.last_run_at = Some(Local::now().to_rfc3339());
        match outcome {
            Ok(()) => {
                status.runs_completed += 1;
                status.last_status = "ok".to_string();
                status.last_error = None;
                log(format!(
                    "第 {attempted_runs} 轮维护完成（累计成功 {} 次，失败 {} 次）",
                    status.runs_completed, status.runs_failed
                ));
            }
            Err(err) if shutdown.is_shutdown() => {
                status.last_status = "cancelled".to_string();
                // 取消和实际恢复错误可能同时发生，保留完整错误链供排查。
                status.last_error = Some(format!("{err:#}"));
                break;
            }
            Err(err) => {
                status.runs_failed += 1;
                status.last_status = "error".to_string();
                status.last_error = Some(format!("{err:#}"));
                log(format!(
                    "!! 第 {attempted_runs} 轮维护失败：{err:#}（守护将继续运行，等待下一轮调度）"
                ));
            }
        }
        status.state = "running".to_string();
        write_status(&status_path, &status);

        if args.max_runs.is_some_and(|limit| attempted_runs >= limit) {
            log(format!("已达到 --max-runs={attempted_runs}，准备优雅退出"));
            break;
        }
    }

    status.state = "stopped".to_string();
    status.next_run_at = None;
    write_status(&status_path, &status);
    log("正在停止守护服务...");
    server.stop();
    log("守护进程已停止");
    Ok(shutdown.is_shutdown())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn daemon_publication_matches_http_overrides() -> Result<()> {
        use crate::types::{BuildPhoneArgs, Run, ServeArgs};
        let tmp = tempfile::tempdir()?;
        let mut cfg = Config {
            data: crate::config::defaults(),
            source: None,
            root: tmp.path().into(),
        };
        cfg.data["phone"]["host"] = "127.0.0.1".into();
        cfg.data["phone"]["token"] = "original".into();
        let run = Run {
            path: tmp.path().join("run"),
        };
        std::fs::create_dir_all(&run.path)?;
        std::fs::write(
            run.file("verified.json"),
            include_bytes!("../../../fixtures/build-phone/verified.json"),
        )?;
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        for raw in ["override._~-", "auto", ""] {
            let dir = tmp.path().join(format!("custom-{raw}"));
            let args = ServeArgs {
                dir: Some(dir.display().to_string()),
                token: Some(raw.into()),
                bind: Some("127.0.0.1".into()),
                port: Some(0),
            };
            let (server, effective) = RunningServer::spawn_with_config(&cfg, &args)?;
            let token = if raw == "auto" {
                std::fs::read_to_string(dir.join(".cnodes-token"))?
            } else {
                raw.to_owned()
            };
            let prefix = if token.is_empty() {
                String::new()
            } else {
                format!("/{token}")
            };
            assert_eq!(
                server.sub_url,
                format!("http://{}{prefix}/shadowrocket-sub.txt", server.listen_addr)
            );
            crate::build_phone::build(&effective, &run, &BuildPhoneArgs::default())?;
            assert!(has_phone_output(&server.directory));
            let page = client
                .get(&server.page_url)
                .send()?
                .error_for_status()?
                .text()?;
            assert!(page.contains(&server.sub_url) && page.contains(&server.clash_url));
            for url in [&server.sub_url, &server.clash_url] {
                assert!(!client
                    .get(url)
                    .send()?
                    .error_for_status()?
                    .bytes()?
                    .is_empty());
            }
        }
        assert!(!cfg.path("paths.output", None)?.exists());
        assert_eq!(cfg.get_str("phone.token", ""), "original");
        Ok(())
    }

    #[test]
    fn daily_schedule_picks_today_when_target_is_later() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 17, 10, 0, 0)
            .single()
            .expect("固定本地时间");
        let (target, wait) = duration_until_next_daily(now, "15:30").expect("当天计算");
        assert_eq!(target.date_naive(), now.date_naive());
        assert_eq!(target.format("%H:%M").to_string(), "15:30");
        assert_eq!(wait.as_secs(), 5 * 3600 + 30 * 60);
    }

    #[test]
    fn daily_schedule_rolls_over_to_tomorrow_when_target_passed() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 17, 10, 0, 0)
            .single()
            .expect("固定本地时间");
        let (target, wait) = duration_until_next_daily(now, "03:17").expect("跨天计算");
        assert_eq!(
            target.date_naive(),
            now.date_naive().succ_opt().expect("次日")
        );
        assert_eq!(target.format("%H:%M").to_string(), "03:17");
        assert_eq!(wait.as_secs(), (17 * 3600 + 17 * 60));
    }

    #[test]
    fn schedule_rejects_conflicting_or_non_positive_options() {
        let conflict = DaemonArgs {
            interval_hours: Some(2.0),
            daily_at: Some("03:17".to_string()),
            ..DaemonArgs::default()
        };
        assert!(Schedule::from_args(&conflict).is_err());

        let zero = DaemonArgs {
            interval_hours: Some(0.0),
            ..DaemonArgs::default()
        };
        assert!(Schedule::from_args(&zero).is_err());

        let default_sched = Schedule::from_args(&DaemonArgs::default()).expect("默认 6h 策略");
        assert_eq!(default_sched.describe(), "every 6h");
    }
}
