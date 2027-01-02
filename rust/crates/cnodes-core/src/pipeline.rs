//! 持锁维护编排。仅复用输入一致的候选池或扫描结果。
use crate::{
    build_pc, build_phone, ops, pool, scan, sources as sources_mod, state, types::*, util, verify,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;
mod checkpoint;
use checkpoint::Checkpoint;
#[cfg(test)]
use std::fs;

#[derive(Debug, Clone, Copy, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Quick,
    Daily,
    Full,
    Custom,
}
impl Mode {
    pub fn scan_budget(self, limit: usize) -> usize {
        match self {
            Self::Full => 0,
            Self::Quick if limit == 0 => 1024,
            Self::Quick => limit.min(1024),
            _ => limit,
        }
    }
    pub fn configure(self, cfg: &Config, throughput: bool, bypass: Option<&str>) -> Result<Config> {
        let mut settings = cfg.settings()?;
        if throughput {
            settings.fetch.workers = 24;
            settings.scan.tcp_workers = 384;
            settings.scan.handshake_workers = 128;
            settings.scan.refine_workers = 48;
            settings.scan.exit_workers = 10;
            settings.scan.exit_concurrency = 32;
            settings.verify.workers = 10;
            settings.verify.concurrency = 32;
            settings.pc.recheck_workers = 16;
        }
        if let Some(value) = bypass {
            settings.network.bypass_mode =
                serde_json::from_value(value.trim().to_ascii_lowercase().into())?;
        }
        if self == Self::Full {
            settings.fetch.backoff = false;
            settings.fetch.outage_guard = false;
            settings.fetch.outage_retries = 0;
            settings.fetch.total_timeout_ms = 0;
        }
        if self == Self::Quick {
            settings.scan.max_profiles = self.scan_budget(settings.scan.max_profiles);
        }
        crate::config::checked(settings, cfg.source.clone(), cfg.root.clone())
    }
}

pub fn resume(cfg: &Config, name: Option<&str>, apply: bool) -> Result<()> {
    crate::tun::recover_pending(cfg)?;
    build_pc::recover_pending(cfg)?;
    let run = state::get_run(cfg, name)?;
    if run.path.canonicalize()?.parent() != Some(state::runs_root(cfg).canonicalize()?.as_path()) {
        bail!("仅支持本项目维护目录")
    }
    let old = ops::read_summary(&run)?.context("无维护摘要")?;
    let cp = Checkpoint::load(&run)?;
    if old.is_success()
        || old.preview != cp.preview
        || old.mode != Some(cp.mode)
        || old.apply != apply
        || cp.apply != apply
        || (cp.preview && apply)
        || run.file("pc-started").exists()
    {
        bail!("已结束、已进入电脑发布或 --apply 与原运行不符，拒绝重放")
    }
    let cfg = cp
        .mode
        .configure(cfg, cp.throughput, cp.bypass.as_deref())?;
    let cfg = resume_config(&cp, cfg, &run)?;
    execute(&cfg, run, cp, true, &|| Ok(()))
}
// 守护进程把 auto 解析为本次服务使用的令牌。续跑仍须匹配完整指纹，
// 不能生成新令牌，也不把令牌明文写进 checkpoint。
fn resume_config(cp: &Checkpoint, mut cfg: Config, run: &Run) -> Result<Config> {
    if let Err(original) = cp.valid(&cfg, run) {
        if !cfg.get_str("phone.token", "").eq_ignore_ascii_case("auto") {
            return Err(original);
        }
        let Some(token) = crate::phone_output::resolve_phone_token(&cfg, false)? else {
            return Err(original);
        };
        cfg.data["phone"]["token"] = token.into();
        cp.valid(&cfg, run)?;
    }
    Ok(cfg)
}

pub fn maintain(cfg: &Config, args: MaintainArgs, mode: Mode, preview: bool) -> Result<()> {
    maintain_until(cfg, args, mode, preview, &|| false)
}

