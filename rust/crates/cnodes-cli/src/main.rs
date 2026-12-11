//! cnodes 命令行入口（Rust 对等实现）。

mod maintenance_lock;

use std::path::PathBuf;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use cnodes_core::types::{
    BuildPcArgs, BuildPhoneArgs, Config, FetchArgs, GeoArgs, MaintainArgs, PoolArgs, ScanArgs,
    ServeArgs, StatusArgs, VerifyArgs,
};
use cnodes_core::{
    build_pc, build_phone, config as config_mod, geo, ops, pool, scan, scheduler, server,
    sources as sources_mod, state, status, util, verify,
};

#[derive(Debug, Parser)]
#[command(
    name = "cnodes",
    version,
    about = "免费节点流水线：抓取 → 解析 → 扫描 → 验证 → 电脑/手机下发"
)]
struct Cli {
    /// 配置文件路径（默认 config/settings.yaml）
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// 下载全部免费订阅源
    Fetch {
        /// 运行目录名（默认新建）
        #[arg(long)]
        run: Option<String>,
        /// 源清单（默认 config/sources.txt）
        #[arg(long)]
        sources: Option<String>,
        #[arg(long)]
        workers: Option<usize>,
    },
    /// 解析源并合并候选池
    Pool {
        /// 运行目录名（默认最近一次）
        #[arg(long)]
        run: Option<String>,
        /// 源目录（默认运行目录下 sources/）
        #[arg(long)]
        dir: Option<String>,
        /// 历史基础池（默认 data/pools/base.json）
        #[arg(long)]
        base: Option<String>,
    },
    /// 标注服务器所在国（按国家筛选前使用）
    Geo {
        #[arg(long)]
        run: Option<String>,
        /// 统计并提示该国家候选数，如 HK
        #[arg(long)]
        country: Option<String>,
    },
    /// 直连扫描（TCP + 握手 + 出口）
    Scan {
        #[arg(long)]
        run: Option<String>,
        /// 只扫服务器位于该国的候选（需先 geo）
        #[arg(long)]
        country: Option<String>,
        /// 扫描全池并跳过默认扫描预算
        #[arg(long)]
        all: bool,
        /// 不测试当前订阅里的节点
        #[arg(long)]
        no_sub: bool,
        /// 限制候选数量（调试用）
        #[arg(long, default_value_t = 0)]
        limit: usize,
    },
    /// 真实流量验证
    Verify {
        #[arg(long)]
        run: Option<String>,
        #[arg(long, default_value_t = 0)]
        limit: usize,
        /// 同时请求未列入 verify.require 的诊断站点
        #[arg(long)]
        diagnostics: bool,
    },
    /// 构建电脑订阅（默认 dry-run）
    BuildPc {
        #[arg(long)]
        run: Option<String>,
        /// 写入线上订阅并热加载
        #[arg(long)]
        apply: bool,
        /// 下发后不做全量延迟复核
        #[arg(long)]
        no_prune: bool,
    },
    /// 生成手机端二维码与订阅
    BuildPhone {
        #[arg(long)]
        run: Option<String>,
        /// 发布根目录（默认 output/shadowrocket）
        #[arg(long)]
        out: Option<String>,
    },
    /// 启动订阅 HTTP 服务
    Serve {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long, default_value = "0.0.0.0")]
        bind: String,
        /// 服务目录（默认 output/shadowrocket）
        #[arg(long)]
        dir: Option<String>,
    },
    /// 查看项目与线上状态
    Status {
        /// 无人值守健康检查失败时返回非零
        #[arg(long)]
        check: bool,
    },
    /// 一次跑完抓取→池→扫描→验证→手机→电脑
    Maintain {
        /// 源清单（默认 config/sources.txt）
        #[arg(long)]
        sources: Option<String>,
        /// 同时下发电脑订阅
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        run: Option<String>,
    },
    /// 安装、卸载或查看无人值守计划任务
    Ops {
        #[command(subcommand)]
        command: OpsCommand,
    },
}

#[derive(Debug, Subcommand)]
enum OpsCommand {
    /// 安装每日维护任务与登录时订阅服务任务
    Install {
        /// 每日维护一并下发电脑订阅
        #[arg(long)]
        apply: bool,
        /// 每日维护时间（HH:MM，本机时区）
        #[arg(long, default_value = "03:17")]
        daily_at: String,
    },
    /// 卸载本工具创建的计划任务
    Uninstall,
    /// 查看计划任务状态
    Status,
}

