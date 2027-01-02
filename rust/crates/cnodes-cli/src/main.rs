//! cnodes 命令行入口。

mod wizard;
use cnodes_runtime::maintenance_lock;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use cnodes_core::types::{
    BuildPcArgs, BuildPhoneArgs, Config, DaemonArgs, FetchArgs, GeoArgs, InitArgs, MaintainArgs,
    PoolArgs, ScanArgs, ServeArgs, StatusArgs, VerifyArgs,
};
use cnodes_core::{
    build_pc, build_phone, config as config_mod, daemon, geo, interrupt, pool, scan, scheduler,
    server, sources as sources_mod, state, status, util, verify,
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
    /// 只读脱敏诊断（无需有效配置）
    Diagnose {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// 校验强类型 v2 配置（schema_version: 2）
    Config {
        #[arg(value_parser = ["validate", "schema", "migrate"], default_value = "validate")]
        action: String,
        /// 对 migrate 执行落盘（默认只输出预览）
        #[arg(long)]
        apply: bool,
    },
    /// 恢复未完成的 TUN 或电脑端下发事务
    Recover {
        #[arg(long)]
        json: bool,
    },
    /// 只读检查旧版是否可以安全退役并输出回退演练步骤
    RetireCheck {
        #[arg(long)]
        root: Option<PathBuf>,
    },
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
        /// 不断网旁路策略（auto/interface/process/disable_tun/off）
        #[arg(long, value_parser = ["auto", "interface", "process", "disable_tun", "off"])]
        bypass: Option<String>,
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
        /// 不断网旁路策略（auto/interface/process/disable_tun/off）
        #[arg(long, value_parser = ["auto", "interface", "process", "disable_tun", "off"])]
        bypass: Option<String>,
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
        /// 访问令牌（覆盖 phone.token）
        #[arg(long)]
        token: Option<String>,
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
        /// 只输出计划与冲突检查，不执行网络、TUN 或发布操作
        #[arg(long, conflicts_with_all = ["preview", "apply"])]
        plan: bool,
        /// 机器可读 JSON 计划输出
        #[arg(long)]
        json: bool,
        /// v2 发布目标：none（只预览）、phone（只发布手机）、both（下发电脑）
        #[arg(long, conflicts_with_all=["apply","preview"],value_parser = ["none", "phone", "both"])]
        publish: Option<String>,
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
        /// 不断网旁路策略（auto/interface/process/disable_tun/off）
        #[arg(long, value_parser = ["auto", "interface", "process", "disable_tun", "off"])]
        bypass: Option<String>,
        /// 距上次正式成功维护不足 N 分钟时跳过本次执行（0 表示不跳过）
        #[arg(long, default_value_t = 0)]
        min_interval_mins: u64,
    },
    /// 启动跨平台守护模式（单进程并发 HTTP 订阅服务 + 定时维护）
    Daemon {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long, default_value = "0.0.0.0")]
        bind: String,
        /// 服务目录（默认 output/shadowrocket）
        #[arg(long)]
        dir: Option<String>,
        /// 访问令牌（覆盖 phone.token）
        #[arg(long)]
        token: Option<String>,
        /// 按小时间隔循环执行维护（默认 6.0 小时）
        #[arg(long, conflicts_with = "daily_at")]
        interval_hours: Option<f64>,
        /// 每日固定时间维护（HH:MM，本机时区）
        #[arg(long, conflicts_with = "interval_hours")]
        daily_at: Option<String>,
        /// 启动时立即执行第一轮维护
        #[arg(long, conflicts_with = "no_initial_run")]
        run_on_start: bool,
        /// 跳过首次立即运行检查（仅按周期/定时等待触发）
        #[arg(long, conflicts_with = "run_on_start")]
        no_initial_run: bool,
        /// 每轮维护同时下发电脑订阅
        #[arg(long)]
        apply: bool,
        /// 使用高并发调度
        #[arg(long)]
        throughput: bool,
        #[arg(long, default_value = "daily", value_parser = ["quick", "daily", "full", "custom"])]
        mode: String,
        /// 不断网旁路策略（auto/interface/process/disable_tun/off）
        #[arg(long, value_parser = ["auto", "interface", "process", "disable_tun", "off"])]
        bypass: Option<String>,
        /// 源清单（默认 config/sources.txt）
        #[arg(long)]
        sources: Option<String>,
        /// 最大维护轮数后优雅退出（主要用于测试与批处理）
        #[arg(long)]
        max_runs: Option<usize>,
    },
    /// 续跑最近一小时内的维护检查点
    Resume {
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        apply: bool,
    },
    /// 查看或安装无人值守计划任务
    Ops {
        #[command(subcommand)]
        command: OpsCommand,
    },
    /// 安全清理过期运行目录、手机旧版本与已完结备份（默认仅预览）
    Prune {
        /// 保留最近 N 个运行目录（另行保护最近成功维护、运行中、活跃手动阶段、有效检查点与未完结备份）
        #[arg(long, default_value_t = 20)]
        keep_runs: usize,
        /// 保留最近 N 个手机发布版本（活动版本始终保留）
        #[arg(long, default_value_t = 5)]
        keep_generations: usize,
        /// 保留最近 N 个已完结（committed/restored）的电脑下发备份（pending 与异常备份一律保留）
        #[arg(long, default_value_t = 20)]
        keep_backups: usize,
        /// 最小修改时间保护窗口（分钟），避免误删刚写入目录
        #[arg(long, default_value_t = 10)]
        min_age_mins: u64,
        /// 实际执行删除（未指定时仅预览可清理项）
        #[arg(long)]
        apply: bool,
    },
    /// 自动探测本机 Clash 环境并生成安全初始化配置
    Init {
        /// 交互确认初始化计划（需要终端）
        #[arg(long)]
        interactive: bool,
        /// 覆盖已存在的配置文件（覆盖前自动备份为 .bak）
        #[arg(long)]
        force: bool,
        /// 仅预览探测结果，不写入文件
        #[arg(long)]
        dry_run: bool,
        /// 显式指定 Clash 客户端配置目录
        #[arg(long)]
        clash_dir: Option<PathBuf>,
        /// 显式指定 mihomo 内核可执行文件路径
        #[arg(long)]
        mihomo: Option<PathBuf>,
        /// 显式指定 Country.mmdb 文件路径
        #[arg(long)]
        mmdb: Option<PathBuf>,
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
        /// 可选：从 --daily-at 起每隔 N 小时在当天重复执行一次（1–23）
        #[arg(long)]
        every_hours: Option<u32>,
        /// 计划任务维护启用高并发调度
        #[arg(long)]
        throughput: bool,
        /// 计划任务维护旁路策略（auto/interface/process/disable_tun/off）
        #[arg(long, value_parser = ["auto", "interface", "process", "disable_tun", "off"])]
        bypass: Option<String>,
        /// 计划任务距上次正式成功维护不足 N 分钟时跳过本次执行（0–1440）
        #[arg(long, default_value_t = 0)]
        min_interval_mins: u64,
    },
    /// 卸载本工具创建的计划任务
    Uninstall,
    /// 仅重启本配置的订阅任务，未安装时在前台启动
    RestartServe,
    /// 查看计划任务状态
    Status,
}

