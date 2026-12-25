//! 持锁维护编排。仅复用输入一致的候选池或扫描结果。
use crate::{
    build_pc, build_phone, ops, pool, scan, sources as sources_mod, state, types::*, util, verify,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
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
    fn configure(self, cfg: &Config, throughput: bool, bypass: Option<&str>) -> Result<Config> {
        let mut cfg = cfg.clone();
        if throughput {
            // Only scheduling limits change. Keep budgets, deadlines and eligibility intact.
            cfg.data["fetch"]["workers"] = 24.into();
            cfg.data["scan"]["tcp_workers"] = 256.into();
            cfg.data["scan"]["handshake_workers"] = 96.into();
            cfg.data["scan"]["refine_workers"] = 32.into();
            cfg.data["scan"]["exit_workers"] = 10.into();
            cfg.data["scan"]["exit_concurrency"] = 32.into();
            cfg.data["verify"]["workers"] = 10.into();
            cfg.data["verify"]["concurrency"] = 24.into();
            cfg.data["pc"]["recheck_workers"] = 10.into();
        }
        if let Some(bypass) = bypass {
            crate::config::validate_bypass_mode(bypass)?;
            cfg.data["network"]["bypass_mode"] = serde_json::json!(bypass);
        }
        if self == Self::Full {
            cfg.data["fetch"]["backoff"] = false.into();
            cfg.data["fetch"]["outage_guard"] = false.into();
            cfg.data["fetch"]["total_timeout_ms"] = 0.into();
        }
        if self == Self::Quick {
            cfg.data["scan"]["max_profiles"] =
                serde_json::json!(cfg.get_i64("scan.max_profiles", 6144).clamp(1, 1024));
        }
        Ok(cfg)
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
        created: chrono::Utc::now().timestamp(),
        scanned: false,
        version: checkpoint::VERSION,
        fingerprint: String::new(),
        bypass: args.bypass,
    };
    execute(&cfg, run, cp, false, &check)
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
        util::log("高并发调度：下载 24，TCP 256，握手 96，复测 32，出口 10（直连 32），验证 10（直连 24），电脑复核 10");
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
            let fetched = summary.stage(&run, "fetch", || {
                sources_mod::fetch_all_until(cfg, &items, &run.file("sources"), None, &|| {
                    check().is_err()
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
                        chrono::Utc::now().timestamp_millis()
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
        let cfg = Config {
            root: ".".into(),
            source: None,
            data: crate::config::defaults(),
        };
        let mut tuned = Mode::Daily.configure(&cfg, true, None).unwrap();
        crate::config::validate(&tuned).unwrap();
        for (section, key, value) in [
            ("fetch", "workers", 24),
            ("scan", "tcp_workers", 256),
            ("scan", "handshake_workers", 96),
            ("scan", "refine_workers", 32),
            ("scan", "exit_workers", 10),
            ("scan", "exit_concurrency", 32),
            ("verify", "workers", 10),
            ("verify", "concurrency", 24),
            ("pc", "recheck_workers", 10),
        ] {
            assert_eq!(tuned.data[section][key], value);
            tuned.data[section][key] = cfg.data[section][key].clone();
        }
        assert_eq!(tuned.data, cfg.data);
    }

    #[test]
    fn checkpoint_invalidates_changed_inputs_and_expired_evidence() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut cfg = Config {
            root: root.path().to_owned(),
            source: None,
            data: crate::config::defaults(),
        };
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
            created: chrono::Utc::now().timestamp(),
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
        let mut cfg = Config {
            root: root.path().to_owned(),
            source: None,
            data: crate::config::defaults(),
        };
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
            created: chrono::Utc::now().timestamp(),
            bypass: None,
        };
        cp.save(&cfg, &run)?;
        Checkpoint::load(&run)?.valid(&cfg, &run)?;
        Ok(())
    }
}