pub(crate) fn maintain_until(
    cfg: &Config,
    args: MaintainArgs,
    mode: Mode,
    preview: bool,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    let check = || {
        anyhow::ensure!(!stop(), "收到停机信号，取消后续维护");
        Ok(())
    };
    check()?;
    if preview && args.apply {
        bail!("预览不能下发")
    }
    let cfg = mode.configure(cfg, args.throughput, args.bypass.as_deref())?;
    if !preview && args.min_interval_mins > 0 {
        let min_interval = Duration::from_secs(args.min_interval_mins.saturating_mul(60));
        if let Some((recent_run, age)) = recent_fresh_success(&cfg, args.apply, min_interval) {
            crate::tun::recover_pending(&cfg)?;
            build_pc::recover_pending(&cfg)?;
            util::log(format!(
                "距离上次成功维护（{recent_run}）仅 {} 分钟（最小间隔 {} 分钟），跳过本次维护",
                age.as_secs() / 60,
                args.min_interval_mins
            ));
            return Ok(());
        }
    }
    let run = state::new_run(&cfg, args.run.as_deref())?;
    let source = args
        .sources
        .map(Into::into)
        .unwrap_or_else(|| cfg.root.join("config/sources.txt"));
    let cp = Checkpoint {
        throughput: args.throughput,
        mode,
        preview,
        apply: args.apply,
        source,
        created: jiff::Timestamp::now().as_second(),
        scanned: false,
        version: checkpoint::VERSION,
        fingerprint: String::new(),
        bypass: args.bypass,
    };
    execute(&cfg, run, cp, false, &check)
}
fn recent_fresh_success(
    cfg: &Config,
    require_apply: bool,
    min_interval: Duration,
) -> Option<(String, Duration)> {
    for run in state::list_runs(cfg).into_iter().take(20) {
        let Ok(Some(summary)) = ops::read_summary(&run) else {
            continue;
        };
        if summary.preview {
            continue;
        }
        if !summary.is_success() {
            return None;
        }
        if require_apply && !summary.pc_applied {
            return None;
        }
        let age = summary.age()?;
        return (age < min_interval).then_some((summary.run, age));
    }
    None
}

fn sleep_interruptible(duration: Duration, check: &(dyn Fn() -> Result<()> + Sync)) -> Result<()> {
    let deadline = std::time::Instant::now() + duration;
    loop {
        check()?;
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(());
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(200)));
    }
}

fn fetch_with_outage_retry_with<F>(
    max_retries: usize,
    delay: Duration,
    check: &(dyn Fn() -> Result<()> + Sync),
    mut attempt_fn: F,
) -> Result<FetchStats>
where
    F: FnMut() -> Result<FetchStats>,
{
    let mut attempt = 0;
    loop {
        match attempt_fn() {
            Ok(stats) => return Ok(stats),
            Err(err) => {
                let is_outage = err
                    .downcast_ref::<sources_mod::BatchFailure>()
                    .is_some_and(sources_mod::BatchFailure::is_outage);
                if attempt < max_retries && is_outage {
                    attempt += 1;
                    check()?;
                    util::log(format!(
                        "疑似网络或代理尚未就绪，等待 {}s 后重试订阅下载（第 {attempt}/{max_retries} 次）...",
                        delay.as_secs()
                    ));
                    sleep_interruptible(delay, check)?;
                    continue;
                }
                return Err(err);
            }
        }
    }
}

fn run_auto_prune(cfg: &Config) {
    run_auto_prune_with_min_age(cfg, 600);
}