fn main() -> std::process::ExitCode {
    let Cli { config, command } = Cli::parse();
    if let Command::Diagnose { json, output } = command {
        return match cnodes_core::diagnostics::run(config.as_deref(), json, output.as_deref()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => {
                eprintln!("diagnostic_output_failed");
                ExitCode::from(3)
            }
        };
    }
    let json_name = match &command {
        Command::Status { json: true, .. } => Some("status"),
        Command::Recover { json: true } => Some("recover"),
        _ => None,
    };
    if json_name.is_some() {
        util::logs_to_stderr();
    }
    if let Command::Config { action, apply } = &command {
        return cmd_config(action, *apply, config.as_deref());
    }
    if let Command::Recover { json } = &command {
        return cmd_recover(*json, config.as_deref());
    }
    let plan_mode = matches!(command, Command::Maintain { plan: true, .. });
    if let Command::Init {
        interactive,
        force,
        dry_run,
        clash_dir,
        mihomo,
        mmdb,
    } = command
    {
        let root = std::env::var_os("CNODES_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let args = InitArgs {
            force,
            dry_run,
            clash_dir,
            mihomo,
            mmdb,
        };
        if interactive {
            return wizard::run(&root, config.as_deref(), args);
        }
        return match cnodes_core::init::run(&root, config.as_deref(), &args) {
            Ok(_) => std::process::ExitCode::SUCCESS,
            Err(err) => {
                if std::env::var_os("CNODES_DEBUG").is_some() {
                    eprintln!("{err:?}");
                } else {
                    util::log(format!("ERROR: {err:#}"));
                }
                ExitCode::from(3)
            }
        };
    }
    if plan_mode {
        let Command::Maintain {
            plan: true,
            throughput,
            publish,
            mode,
            sources,
            bypass,
            min_interval_mins,
            json,
            ..
        } = command
        else {
            unreachable!()
        };
        return cmd_maintain_plan(
            config.as_deref(),
            &mode,
            (publish.as_deref().unwrap_or("phone"), throughput),
            sources.as_deref(),
            bypass.as_deref(),
            min_interval_mins,
            json,
        );
    }
    if let Command::RetireCheck { root: Some(root) } = &command {
        let path = config
            .clone()
            .unwrap_or_else(|| root.join("config").join("settings.yaml"));
        let loaded = if config.is_some() || path.try_exists().unwrap_or(true) {
            config_mod::load(Some(&path))
        } else {
            Ok(Config::from_settings(
                cnodes_core::schema::Settings::default(),
                None,
                root.clone(),
            ))
        };
        let report = match loaded {
            Ok(cfg) => cnodes_core::retire::inspect_legacy_retirement(root, &cfg),
            Err(_) => serde_json::json!({"safe_to_retire":false,"reasons":["旧配置不可读或无效"]}),
        };
        println!("{report}");
        return ExitCode::from(if report["safe_to_retire"] == true {
            0
        } else {
            10
        });
    }
    let cfg = match config_mod::load_strict_v2(config.as_deref()) {
        Ok(cfg) => cfg,
        Err(err) => {
            if let Some(name) = json_name {
                println!(
                    "{}",
                    cnodes_core::result::CommandResult::failure(
                        name,
                        "config_error",
                        "config",
                        false,
                        &err.to_string()
                    )
                    .to_json()
                );
            } else {
                eprintln!("ERROR: {err}");
            }
            return ExitCode::from(3);
        }
    };
    if matches!(command, Command::RetireCheck { .. }) {
        let report = cnodes_core::retire::inspect_legacy_retirement(&cfg.root, &cfg);
        println!("{report}");
        return ExitCode::from(if report["safe_to_retire"] == true {
            0
        } else {
            10
        });
    }
    let json_mode = matches!(command, Command::Status { json: true, .. });
    let is_health = matches!(command, Command::Status { check: true, .. });
    match dispatch(&cfg, command, config.as_deref()) {
        Ok(code) => code,
        Err(err) => {
            use cnodes_core::result::{CommandResult, Failure};
            let code = match err.downcast_ref::<Failure>() {
                Some(Failure::Busy) => "maintenance_busy",
                Some(Failure::Recovery) => "recovery_failed",
                Some(Failure::RolledBack) => "apply_rolled_back",
                None if is_health => "unhealthy",
                None => "execution_failed",
            };
            let result = CommandResult::failure(
                "status",
                code,
                "dispatch",
                code == "maintenance_busy",
                &err.to_string(),
            );
            if json_mode {
                println!("{}", result.to_json());
            } else if std::env::var_os("CNODES_DEBUG").is_some() {
                eprintln!("{err:?}");
            } else {
                util::log(format!("ERROR: {err:#}"));
            }
            let code = result.exit_code();
            ExitCode::from(code)
        }
    }
}

