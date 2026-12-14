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
    build_pc, build_phone, config as config_mod, geo, pool, scan, scheduler, server,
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
    /// 只读环境和订阅自检
    Doctor,
    /// 输出脱敏运行指标（JSON）
    Metrics {
        #[arg(long, conflicts_with = "last")]
        run: Option<String>,
        #[arg(long, default_value_t = 10)]
        last: usize,
    },
    /// 对比两次运行的耗时、地区和共同样本
    Compare {
        #[arg(long)]
        base: String,
        #[arg(long)]
        candidate: String,
    },
    /// 源健康报告或全量重新下载
    Sources {
        #[arg(value_parser=["status","report","check"],default_value="status")]
        action: String,
    },
    /// 最近运行和分阶段耗时
    History {
        #[arg(long, default_value_t = 10)]
        last: usize,
    },
    /// 查看项目与线上状态
    Status {
        #[arg(long, conflicts_with = "verbose")]
        json: bool,
        #[arg(long)]
        verbose: bool,
        /// 无人值守健康检查失败时返回非零
        #[arg(long)]
        check: bool,
    },
    /// 一次跑完抓取→池→扫描→验证→手机→电脑
    Maintain {
        /// 使用高并发调度。保持候选预算、复测轮数和验证规则不变
        #[arg(long)]
        throughput: bool,
        #[arg(long,default_value="daily",value_parser=["quick","daily","full","custom"])]
        mode: String,
        /// 只生成隔离预览，仍执行必要恢复
        #[arg(long, conflicts_with = "apply")]
        preview: bool,
        /// 源清单（默认 config/sources.txt）
        #[arg(long)]
        sources: Option<String>,
        /// 同时下发电脑订阅
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        run: Option<String>,
    },
    /// 续跑最近一小时内的维护检查点
    Resume {
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        apply: bool,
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

    let json_mode = matches!(command, Command::Status { json: true, .. });
    match dispatch(&cfg, command, config.as_deref()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            if json_mode {
                eprintln!("{err}");
            } else if std::env::var_os("CNODES_DEBUG").is_some() {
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
            | Command::Resume { .. }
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
        Command::Sources { action } if action == "check" => {
            let mut cfg = cfg.clone();
            cfg.data["fetch"]["backoff"] = false.into();
            cmd_fetch(&cfg, FetchArgs::default())
        }
        Command::Sources { action } => {
            sources_mod::report(cfg, action == "report");
            Ok(())
        }
        Command::Metrics { run, last } => cnodes_core::metrics::list(cfg, run.as_deref(), last),
        Command::Compare { base, candidate } => {
            cnodes_core::metrics::compare(cfg, &base, &candidate)
        }
        Command::Doctor => status::doctor(cfg),
        Command::History { last } => status::history(cfg, last),
        Command::Status {
            check,
            json,
            verbose,
        } if json || verbose => status::report(cfg, check, json, verbose),
        Command::Status { check, .. } => status::run(cfg, &StatusArgs { check }),
        Command::Resume { run, apply } => cnodes_core::pipeline::resume(cfg, run.as_deref(), apply),
        Command::Maintain {
            throughput,
            mode,
            preview,
            sources,
            apply,
            run,
        } => cnodes_core::pipeline::maintain(
            cfg,
            MaintainArgs {
                throughput,
                sources,
                apply,
                run,
            },
            {
                use cnodes_core::pipeline::Mode;
                match mode.as_str() {
                    "quick" => Mode::Quick,
                    "full" => Mode::Full,
                    "custom" => Mode::Custom,
                    _ => Mode::Daily,
                }
            },
            preview,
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
    cnodes_core::ops::manual_stage(&run, "fetch", || {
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
    })
}

fn cmd_pool(cfg: &Config, args: PoolArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("pool")));
    cnodes_core::ops::manual_stage(&run, "pool", || {
        pool::run(cfg, &run, &args)?;
        Ok(())
    })
}

fn cmd_geo(cfg: &Config, args: GeoArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("geo")));
    cnodes_core::ops::manual_stage(&run, "geo", || {
        geo::run(cfg, &run, &args)?;
        Ok(())
    })
}

fn cmd_scan(cfg: &Config, args: ScanArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("scan")));
    cnodes_core::ops::manual_stage(&run, "scan", || {
        scan::run(cfg, &run, &args)?;
        Ok(())
    })
}

fn cmd_verify(cfg: &Config, args: VerifyArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("verify")));
    cnodes_core::ops::manual_stage(&run, "verify", || {
        verify::run(cfg, &run, &args)?;
        Ok(())
    })
}

fn cmd_build_pc(cfg: &Config, args: BuildPcArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("build-pc")));
    cnodes_core::ops::manual_stage(&run, "build-pc", || {
        build_pc::build(cfg, &run, &args)?;
        Ok(())
    })
}

fn cmd_build_phone(cfg: &Config, args: BuildPhoneArgs) -> Result<()> {
    let run = state::get_run(cfg, args.run.as_deref())?;
    util::set_log(Some(&run.log_path("build-phone")));
    cnodes_core::ops::manual_stage(&run, "build-phone", || {
        build_phone::build(cfg, &run, &args)?;
        Ok(())
    })
}

fn cmd_serve(cfg: &Config, args: ServeArgs) -> Result<()> {
    server::serve(cfg, &args)
}