fn main() -> std::process::ExitCode {
    let Cli { config, command } = Cli::parse();
    let cfg = match config_mod::load(config.as_deref()) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("ERROR: {err}");
            return std::process::ExitCode::FAILURE;
        }
    };

    match dispatch(&cfg, command, config.as_deref()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            if std::env::var_os("CNODES_DEBUG").is_some() {
                eprintln!("{err:?}");
            } else {
                util::log(format!("ERROR: {err}"));
            }
            std::process::ExitCode::FAILURE
        }
    }
}

fn dispatch(cfg: &Config, command: Command, config_path: Option<&std::path::Path>) -> Result<()> {
    let _maintenance_lock = if matches!(
        command,
        Command::Scan { .. }
            | Command::Verify { .. }
            | Command::BuildPc { .. }
            | Command::Maintain { .. }
    ) {
        Some(maintenance_lock::MaintenanceLock::acquire()?)
    } else {
        None
    };
    if _maintenance_lock.is_some() && !matches!(command, Command::Maintain { .. }) {
        cnodes_core::tun::recover_pending(cfg)?;
    }
    match command {
        Command::Fetch {
            run,
            sources,
            workers,
        } => cmd_fetch(
            cfg,
            FetchArgs {
                run,
                sources,
                workers,
            },
        ),
        Command::Pool { run, dir, base } => cmd_pool(cfg, PoolArgs { run, dir, base }),
        Command::Geo { run, country } => cmd_geo(cfg, GeoArgs { run, country }),
        Command::Scan {
            run,
            country,
            all,
            no_sub,
            limit,
        } => cmd_scan(
            cfg,
            ScanArgs {
                run,
                country,
                all,
                no_sub,
                limit,
            },
        ),
        Command::Verify {
            run,
            limit,
            diagnostics,
        } => cmd_verify(
            cfg,
            VerifyArgs {
                run,
                limit,
                diagnostics,
            },
        ),
        Command::BuildPc {
            run,
            apply,
            no_prune,
        } => cmd_build_pc(
            cfg,
            BuildPcArgs {
                run,
                apply,
                no_prune,
            },
        ),
        Command::BuildPhone { run, out } => cmd_build_phone(cfg, BuildPhoneArgs { run, out }),
        Command::Serve { port, bind, dir } => cmd_serve(
            cfg,
            ServeArgs {
                port,
                bind: Some(bind),
                dir,
            },
        ),
        Command::Status { check } => status::run(cfg, &StatusArgs { check }),
        Command::Maintain {
            sources,
            apply,
            run,
        } => cmd_maintain(
            cfg,
            MaintainArgs {
                sources,
                apply,
                run,
            },
        ),
        Command::Ops { command } => cmd_ops(cfg, command, config_path),
    }
}

fn cmd_ops(cfg: &Config, command: OpsCommand, config_path: Option<&std::path::Path>) -> Result<()> {
    match command {
        OpsCommand::Install { apply, daily_at } => {
            scheduler::install(cfg, apply, &daily_at, config_path.or(cfg.source.as_deref()))?;
            Ok(())
        }
        OpsCommand::Uninstall => scheduler::uninstall(cfg),
        OpsCommand::Status => {
            let text = scheduler::status(cfg)?;
            if text.is_empty() {
                util::log("未找到计划任务");
            } else {
                for line in text.lines() {
                    util::log(line);
                }
            }
            Ok(())
        }
    }
}

fn sources_file(cfg: &Config, given: Option<&str>) -> PathBuf {
    match given {
        Some(path) => PathBuf::from(path),
        None => cfg.root.join("config").join("sources.txt"),
    }
}

fn cmd_fetch(cfg: &Config, args: FetchArgs) -> Result<()> {
    let run = state::new_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("fetch")));
    let src_file = sources_file(cfg, args.sources.as_deref());
    if !src_file.exists() {
        bail!("源清单不存在：{}", src_file.display());
    }
    std::fs::copy(&src_file, run.file("sources.txt"))?;
    let items = sources_mod::load_sources(&src_file);
    util::log(format!("运行 {}：{} 个源", run.name(), items.len()));
    sources_mod::fetch_all(cfg, &items, &run.file("sources"), args.workers)?;
    util::log(format!("完成：{}", run.path.display()));
    Ok(())
}