fn resolve_config_path(config: Option<&std::path::Path>) -> PathBuf {
    config
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CNODES_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| {
            let root = std::env::var_os("CNODES_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            root.join("config").join("settings.yaml")
        })
}

fn cmd_recover(json: bool, config: Option<&std::path::Path>) -> ExitCode {
    let json_name = json.then_some("recover");
    let cfg = match config_mod::load_strict_v2(config) {
        Ok(cfg) => cfg,
        Err(err) => {
            if let Some(name) = json_name {
                println!(
                    "{}",
                    cnodes_core::result::CommandResult::failure(
                        name,
                        "config_error",
                        "config",
                        false,
                        &err.to_string()
                    )
                    .to_json()
                );
            } else {
                eprintln!("ERROR: {err}");
            }
            return ExitCode::from(3);
        }
    };
    let _lock = match maintenance_lock::MaintenanceLock::acquire() {
        Ok(l) => l,
        Err(e) => {
            if json {
                println!(
                    "{}",
                    cnodes_core::result::CommandResult::failure(
                        "recover",
                        "maintenance_busy",
                        "lock",
                        true,
                        &e.to_string()
                    )
                    .to_json()
                );
            } else {
                eprintln!("ERROR: {e}");
            }
            return ExitCode::from(7);
        }
    };
    let outcome = (|| -> anyhow::Result<()> {
        if let Err(tun_err) = cnodes_core::tun::recover_pending(&cfg) {
            if let Ok(state) = cnodes_core::build_pc::pending_state(&cfg) {
                match state {
                    cnodes_core::build_pc::PendingApplyState::Clean => {}
                    cnodes_core::build_pc::PendingApplyState::Pending(n) => {
                        return Err(tun_err.context(format!(
                            "另检测到 {n} 笔未完结的电脑下发事务，解决 TUN 恢复后请再次运行 cnodes recover"
                        )));
                    }
                    cnodes_core::build_pc::PendingApplyState::Corrupted(_) => {
                        return Err(tun_err.context(
                            "另检测到损坏的电脑下发事务清单（apply-journal.json），请勿删除备份目录并按 docs/RUNBOOK.md 人工核查",
                        ));
                    }
                }
            }
            return Err(tun_err);
        }
        cnodes_core::build_pc::recover_pending(&cfg)?;
        Ok(())
    })();
    match outcome {
        Ok(()) => {
            if json {
                println!(
                    "{}",
                    cnodes_core::result::CommandResult::ok(
                        "recover",
                        serde_json::json!({"recovered": true})
                    )
                    .to_json()
                );
            } else {
                println!("已完成待恢复事务检查，环境状态正常。");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if json {
                println!(
                    "{}",
                    cnodes_core::result::CommandResult::failure(
                        "recover",
                        "recovery_failed",
                        "recover",
                        false,
                        &format!("{err:#}")
                    )
                    .to_json()
                );
            } else {
                eprintln!("ERROR: 恢复未完成: {err:#}");
                eprintln!(
                    "建议：先停止计划任务/守护进程，保留备份与恢复记录不要手动删除；按上述原因核对 Clash 控制器或原配置后重试 cnodes recover，详见 docs/RUNBOOK.md#下发与回滚"
                );
            }
            ExitCode::from(10)
        }
    }
}

fn cmd_config(action: &str, apply: bool, config: Option<&std::path::Path>) -> ExitCode {
    use cnodes_core::result::CommandResult;
    if action == "schema" {
        println!(
            "{{\"schema_version\":2,\"type\":\"object\",\"required\":[\"schema_version\"],\"sections\":[\"ops\",\"paths\",\"clash\",\"temp_core\",\"geo\",\"network\",\"fetch\",\"scan\",\"verify\",\"pc\",\"phone\"]}}"
        );
        return ExitCode::SUCCESS;
    }
    if action == "migrate" {
        let path = resolve_config_path(config);
        return match config_mod::migrate_legacy_file(&path, apply) {
            Ok((changed, yaml_text)) => {
                if apply && !changed {
                    println!("配置已是 v2，未写入或创建备份");
                } else if apply {
                    println!(
                        "已迁移 {} 到 schema_version: 2，备份为 {}.v1.bak",
                        path.display(),
                        path.display()
                    );
                } else {
                    println!("{yaml_text}");
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("ERROR: 配置迁移失败: {err}");
                ExitCode::from(3)
            }
        };
    }
    let path = config
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CNODES_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| {
            let root = std::env::var_os("CNODES_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            root.join("config").join("settings.yaml")
        });
    match config_mod::load_strict_v2(Some(&path)).and_then(|c| c.settings()) {
        Ok(settings) => {
            let result = CommandResult::ok(
                "config.validate",
                serde_json::json!({
                    "path": path.display().to_string(),
                    "schema_version": settings.schema_version,
                    "phone_token": if settings.phone.token.is_empty() { "anonymous" } else { "configured" },
                    "valid": true,
                }),
            );
            println!("{}", result.to_json());
            ExitCode::SUCCESS
        }
        Err(err) => {
            let result = CommandResult::failure(
                "config.validate",
                "config_error",
                "config",
                false,
                &err.to_string(),
            );
            println!("{}", result.to_json());
            ExitCode::from(result.exit_code())
        }
    }
}

fn maintenance_mode(mode: &str) -> cnodes_core::pipeline::Mode {
    use cnodes_core::pipeline::Mode;
    match mode {
        "quick" => Mode::Quick,
        "full" => Mode::Full,
        "custom" => Mode::Custom,
        _ => Mode::Daily,
    }
}

fn cmd_maintain_plan(
    config: Option<&std::path::Path>,
    mode: &str,
    options: (&str, bool),
    sources: Option<&str>,
    bypass: Option<&str>,
    min_interval_mins: u64,
    json: bool,
) -> ExitCode {
    use cnodes_core::result::CommandResult;
    let root = std::env::var_os("CNODES_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let cfg_path = config
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CNODES_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| root.join("config").join("settings.yaml"));
    let (publish_target, throughput) = options;
    let (cfg, settings) = match config_mod::load_strict_v2(Some(&cfg_path)).and_then(|c| {
        let configured = maintenance_mode(mode).configure(&c, throughput, bypass)?;
        let s = configured.settings()?;
        Ok((configured, s))
    }) {
        Ok(pair) => pair,
        Err(err) => {
            let result =
                CommandResult::failure("maintain", "config_error", "plan", false, &err.to_string());
            if json {
                println!("{}", result.to_json());
            } else {
                eprintln!("ERROR: {}", result.error.as_ref().unwrap().message);
            }
            return ExitCode::from(result.exit_code());
        }
    };
    let mut conflicts: Vec<String> = Vec::new();
    if settings.phone.port == settings.temp_core.port {
        conflicts.push("phone.port 与 temp_core.port 冲突".to_string());
    }
    let data_dir = settings.resolve_path(
        &root,
        &cnodes_core::types::expand_vars(&settings.paths.data),
    );
    let tun_pending = data_dir.join("tun-recovery.json").exists();
    if tun_pending {
        conflicts.push("存在未完成的 tun-recovery.json，请先执行 cnodes recover".to_string());
    }
    match cnodes_core::build_pc::pending_state(&cfg) {
        Ok(cnodes_core::build_pc::PendingApplyState::Clean) => {}
        Ok(cnodes_core::build_pc::PendingApplyState::Pending(n)) => {
            conflicts.push(format!(
                "存在 {n} 笔未完结的电脑下发事务（apply-journal.json），请先执行 cnodes recover"
            ));
        }
        Ok(cnodes_core::build_pc::PendingApplyState::Corrupted(_)) => {
            conflicts.push(
                "存在损坏的 apply-journal.json，请勿删除备份目录，先停止调度并按 docs/RUNBOOK.md 人工核查恢复"
                    .to_string(),
            );
        }
        Err(_) => {
            conflicts.push(
                "无法读取备份目录核实 apply-journal.json 状态，请检查权限后按 docs/RUNBOOK.md 核查"
                    .to_string(),
            );
        }
    }
    let source_file = sources
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("config/sources.txt"));
    if !source_file.is_file() {
        conflicts.push("源清单不存在".to_string());
    }
    let budget = maintenance_mode(mode).scan_budget(settings.scan.max_profiles);
    let payload = serde_json::json!({
        "mode": mode,
        "publish_target": publish_target,
        "bypass_mode": match settings.network.bypass_mode {
            cnodes_core::schema::BypassMode::DisableTun => "disable_tun",
            cnodes_core::schema::BypassMode::Auto => "auto",
            cnodes_core::schema::BypassMode::Interface => "interface",
            cnodes_core::schema::BypassMode::Process => "process",
        },
        "throughput":throughput,
        "min_interval_mins": min_interval_mins,
        "max_profiles": budget,
        "scan_budget": budget,
        "stages": ["recover","prepare", "fetch", "pool","candidates", "scan", "verify", "phone","pc"],
        "writes_pc": publish_target=="both","publishes_phone":publish_target!="none",
        "changes_tun_possible": true,
        "tun_recovery_pending": tun_pending,
        "conflicts": conflicts,
    });
    let result = CommandResult::ok("maintain", payload);
    if json {
        println!("{}", result.to_json());
    } else {
        println!(
            "模式: {mode}，发布目标: {publish_target}，扫描预算: {}，冲突: {}",
            budget,
            conflicts.len()
        );
        for conflict in &conflicts {
            println!("- {conflict}");
        }
    }
    ExitCode::SUCCESS
}

fn dispatch(
    cfg: &Config,
    command: Command,
    config_path: Option<&std::path::Path>,
) -> Result<ExitCode> {
    let _maintenance_lock = if matches!(
        command,
        Command::Scan { .. }
            | Command::Verify { .. }
            | Command::BuildPc { .. }
            | Command::BuildPhone { .. }
            | Command::Maintain { .. }
            | Command::Resume { .. }
            | Command::Prune { apply: true, .. }
    ) {
        Some(maintenance_lock::MaintenanceLock::acquire()?)
    } else {
        None
    };
    if _maintenance_lock.is_some()
        && !matches!(
            command,
            Command::Maintain { .. } | Command::Prune { .. } | Command::BuildPhone { .. }
        )
    {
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
        )?,
        Command::Pool { run, dir, base } => cmd_pool(cfg, PoolArgs { run, dir, base })?,
        Command::Geo { run, country } => cmd_geo(cfg, GeoArgs { run, country })?,
        Command::Scan {
            run,
            country,
            all,
            no_sub,
            limit,
            bypass,
        } => cmd_scan(
            cfg,
            ScanArgs {
                run,
                country,
                all,
                no_sub,
                limit,
                bypass,
            },
        )?,
        Command::Verify {
            run,
            limit,
            diagnostics,
            bypass,
        } => cmd_verify(
            cfg,
            VerifyArgs {
                run,
                limit,
                diagnostics,
                bypass,
            },
        )?,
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
        )?,
        Command::BuildPhone { run, out } => cmd_build_phone(cfg, BuildPhoneArgs { run, out })?,
        Command::Serve {
            port,
            bind,
            dir,
            token,
        } => cmd_serve(
            cfg,
            ServeArgs {
                port,
                bind: Some(bind),
                dir,
                token,
            },
        )?,
        Command::Sources { action } if action == "check" => {
            let mut cfg = cfg.clone();
            cfg.disable_fetch_guards();
            cmd_fetch(&cfg, FetchArgs::default())?;
        }
        Command::Sources { action } => {
            sources_mod::report(cfg, action == "report");
        }
        Command::Metrics { run, last } => cnodes_core::metrics::list(cfg, run.as_deref(), last)?,
        Command::Compare { base, candidate } => {
            cnodes_core::metrics::compare(cfg, &base, &candidate)?;
        }
        Command::Doctor => status::doctor(cfg)?,
        Command::History { last } => status::history(cfg, last)?,
        Command::Status {
            check,
            json,
            verbose: _,
        } if json => {
            let snapshot = status::snapshot(cfg)?;
            println!("{snapshot}");
            if check && snapshot["healthy"] != true {
                return Ok(ExitCode::from(11));
            }
        }
        Command::Status {
            check,
            verbose: true,
            ..
        } => status::report(cfg, check, false, true)?,
        Command::Status { check, .. } => status::run(cfg, &StatusArgs { check })?,
        Command::Resume { run, apply } => {
            cnodes_core::pipeline::resume(cfg, run.as_deref(), apply)?
        }
        Command::Maintain {
            plan: _,
            json: _,
            publish,
            throughput,
            mode,
            preview: preview_flag,
            sources,
            apply: apply_flag,
            run,
            bypass,
            min_interval_mins,
        } => {
            let apply = apply_flag || publish.as_deref() == Some("both");
            let preview = preview_flag || publish.as_deref() == Some("none");
            cnodes_core::pipeline::maintain(
                cfg,
                MaintainArgs {
                    throughput,
                    sources,
                    apply,
                    run,
                    bypass,
                    min_interval_mins,
                },
                maintenance_mode(&mode),
                preview,
            )?
        }
        Command::Daemon {
            port,
            bind,
            dir,
            token,
            interval_hours,
            daily_at,
            run_on_start,
            no_initial_run,
            apply,
            throughput,
            mode,
            bypass,
            sources,
            max_runs,
        } => {
            let shutdown = Arc::new(daemon::ShutdownSignal::new());
            let sig = Arc::clone(&shutdown);
            let _hook_guard = interrupt::PersistentHookGuard;
            if !interrupt::set_persistent_hook(move |_| {
                let first = sig.trigger();
                if !first {
                    return false;
                }
                util::log("收到停机信号，正在优雅停止守护服务...");
                true
            }) {
                bail!("无法安装守护模式停机信号处理器");
            }
            let daemon_args = DaemonArgs {
                serve: ServeArgs {
                    port,
                    bind: Some(bind),
                    dir,
                    token,
                },
                interval_hours,
                daily_at,
                run_on_start,
                no_initial_run,
                apply,
                throughput,
                mode,
                bypass,
                sources,
                max_runs,
            };
            let interrupted = daemon::run_with_lock(cfg, &daemon_args, shutdown, || {
                maintenance_lock::MaintenanceLock::acquire()
            })?;
            return Ok(if interrupted {
                ExitCode::from(130)
            } else {
                ExitCode::SUCCESS
            });
        }
        Command::Ops { command } => cmd_ops(cfg, command, config_path)?,
        Command::Prune {
            keep_runs,
            keep_generations,
            keep_backups,
            min_age_mins,
            apply,
        } => cmd_prune(
            cfg,
            cnodes_core::ops::PruneArgs {
                keep_runs,
                keep_generations,
                keep_backups,
                apply,
                min_age_secs: min_age_mins.saturating_mul(60),
            },
        )?,
        Command::Diagnose { .. } | Command::Init { .. } => unreachable!("Init 已在加载配置前处理"),
        Command::Config { .. } => unreachable!("Config 已在加载配置前处理"),
        Command::Recover { .. } => unreachable!("Recover 已提前处理"),
        Command::RetireCheck { .. } => unreachable!("RetireCheck 已提前处理"),
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_prune(cfg: &Config, args: cnodes_core::ops::PruneArgs) -> Result<()> {
    let report = cnodes_core::ops::prune(cfg, &args)?;
    let mode = if report.applied {
        "已清理"
    } else {
        "预览（未删除）"
    };
    let print_cat = |label: &str, cat: &cnodes_core::ops::PruneCategory| {
        let count = if report.applied {
            cat.removed
        } else {
            cat.candidates.len()
        };
        let action = if report.applied { "已删" } else { "待删" };
        util::log(format!(
            "  {label}：保留 {}，受保护 {}，{action} {}（{}）",
            cat.kept,
            cat.protected,
            count,
            util::human_bytes(cat.bytes)
        ));
        for err in &cat.failed {
            util::log(format!("  !! {label}清理失败：{err}"));
        }
    };
    util::log(format!("== 磁盘清理{mode} =="));
    print_cat("运行目录", &report.runs);
    print_cat("手机版本", &report.generations);
    print_cat("电脑备份", &report.backups);
    if !report.applied && report.total_candidates() > 0 {
        util::log(format!(
            "共 {} 项可清理，预计释放 {}；确认无误后附加 --apply 执行。",
            report.total_candidates(),
            util::human_bytes(report.total_bytes())
        ));
    }
    if report.total_failed() > 0 {
        bail!(
            "有 {} 项清理失败，请检查文件占用或权限",
            report.total_failed()
        );
    }
    Ok(())
}

fn cmd_ops(cfg: &Config, command: OpsCommand, config_path: Option<&std::path::Path>) -> Result<()> {
    match command {
        OpsCommand::RestartServe => {
            let started = {
                let _lock = maintenance_lock::MaintenanceLock::acquire()?;
                scheduler::restart_serve(cfg)?
            };
            if !started {
                util::log("未安装订阅任务，前台启动服务，按 Ctrl+C 停止");
                return cnodes_core::server::serve(cfg, &ServeArgs::default());
            }
            for _ in 0..10 {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if status::phone_http(cfg).unwrap_or(false) {
                    util::log("手机订阅服务已启动，HTTP 内容与活动版本一致");
                    return Ok(());
                }
            }
            anyhow::bail!("已请求启动任务，但未确认订阅内容，请检查活动版本与服务日志")
        }
        OpsCommand::Install {
            apply,
            daily_at,
            every_hours,
            throughput,
            bypass,
            min_interval_mins,
        } => {
            let _lock = maintenance_lock::MaintenanceLock::acquire()?;
            scheduler::install(
                cfg,
                &scheduler::InstallOptions {
                    apply,
                    daily_at: &daily_at,
                    every_hours,
                    throughput,
                    bypass: bypass.as_deref(),
                    min_interval_mins,
                    config_path: config_path.or(cfg.source.as_deref()),
                },
            )?;
            Ok(())
        }
        OpsCommand::Uninstall => {
            let _lock = maintenance_lock::MaintenanceLock::acquire()?;
            scheduler::uninstall(cfg)
        }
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