fn run_auto_prune_with_min_age(cfg: &Config, min_age_secs: u64) {
    let args = ops::PruneArgs {
        keep_runs: cfg.get_i64("ops.keep_runs", 20).max(0) as usize,
        keep_generations: cfg.get_i64("ops.keep_generations", 5).max(0) as usize,
        keep_backups: cfg.get_i64("ops.keep_backups", 20).max(0) as usize,
        min_age_secs,
        apply: true,
    };
    match ops::prune(cfg, &args) {
        Ok(report) => {
            let removed = report.runs.removed + report.generations.removed + report.backups.removed;
            let failed = report.total_failed();
            if removed > 0 || failed > 0 {
                util::log(format!(
                    "自动清理：运行目录删 {}，手机版本删 {}，电脑备份删 {}，失败 {failed}",
                    report.runs.removed, report.generations.removed, report.backups.removed
                ));
            }
            for err in report
                .runs
                .failed
                .iter()
                .chain(&report.generations.failed)
                .chain(&report.backups.failed)
            {
                util::log(format!("!! 自动清理失败：{err}"));
            }
        }
        Err(err) => util::log(format!("!! 自动清理跳过（不影响维护结果）：{err:#}")),
    }
}

fn execute(
    cfg: &Config,
    run: Run,
    mut cp: Checkpoint,
    resuming: bool,
    check: &(dyn Fn() -> Result<()> + Sync),
) -> Result<()> {
    util::set_log(Some(&run.log_path("maintain")));
    util::log(format!("=== 维护运行 {} ===", run.name()));

    if cp.throughput {
        if let Ok(c) = cfg.concurrency() {
            util::log(format!(
                "高并发调度：下载 {}，TCP {}，握手 {}，复测 {}，出口 {}（直连 {}），验证 {}（直连 {}），电脑复核 {}",
                c.fetch.workers,
                c.scan.tcp_workers,
                c.scan.handshake_workers,
                c.scan.refine_workers,
                c.scan.exit_workers,
                c.scan.exit_concurrency,
                c.verify.workers,
                c.verify.concurrency,
                c.pc.recheck_workers,
            ));
        }
    }
    let mut summary = ops::RunSummary::new(&run, cp.apply);
    summary.preview = cp.preview;
    summary.mode = Some(cp.mode);
    if resuming {
        let old = ops::read_summary(&run)?.context("缺少历史摘要")?;
        summary.resume_after(&old);
        summary.started_at = old.started_at;
        summary.counts = old.counts;
        summary.stages = old.stages;
        summary.phone_published = old.phone_published;
    }
    util::log(format!(
        "模式 {:?}，手机发布 {}，电脑下发 {}，直连策略 {}",
        cp.mode,
        !cp.preview,
        cp.apply,
        cfg.get_str("network.bypass_mode", "disable_tun")
    ));
    let mut boundary = "prepare";
    let outcome = (|| -> Result<()> {
        // 上次下发若停在 pending，先恢复线上文件与旧 runtime；失败也要留下摘要。
        summary.stage(&run, "recover", || {
            crate::tun::recover_pending(cfg)?;
            build_pc::recover_pending(cfg)
        })?;

        if !resuming {
            check()?;
            let src_file = cp.source.clone();
            let items = summary.stage(&run, "prepare", || {
                if !src_file.exists() {
                    bail!("源清单不存在：{}", src_file.display());
                }
                std::fs::copy(&src_file, run.file("sources.txt"))?;
                Ok(sources_mod::load_sources(&src_file))
            })?;

            check()?;
            util::log(format!("[1/6] 下载 {} 个源", items.len()));
            let outage_retries = cfg.get_i64("fetch.outage_retries", 0).max(0) as usize;
            let outage_delay =
                Duration::from_secs(cfg.get_i64("fetch.outage_retry_delay_secs", 30).max(1) as u64);
            let fetched = summary.stage(&run, "fetch", || {
                fetch_with_outage_retry_with(outage_retries, outage_delay, check, || {
                    sources_mod::fetch_all_until(cfg, &items, &run.file("sources"), None, &|| {
                        check().is_err()
                    })
                })
            });
            if let Err(err) = &fetched {
                if let Some(failure) = err.downcast_ref::<sources_mod::BatchFailure>() {
                    summary.counts.fetched_fail = failure.failed;
                    summary.counts.fetch_skipped = failure.skipped;
                }
            }
            let fetched = fetched?;
            summary.counts.fetch_skipped = items.len().saturating_sub(fetched.ok + fetched.fail);
            summary.counts.fetched_ok = fetched.ok;
            summary.counts.fetched_fail = fetched.fail;
            summary.counts.fetched_bytes = fetched.bytes;

            check()?;
            util::log("[2/6] 解析候选池");
            let pool_info =
                summary.stage(&run, "pool", || pool::run(cfg, &run, &PoolArgs::default()))?;
            summary.counts.pool_new = pool_info.new;
            summary.counts.pool_union = pool_info.union;

            boundary = "checkpoint";
            cp.save(cfg, &run)?;
        }
        check()?;
        boundary = "direct_prepare";
        let record_verified = |summary: &mut ops::RunSummary, verified: &[Node]| {
            summary.counts.verified = verified.len();
            summary.counts.https_ok = verified
                .iter()
                .filter(|node| util::https_verified(node))
                .count();
        };
        let verified = if !cp.scanned {
            if resuming && run.file("tcp-cache.json").exists() {
                // Failed attempts may have left a cache without a completed scan.
                std::fs::rename(
                    run.file("tcp-cache.json"),
                    run.file(&format!(
                        "tcp-cache-interrupted-{}.json",
                        jiff::Timestamp::now().as_millisecond()
                    )),
                )?;
            }
            let prepared = summary.stage(&run, "candidates", || {
                scan::prepare_candidates(
                    cfg,
                    &run,
                    &ScanArgs {
                        all: cp.mode == Mode::Full,
                        ..Default::default()
                    },
                )
            })?;
            crate::workers::with_direct_session(cfg, &run, check, |cores, tun| {
                check()?;
                util::log("[3/6] 直连扫描");
                let scanned = summary.stage(&run, "scan", || {
                    scan::run_in_window(cfg, &run, prepared, cores, tun)
                })?;
                summary.counts.scanned = scanned.len();
                cp.scanned = true;
                boundary = "checkpoint";
                cp.save(cfg, &run)?;

                check()?;
                boundary = "direct_restore";
                util::log("[4/6] 真实流量验证");
                let verified = summary.stage(&run, "verify", || {
                    verify::run_in_window(cfg, &run, &VerifyArgs::default(), cores, tun)
                })?;
                record_verified(&mut summary, &verified);
                Ok(verified)
            })?
        } else {
            check()?;
            util::log("[4/6] 真实流量验证");
            boundary = "direct_prepare";
            summary.current_stage = None;
            let verify_started = std::time::Instant::now();
            let result = verify::run_for_maintain(cfg, &run, check, |step| match step {
                verify::MaintainStep::Prepared => {
                    boundary = "verify";
                    summary.current_stage = Some("verify".into());
                    let _ = summary.write(&run);
                }
                verify::MaintainStep::Verified => {
                    boundary = "direct_restore";
                    summary.current_stage = None;
                    let _ = summary.write(&run);
                }
            });
            match result {
                Ok(verified) => {
                    record_verified(&mut summary, &verified);
                    summary.stages.push(ops::StageRecord {
                        attempt: summary.attempt,
                        name: "verify".into(),
                        status: "success".into(),
                        duration_ms: verify_started.elapsed().as_millis() as u64,
                        error: None,
                    });
                    verified
                }
                Err(err) => {
                    summary.stages.push(ops::StageRecord {
                        attempt: summary.attempt,
                        name: boundary.into(),
                        status: "failed".into(),
                        duration_ms: verify_started.elapsed().as_millis() as u64,
                        error: Some(format!("{err:#}")),
                    });
                    return Err(err);
                }
            }
        };
        let verified = cnodes_domain::node::VerifiedBatch::from_records(
            verified,
            &cfg.data["verify"]["require"],
        );
        boundary = "publish";

        check()?;
        util::log("[5/6] 手机端产物");
        let phone = summary.stage(&run, "phone", || {
            build_phone::build_checked(
                cfg,
                &run,
                &BuildPhoneArgs {
                    run: None,
                    out: cp
                        .preview
                        .then(|| run.file("phone-preview").to_string_lossy().into_owned()),
                },
                &verified,
                check,
            )
        })?;
        summary.counts.phone_nodes = phone.len();
        summary.phone_published = Some(!cp.preview);
        summary.write(&run)?;
        check()?;
        if cp.apply {
            util::write_synced(&run.file("pc-started"), &b"started"[..])?;
        }

        util::log("[6/6] 电脑订阅");
        summary.stage(&run, "pc", || {
            build_pc::build_checked(
                cfg,
                &run,
                &BuildPcArgs {
                    run: None,
                    apply: cp.apply,
                    no_prune: false,
                },
                &verified,
                check,
            )
            .map(|_| ())
        })?;
        Ok(())
    })();

    if let Err(err) = outcome {
        if summary.finished_at.is_none() {
            summary.failed_stage = Some(
                summary
                    .current_stage
                    .clone()
                    .unwrap_or_else(|| boundary.into()),
            );
            summary.finish(&run, "failed", Some(format!("{err:#}")), false);
        }
        if let Err(write) = summary.write(&run) {
            util::log(format!("!! 运行摘要写入失败：{write:#}"));
        }
        util::log(format!("!! 维护失败：{err:#}"));
        crate::metrics::persist(&run);
        return Err(err);
    }

    summary.succeed(cfg, &run, cp.apply);
    summary.write(&run)?;
    crate::metrics::persist(&run);
    if !cp.preview && cfg.get_bool("ops.auto_prune", false) {
        run_auto_prune(cfg);
    }
    util::log(format!(
        "=== 完成：{}（摘要 {}）===",
        run.path.display(),
        ops::summary_path(&run).display()
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_legacy_or_broken_checkpoint() {
        let tmp = tempfile::tempdir().unwrap();
        let run = Run {
            path: tmp.path().into(),
        };
        for (raw, msg) in [("{}", "旧版"), ("{", "损坏")] {
            fs::write(run.file("checkpoint.json"), raw).unwrap();
            assert!(Checkpoint::load(&run)
                .err()
                .unwrap()
                .to_string()
                .contains(msg));
        }
    }
    #[test]
    fn throughput_preserves_quality_policy() {
        let cfg = Config::new(crate::config::defaults(), None, ".".into());
        let mut tuned = Mode::Daily.configure(&cfg, true, None).unwrap();
        crate::config::validate(&tuned).unwrap();
        for (section, key, value) in [
            ("fetch", "workers", 24),
            ("scan", "tcp_workers", 384),
            ("scan", "handshake_workers", 128),
            ("scan", "refine_workers", 48),
            ("scan", "exit_workers", 10),
            ("scan", "exit_concurrency", 32),
            ("verify", "workers", 10),
            ("verify", "concurrency", 32),
            ("pc", "recheck_workers", 16),
        ] {
            assert_eq!(tuned.data[section][key], value);
            tuned.data[section][key] = cfg.data[section][key].clone();
        }
        assert_eq!(tuned.data, cfg.data);
    }

    #[test]
    fn checkpoint_invalidates_changed_inputs_and_expired_evidence() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut cfg = Config::new(crate::config::defaults(), None, root.path().to_owned());
        cfg.data["clash"]["exe"] = "core".into();
        cfg.data["clash"]["subscription"] = "sub".into();
        for f in ["core", "sub", "sources"] {
            fs::write(cfg.root.join(f), b"fixture")?
        }
        let run = state::new_run(&cfg, None)?;
        for f in [
            "pool.json",
            "pool-stats.json",
            "new.json",
            "sources.txt",
            "scan.json",
        ] {
            fs::write(run.file(f), b"[]")?
        }
        let mut cp = Checkpoint {
            throughput: false,
            mode: Mode::Daily,
            preview: true,
            apply: false,
            source: cfg.root.join("sources"),
            scanned: true,
            version: checkpoint::VERSION,
            fingerprint: String::new(),
            created: jiff::Timestamp::now().as_second(),
            bypass: None,
        };
        cp.save(&cfg, &run)?;
        assert_eq!(cp.fingerprint.len(), 64);
        Checkpoint::load(&run)?.valid(&cfg, &run)?;
        let mut auto = cfg.clone();
        auto.data["phone"]["token"] = "auto".into();
        let token = crate::phone_output::resolve_phone_token(&auto, true)?.unwrap();
        let mut pinned = auto.clone();
        pinned.data["phone"]["token"] = token.clone().into();
        cp.save(&pinned, &run)?;
        assert!(!fs::read_to_string(run.file("checkpoint.json"))?.contains(&token));
        assert_eq!(resume_config(&cp, auto.clone(), &run)?.data, pinned.data);
        fs::write(
            auto.path("paths.output", None)?.join(".cnodes-token"),
            "changed",
        )?;
        assert!(resume_config(&cp, auto, &run).is_err());
        cp.save(&cfg, &run)?;
        let mut summary = ops::RunSummary::new(&run, false);
        summary.mode = Some(cp.mode);
        summary.preview = true;
        summary.write(&run)?;
        assert!(resume(&cfg, None, true).is_err());
        fs::write(run.file("pc-started"), b"started")?;
        assert!(resume(&cfg, None, false).is_err());
        fs::write(run.file("scan.json"), b"changed")?;
        assert!(cp.valid(&cfg, &run).is_err());
        cp.created -= 3601;
        cp.save(&cfg, &run)?;
        assert!(cp.valid(&cfg, &run).is_err());
        Ok(())
    }

    #[test]
    fn checkpoint_accepts_bare_path_clash_exe() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut cfg = Config::new(crate::config::defaults(), None, root.path().to_owned());
        cfg.data["clash"]["exe"] = if cfg!(windows) { "cmd" } else { "sh" }.into();
        cfg.data["clash"]["subscription"] = "sub".into();
        for f in ["sub", "sources"] {
            fs::write(cfg.root.join(f), b"fixture")?
        }
        let run = state::new_run(&cfg, None)?;
        for f in ["pool.json", "pool-stats.json", "new.json", "sources.txt"] {
            fs::write(run.file(f), b"[]")?
        }
        let mut cp = Checkpoint {
            throughput: false,
            mode: Mode::Daily,
            preview: true,
            apply: false,
            source: cfg.root.join("sources"),
            scanned: false,
            version: checkpoint::VERSION,
            fingerprint: String::new(),
            created: jiff::Timestamp::now().as_second(),
            bypass: None,
        };
        cp.save(&cfg, &run)?;
        Checkpoint::load(&run)?.valid(&cfg, &run)?;
        Ok(())
    }

    #[test]
    fn outage_retry_recovers_and_preserves_non_outage_or_cancel() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        // 1) 全网断连在第 2 次恢复成功。
        let calls = AtomicUsize::new(0);
        let ok = fetch_with_outage_retry_with(2, Duration::from_millis(1), &|| Ok(()), || {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Err(sources_mod::BatchFailure::for_test(3, 5, true).into())
            } else {
                Ok(FetchStats {
                    ok: 3,
                    ..Default::default()
                })
            }
        })
        .unwrap();
        assert_eq!(ok.ok, 3);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // 2) 非 outage 失败（例如清单为空或 HTTP/内容错误）不重试。
        let calls = AtomicUsize::new(0);
        let err = fetch_with_outage_retry_with(2, Duration::from_millis(1), &|| Ok(()), || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(sources_mod::BatchFailure::for_test(3, 0, false).into())
        })
        .unwrap_err();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(err
            .downcast_ref::<sources_mod::BatchFailure>()
            .is_some_and(|f| !f.is_outage() && f.failed == 3));

        // 3) 重试耗尽仍保留 BatchFailure 计数。
        let calls = AtomicUsize::new(0);
        let err = fetch_with_outage_retry_with(2, Duration::from_millis(1), &|| Ok(()), || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(sources_mod::BatchFailure::for_test(6, 51, true).into())
        })
        .unwrap_err();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let failure = err.downcast_ref::<sources_mod::BatchFailure>().unwrap();
        assert!(failure.is_outage());
        assert_eq!((failure.failed, failure.skipped), (6, 51));

        // 4) 休眠期间收到停机信号立即中止。
        let stop = AtomicBool::new(false);
        let calls = AtomicUsize::new(0);
        let started = std::time::Instant::now();
        let err = fetch_with_outage_retry_with(
            2,
            Duration::from_secs(5),
            &|| {
                if stop.load(Ordering::SeqCst) {
                    bail!("cancelled")
                }
                Ok(())
            },
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                stop.store(true, Ordering::SeqCst);
                Err(sources_mod::BatchFailure::for_test(3, 0, true).into())
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn min_interval_skips_only_when_latest_non_preview_succeeded_and_covers_apply() -> Result<()> {
        let root = tempfile::tempdir()?;
        let cfg = Config::new(crate::config::defaults(), None, root.path().to_owned());
        let write_run = |name: &str, status: &str, preview: bool, pc_applied: bool| -> Result<()> {
            let run = state::new_run(&cfg, Some(name))?;
            let mut s = ops::RunSummary::new(&run, pc_applied);
            s.preview = preview;
            s.finish(&run, status, None, pc_applied);
            s.write(&run)?;
            std::thread::sleep(Duration::from_millis(20));
            Ok(())
        };

        // 空目录不跳过。
        assert!(recent_fresh_success(&cfg, false, Duration::from_secs(3600)).is_none());

        // 仅手机成功，不满足 --apply，但满足非 --apply。
        write_run("r1-phone", "success", false, false)?;
        assert!(recent_fresh_success(&cfg, false, Duration::from_secs(3600)).is_some());
        assert!(recent_fresh_success(&cfg, true, Duration::from_secs(3600)).is_none());

        // preview 记录不影响判定。
        write_run("r2-preview", "failed", true, false)?;
        assert!(recent_fresh_success(&cfg, false, Duration::from_secs(3600)).is_some());

        // 完整下发成功，满足 --apply。
        write_run("r3-full", "success", false, true)?;
        assert!(recent_fresh_success(&cfg, true, Duration::from_secs(3600)).is_some());

        // 最新正式运行失败，绝不跳过。
        write_run("r4-fail", "failed", false, false)?;
        assert!(recent_fresh_success(&cfg, false, Duration::from_secs(3600)).is_none());
        assert!(recent_fresh_success(&cfg, true, Duration::from_secs(3600)).is_none());
        Ok(())
    }

    #[test]
    fn auto_prune_removes_old_runs_and_protects_latest() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut cfg = Config::new(crate::config::defaults(), None, root.path().to_owned());
        cfg.data["ops"]["auto_prune"] = true.into();
        cfg.data["ops"]["keep_runs"] = 1.into();
        let old_dir = state::runs_root(&cfg).join("20200101-0000");
        let new_dir = state::runs_root(&cfg).join("20261225-1200");
        fs::create_dir_all(&old_dir)?;
        std::thread::sleep(Duration::from_millis(20));
        fs::create_dir_all(&new_dir)?;
        let old_run = Run {
            path: old_dir.clone(),
        };
        let new_run = Run {
            path: new_dir.clone(),
        };
        let mut s_old = ops::RunSummary::new(&old_run, false);
        s_old.finish(&old_run, "success", None, false);
        s_old.write(&old_run)?;
        let mut s_new = ops::RunSummary::new(&new_run, true);
        s_new.finish(&new_run, "success", None, true);
        s_new.write(&new_run)?;

        run_auto_prune_with_min_age(&cfg, 0);
        assert!(!old_dir.exists(), "过期旧运行应被自动清理");
        assert!(new_dir.exists(), "最近成功运行必须保留");
        Ok(())
    }
}