fn cmd_pool(cfg: &Config, args: PoolArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("pool")));
    pool::run(cfg, &run, &args)?;
    Ok(())
}

fn cmd_geo(cfg: &Config, args: GeoArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("geo")));
    geo::run(cfg, &run, &args)?;
    Ok(())
}

fn cmd_scan(cfg: &Config, args: ScanArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("scan")));
    scan::run(cfg, &run, &args)?;
    Ok(())
}

fn cmd_verify(cfg: &Config, args: VerifyArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("verify")));
    verify::run(cfg, &run, &args)?;
    Ok(())
}

fn cmd_build_pc(cfg: &Config, args: BuildPcArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("build-pc")));
    build_pc::build(cfg, &run, &args)?;
    Ok(())
}

fn cmd_build_phone(cfg: &Config, args: BuildPhoneArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("build-phone")));
    build_phone::build(cfg, &run, &args)?;
    Ok(())
}

fn cmd_serve(cfg: &Config, args: ServeArgs) -> Result<()> {
    server::serve(cfg, &args)
}

fn cmd_maintain(cfg: &Config, args: MaintainArgs) -> Result<()> {
    let run = state::new_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("maintain")));
    util::log(format!("=== 维护运行 {} ===", run.name()));

    let mut summary = ops::RunSummary::new(&run, args.apply);
    let outcome = (|| -> Result<()> {
        // 上次下发若停在 pending，先恢复线上文件与旧 runtime；失败也要留下摘要。
        summary.stage(&run, "recover", || {
            cnodes_core::tun::recover_pending(cfg)?;
            build_pc::recover_pending(cfg)
        })?;

        let src_file = sources_file(cfg, args.sources.as_deref());
        let items = summary.stage(&run, "prepare", || {
            if !src_file.exists() {
                bail!("源清单不存在：{}", src_file.display());
            }
            std::fs::copy(&src_file, run.file("sources.txt"))?;
            Ok(sources_mod::load_sources(&src_file))
        })?;

        util::log(format!("[1/6] 下载 {} 个源", items.len()));
        let fetched = summary.stage(&run, "fetch", || {
            sources_mod::fetch_all(cfg, &items, &run.file("sources"), None)
        })?;
        summary.counts.fetched_ok = fetched.ok;
        summary.counts.fetched_fail = fetched.fail;
        summary.counts.fetched_bytes = fetched.bytes;

        util::log("[2/6] 解析候选池");
        let pool_info =
            summary.stage(&run, "pool", || pool::run(cfg, &run, &PoolArgs::default()))?;
        summary.counts.pool_new = pool_info.new;
        summary.counts.pool_union = pool_info.union;

        util::log("[3/6] 直连扫描");
        let scanned = summary.stage(&run, "scan", || scan::run(cfg, &run, &ScanArgs::default()))?;
        summary.counts.scanned = scanned.len();

        util::log("[4/6] 真实流量验证");
        let verified = summary.stage(&run, "verify", || {
            verify::run(cfg, &run, &VerifyArgs::default())
        })?;
        summary.counts.verified = verified.len();
        summary.counts.https_ok = verified
            .iter()
            .filter(|node| util::https_verified(node))
            .count();

        util::log("[5/6] 手机端产物");
        let phone = summary.stage(&run, "phone", || {
            build_phone::build(cfg, &run, &BuildPhoneArgs::default())
        })?;
        summary.counts.phone_nodes = phone.len();

        util::log("[6/6] 电脑订阅");
        summary.stage(&run, "pc", || {
            build_pc::build(
                cfg,
                &run,
                &BuildPcArgs {
                    run: None,
                    apply: args.apply,
                    no_prune: false,
                },
            )
            .map(|_| ())
        })?;
        Ok(())
    })();

    if let Err(err) = outcome {
        if summary.finished_at.is_none() {
            summary.finish(&run, "failed", Some(format!("{err:#}")), false);
        }
        if let Err(write) = summary.write(&run) {
            util::log(format!("!! 运行摘要写入失败：{write:#}"));
        }
        util::log(format!("!! 维护失败：{err:#}"));
        return Err(err);
    }

    summary.succeed(cfg, &run, args.apply);
    summary.write(&run)?;
    util::log(format!(
        "=== 完成：{}（摘要 {}）===",
        run.path.display(),
        ops::summary_path(&run).display()
    ));
    Ok(())
}
