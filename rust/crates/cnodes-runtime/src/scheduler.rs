//! Windows 计划任务：定时维护与订阅服务持久化。
//!
//! 只管理本工具生成的 `cnodes-*` 任务，不修改其他任务或按进程名停止服务。

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use cnodes_domain::types::Config;
use cnodes_domain::util::log;

pub const DEFAULT_PREFIX: &str = "cnodes";
const TASK_LOG_LIMIT: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Installed {
    pub tasks: Vec<String>,
    pub directory: PathBuf,
}

#[derive(Debug, Default, Clone)]
pub struct InstallOptions<'a> {
    pub apply: bool,
    pub daily_at: &'a str,
    pub every_hours: Option<u32>,
    pub throughput: bool,
    pub bypass: Option<&'a str>,
    pub min_interval_mins: u64,
    pub config_path: Option<&'a Path>,
}

#[derive(Debug, Default, Clone, Copy)]
struct MaintainFlags<'a> {
    apply: bool,
    throughput: bool,
    bypass: Option<&'a str>,
    min_interval_mins: u64,
}

impl<'a> MaintainFlags<'a> {
    fn from_opts(opts: &'a InstallOptions<'a>, normalized_bypass: Option<&'a str>) -> Self {
        Self {
            apply: opts.apply,
            throughput: opts.throughput,
            bypass: normalized_bypass,
            min_interval_mins: opts.min_interval_mins,
        }
    }
}

pub fn install(cfg: &Config, opts: &InstallOptions<'_>) -> Result<Installed> {
    ensure_windows()?;
    let times = daily_schedule_times(opts.daily_at, opts.every_hours)?;
    let normalized_bypass = match opts.bypass {
        Some(raw) => {
            crate::runtime_cfg::validate_bypass_mode(raw)?;
            Some(raw.trim().to_ascii_lowercase())
        }
        None => None,
    };
    if opts.min_interval_mins > 1440 {
        bail!(
            "--min-interval-mins 应在 0 到 1440 之间：{}",
            opts.min_interval_mins
        );
    }
    let flags = MaintainFlags::from_opts(opts, normalized_bypass.as_deref());
    let prefix = task_prefix(cfg)?;
    let dir = cfg.path("paths.data", Some("data"))?.join("ops");
    std::fs::create_dir_all(&dir)?;

    manage(cfg, "install", flags, &times, opts.config_path)?;
    let tasks = vec![format!("{prefix}-maintain"), format!("{prefix}-serve")];
    let mut extras = Vec::new();
    if opts.apply {
        extras.push("含电脑下发".to_string());
    }
    if opts.throughput {
        extras.push("高并发".to_string());
    }
    if let Some(ref mode) = normalized_bypass {
        extras.push(format!("bypass={mode}"));
    }
    if opts.min_interval_mins > 0 {
        extras.push(format!("防抖 {} 分钟", opts.min_interval_mins));
    }
    let suffix = if extras.is_empty() {
        String::new()
    } else {
        format!(" [{}]", extras.join("，"))
    };
    if let Some(hours) = opts.every_hours.filter(|_| times.len() > 1) {
        log(format!(
            "已安装计划任务 {}（每日 {} 起每 {} 小时：{}）{}及 {}",
            tasks[0],
            times[0],
            hours,
            times.join("、"),
            suffix,
            tasks[1]
        ));
    } else {
        log(format!(
            "已安装计划任务 {}（每日 {}）{}及 {}",
            tasks[0], times[0], suffix, tasks[1]
        ));
    }
    Ok(Installed {
        tasks,
        directory: dir,
    })
}

pub fn uninstall(cfg: &Config) -> Result<()> {
    manage(
        cfg,
        "uninstall",
        MaintainFlags::default(),
        &[],
        cfg.source.as_deref(),
    )?;
    log("计划任务与生成的启动脚本已卸载");
    Ok(())
}

pub fn restart_serve(cfg: &Config) -> Result<bool> {
    match manage(
        cfg,
        "restart",
        MaintainFlags::default(),
        &[],
        cfg.source.as_deref(),
    )?
    .as_str()
    {
        "missing" => Ok(false),
        "started" => Ok(true),
        other => bail!("无法确认服务任务状态：{other}"),
    }
}

const MANAGEMENT: &str = include_str!("scheduler.ps1");
// 双层保护引号包裹 target，防止路径含括号、& 或空格时被 cmd.exe /c 剥离引号导致解析失败。
const SILENT_VBS: &str = "Option Explicit\n\
' Hidden launcher used by the cnodes scheduled-task scripts.\n\
' Runs the given .cmd through cmd.exe with no console window and returns its exit code.\n\
Dim fso, sh, target, quote, cmdExe, cmdLine, rc\n\
If WScript.Arguments.Count < 1 Then WScript.Quit 2\n\
Set fso = CreateObject(\"Scripting.FileSystemObject\")\n\
Set sh = CreateObject(\"WScript.Shell\")\n\
target = WScript.Arguments(0)\n\
If Not fso.FileExists(target) Then WScript.Quit 2\n\
quote = Chr(34)\n\
cmdExe = sh.ExpandEnvironmentStrings(\"%ComSpec%\")\n\
cmdLine = quote & cmdExe & quote & \" /c \" & quote & quote & target & quote & quote\n\
sh.Environment(\"Process\")(\"CNODES_SILENT\") = \"1\"\n\
rc = sh.Run(cmdLine, 0, True)\n\
WScript.Quit rc\n";

// 兼容已安装的旧版单层引号 cnodes-silent.vbs（将在下次 ops install 时自动升级）。
const LEGACY_SILENT_VBS: &str = "Option Explicit\n\
' Hidden launcher used by the cnodes scheduled-task scripts.\n\
' Runs the given .cmd through cmd.exe with no console window and returns its exit code.\n\
Dim fso, sh, target, quote, cmdExe, cmdLine, rc\n\
If WScript.Arguments.Count < 1 Then WScript.Quit 2\n\
Set fso = CreateObject(\"Scripting.FileSystemObject\")\n\
Set sh = CreateObject(\"WScript.Shell\")\n\
target = WScript.Arguments(0)\n\
If Not fso.FileExists(target) Then WScript.Quit 2\n\
quote = Chr(34)\n\
cmdExe = sh.ExpandEnvironmentStrings(\"%ComSpec%\")\n\
cmdLine = quote & cmdExe & quote & \" /c \" & quote & target & quote\n\
sh.Environment(\"Process\")(\"CNODES_SILENT\") = \"1\"\n\
rc = sh.Run(cmdLine, 0, True)\n\
WScript.Quit rc\n";

fn cmd_escape(path: &Path) -> Result<String> {
    let raw = path.display().to_string();
    if raw.contains(['\r', '\n', '"']) {
        bail!("路径包含无法安全写入计划任务脚本的字符：{raw}");
    }
    Ok(raw.replace('%', "%%"))
}

fn is_windows_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// 规范化 Windows 盘符路径：盘符字母统一大写，分隔符统一为 `\`；
/// Linux 绝对路径与相对路径保持原样。
fn normalize_windows_drive_path(path: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if !is_windows_drive_prefix(raw) {
        return path.to_path_buf();
    }
    let mut out = String::with_capacity(raw.len());
    out.push(raw.as_bytes()[0].to_ascii_uppercase() as char);
    out.push(':');
    for ch in raw[2..].chars() {
        if ch == '/' {
            out.push('\\');
        } else {
            out.push(ch);
        }
    }
    PathBuf::from(out)
}

fn normalize_task_config_path(root: &Path, config: Option<&Path>) -> Option<PathBuf> {
    config.map(|path| {
        let abs = if path.is_absolute() {
            std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
        } else if path.to_str().is_some_and(is_windows_drive_prefix) {
            path.to_path_buf()
        } else {
            std::path::absolute(path).unwrap_or_else(|_| root.join(path))
        };
        normalize_windows_drive_path(&abs)
    })
}

fn task_plan(
    cfg: &Config,
    mode: &str,
    flags: MaintainFlags<'_>,
    times: &[String],
    config: Option<&Path>,
) -> Result<String> {
    let prefix = task_prefix(cfg)?;
    let root = normalize_windows_drive_path(&cfg.root);
    let dir = normalize_windows_drive_path(&cfg.path("paths.data", Some("data"))?.join("ops"));
    let abs_config = normalize_task_config_path(&root, config);
    let escaped_root = cmd_escape(&root)?;
    let cmd_path = normalize_windows_drive_path(&root.join("cnodes.cmd"));
    let escaped_cmd = cmd_escape(&cmd_path)?;
    let escaped_cfg = abs_config.as_deref().map(cmd_escape).transpose()?;
    let mut items = Vec::new();
    for kind in ["serve", "maintain"] {
        let log = normalize_windows_drive_path(&dir.join(format!("{kind}-task.log")));
        let script_path = normalize_windows_drive_path(&dir.join(format!("{kind}-task.cmd")));
        let escaped_log = cmd_escape(&log)?;
        let script = |item_flags: MaintainFlags<'_>| {
            let effective = if kind == "maintain" {
                item_flags
            } else {
                MaintainFlags::default()
            };
            task_script_escaped(
                &escaped_root,
                &escaped_cmd,
                kind,
                effective,
                escaped_cfg.as_deref(),
                &escaped_log,
            )
            .replace('\n', "\r\n")
        };
        let alternate = MaintainFlags {
            apply: !flags.apply,
            ..flags
        };
        let mut legacy_texts = Vec::new();
        let mut legacy_configs: Vec<Option<&Path>> = Vec::new();
        if let Some(cfg_abs) = abs_config.as_deref() {
            legacy_configs.push(Some(cfg_abs));
            if config != Some(cfg_abs) {
                legacy_configs.push(config);
            }
        } else {
            legacy_configs.push(None);
        }
        for flag in [flags.apply, !flags.apply] {
            for legacy_cfg in &legacy_configs {
                let legacy_guard = silent_guard_task_script(
                    &root,
                    kind,
                    kind == "maintain" && flag,
                    *legacy_cfg,
                    &log,
                )
                .replace('\n', "\r\n");
                legacy_texts.push(legacy_guard);
                // 若旧脚本使用未转义路径或相对 --config，保留在 legacy_texts 中兼容卸载/升级。
                let legacy_sync = task_script(
                    &root,
                    kind,
                    MaintainFlags {
                        apply: kind == "maintain" && flag,
                        ..MaintainFlags::default()
                    },
                    *legacy_cfg,
                    &log,
                )
                .replace('\n', "\r\n");
                if legacy_sync != script(flags) && !legacy_texts.contains(&legacy_sync) {
                    legacy_texts.push(legacy_sync);
                }
            }
        }
        let script_pattern = if kind == "maintain" {
            maintain_script_pattern(
                &escaped_root,
                &escaped_cmd,
                escaped_cfg.as_deref(),
                &escaped_log,
            )
        } else {
            serve_script_pattern(
                &escaped_root,
                &escaped_cmd,
                escaped_cfg.as_deref(),
                &escaped_log,
            )
        };
        let item = serde_json::json!({
            "name": format!("{prefix}-{kind}"),
            "kind": kind,
            "path": script_path,
            "text": script(flags),
            "alternate": script(alternate),
            "legacy_texts": legacy_texts,
            "script_pattern": script_pattern,
        });
        items.push(item);
        if mode == "restart" {
            break;
        }
    }
    let vbs_path = normalize_windows_drive_path(&dir.join("cnodes-silent.vbs"));
    Ok(serde_json::json!({
        "mode": mode,
        "root": root,
        "time": times.first().map(String::as_str).unwrap_or(""),
        "times": times,
        "all_task_names": [format!("{prefix}-serve"), format!("{prefix}-maintain")],
        "vbs_path": vbs_path,
        "vbs_text": SILENT_VBS,
        "legacy_vbs_texts": [LEGACY_SILENT_VBS],
        "items": items,
    })
    .to_string())
}

fn manage(
    cfg: &Config,
    mode: &str,
    flags: MaintainFlags<'_>,
    times: &[String],
    config: Option<&Path>,
) -> Result<String> {
    ensure_windows()?;
    let plan = task_plan(cfg, mode, flags, times, config)?;
    run_with_plan(MANAGEMENT, &plan)
}

pub fn status(cfg: &Config) -> Result<String> {
    ensure_windows()?;
    let prefix = task_prefix(cfg)?;
    let names = [format!("{prefix}-serve"), format!("{prefix}-maintain")];
    run_powershell(&status_command(&names))
}

fn status_command(names: &[String]) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         foreach ($n in @({})) {{\n\
           $t = Get-ScheduledTask -TaskName $n -ErrorAction SilentlyContinue\n\
           if ($null -eq $t) {{ Write-Output \"$n : MISSING\" }}\n\
           else {{ $i = Get-ScheduledTaskInfo -TaskName $n; Write-Output (\"{{0}} : {{1}}; last={{2:o}}; result={{3}}\" -f $n, $t.State, $i.LastRunTime, $i.LastTaskResult) }}\n\
         }}",
        names
            .iter()
            .map(ps_quote)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

pub fn normalize_time(raw: &str) -> Result<String> {
    let mut parts = raw.split(':');
    let hour: u32 = parts
        .next()
        .unwrap_or("")
        .parse()
        .with_context(|| format!("时间格式应为 HH:MM：{raw}"))?;
    let minute: u32 = parts
        .next()
        .unwrap_or("")
        .parse()
        .with_context(|| format!("时间格式应为 HH:MM：{raw}"))?;
    if parts.next().is_some() || hour > 23 || minute > 59 {
        bail!("时间格式应为 00:00–23:59：{raw}");
    }
    Ok(format!("{hour:02}:{minute:02}"))
}

/// 根据每日首次时间与可选小时步长生成当天内的全部触发时间（`HH:MM`）。
pub fn daily_schedule_times(daily_at: &str, every_hours: Option<u32>) -> Result<Vec<String>> {
    let start = normalize_time(daily_at)?;
    let Some(step) = every_hours else {
        return Ok(vec![start]);
    };
    if !(1..=23).contains(&step) {
        bail!("--every-hours 应在 1 到 23 之间：{step}");
    }
    let mut parts = start.split(':');
    let hour: u32 = parts.next().unwrap_or("0").parse()?;
    let minute: u32 = parts.next().unwrap_or("0").parse()?;
    let mut total = hour * 60 + minute;
    let step_mins = step * 60;
    let mut times = Vec::new();
    while total < 24 * 60 {
        times.push(format!("{:02}:{:02}", total / 60, total % 60));
        total += step_mins;
    }
    Ok(times)
}

fn task_prefix(cfg: &Config) -> Result<String> {
    let prefix = cfg.get_str("ops.task_prefix", DEFAULT_PREFIX);
    if prefix.is_empty()
        || !prefix
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        bail!("ops.task_prefix 只能包含字母、数字、-、_、.：{prefix}");
    }
    Ok(prefix)
}

fn format_command_line_raw(
    cmd: &str,
    command: &str,
    flags: MaintainFlags<'_>,
    config_path: Option<&str>,
) -> String {
    let mut command_line = format!("\"{cmd}\"");
    if let Some(config) = config_path {
        command_line.push_str(&format!(" --config \"{config}\""));
    }
    command_line.push(' ');
    command_line.push_str(command);
    if command == "maintain" {
        if flags.throughput {
            command_line.push_str(" --throughput");
        }
        if flags.apply {
            command_line.push_str(" --apply");
        }
        if let Some(bypass) = flags.bypass {
            command_line.push_str(&format!(" --bypass {bypass}"));
        }
        if flags.min_interval_mins > 0 {
            command_line.push_str(&format!(" --min-interval-mins {}", flags.min_interval_mins));
        }
    }
    command_line
}

/// 构造受控路径正则：
/// - 对 Windows 盘符路径，仅允许盘符单字母大小写差异以及 `/`、`\` 分隔符差异；
/// - 其余目录名、文件名及 Linux 路径保持严格字面匹配。
fn windows_path_regex(path: &str) -> String {
    if !is_windows_drive_prefix(path) {
        return regex::escape(path);
    }
    let drive = path.as_bytes()[0];
    let upper = drive.to_ascii_uppercase() as char;
    let lower = drive.to_ascii_lowercase() as char;
    let mut out = format!("[{upper}{lower}]:");
    let mut segment = String::new();
    for ch in path[2..].chars() {
        if matches!(ch, '\\' | '/') {
            if !segment.is_empty() {
                out.push_str(&regex::escape(&segment));
                segment.clear();
            }
            out.push_str(r"[\\/]");
        } else {
            segment.push(ch);
        }
    }
    if !segment.is_empty() {
        out.push_str(&regex::escape(&segment));
    }
    out
}

fn command_prefix_regex(cmd: &str, config_path: Option<&str>, command: &str) -> String {
    let config_re = config_path
        .map(|cfg| format!(" --config \"{}\"", windows_path_regex(cfg)))
        .unwrap_or_default();
    format!(
        "\"{}\"{config_re} {}",
        windows_path_regex(cmd),
        regex::escape(command)
    )
}

fn serve_script_pattern(root: &str, cmd: &str, config_path: Option<&str>, log: &str) -> String {
    format!(
        "^@echo off\n\
         setlocal\n\
         cd /d \"{root}\"\n\
         if not exist \"{cmd}\" exit /b 2\n\
         set \"LOG={log}\"\n\
         if exist \"%LOG%\" for %%I in \\(\"%LOG%\"\\) do if %%~zI GTR {limit} del \"%LOG%\"\n\
         call {prefix} >>\"%LOG%\" 2>&1\n\
         exit /b %ERRORLEVEL%\n$",
        root = windows_path_regex(root),
        cmd = windows_path_regex(cmd),
        log = windows_path_regex(log),
        prefix = command_prefix_regex(cmd, config_path, "serve"),
        limit = TASK_LOG_LIMIT,
    )
}

fn maintain_script_pattern(root: &str, cmd: &str, config_path: Option<&str>, log: &str) -> String {
    format!(
        "^@echo off\n\
         setlocal\n\
         cd /d \"{root}\"\n\
         if not exist \"{cmd}\" exit /b 2\n\
         set \"LOG={log}\"\n\
         if exist \"%LOG%\" for %%I in \\(\"%LOG%\"\\) do if %%~zI GTR {limit} del \"%LOG%\"\n\
         call {prefix}(?: --throughput| --apply| --bypass (?:disable_tun|off|auto|interface|process|process_rule)| --min-interval-mins [0-9]+)* >>\"%LOG%\" 2>&1\n\
         exit /b %ERRORLEVEL%\n$",
        root = windows_path_regex(root),
        cmd = windows_path_regex(cmd),
        log = windows_path_regex(log),
        prefix = command_prefix_regex(cmd, config_path, "maintain"),
        limit = TASK_LOG_LIMIT,
    )
}

fn format_command_line(
    root: &Path,
    command: &str,
    flags: MaintainFlags<'_>,
    config_path: Option<&Path>,
) -> String {
    let cmd = root.join("cnodes.cmd").display().to_string();
    let cfg = config_path.map(|c| c.display().to_string());
    format_command_line_raw(&cmd, command, flags, cfg.as_deref())
}

fn task_script_escaped(
    root: &str,
    cmd: &str,
    command: &str,
    flags: MaintainFlags<'_>,
    config_path: Option<&str>,
    log: &str,
) -> String {
    let command_line = format_command_line_raw(cmd, command, flags, config_path);
    format!(
        "@echo off\n\
         setlocal\n\
         cd /d \"{root}\"\n\
         if not exist \"{cmd}\" exit /b 2\n\
         set \"LOG={log}\"\n\
         if exist \"%LOG%\" for %%I in (\"%LOG%\") do if %%~zI GTR {limit} del \"%LOG%\"\n\
         call {command_line} >>\"%LOG%\" 2>&1\n\
         exit /b %ERRORLEVEL%\n",
        limit = TASK_LOG_LIMIT,
    )
}

/// 新版同步任务脚本：无窗口静默由外层 `wscript.exe + cnodes-silent.vbs` 负责，
/// `.cmd` 本身不再做异步自举重入，直接调用并透传 `%ERRORLEVEL%`。
fn task_script(
    root: &Path,
    command: &str,
    flags: MaintainFlags<'_>,
    config_path: Option<&Path>,
    log: &Path,
) -> String {
    let root_s = root.display().to_string();
    let cmd_s = root.join("cnodes.cmd").display().to_string();
    let cfg_s = config_path.map(|c| c.display().to_string());
    let log_s = log.display().to_string();
    task_script_escaped(&root_s, &cmd_s, command, flags, cfg_s.as_deref(), &log_s)
}

/// 兼容历史本机安装的带 silent guard `.cmd` 脚本（将在下次 `ops install` 时升级为新版同步脚本）。
fn silent_guard_task_script(
    root: &Path,
    command: &str,
    apply: bool,
    config_path: Option<&Path>,
    log: &Path,
) -> String {
    let command_line = format_command_line(
        root,
        command,
        MaintainFlags {
            apply,
            ..MaintainFlags::default()
        },
        config_path,
    );
    format!(
        "@echo off\n\
         setlocal\n\
         rem --- silent guard: relaunch hidden via cnodes-silent.vbs, then close this window ---\n\
         if not defined CNODES_SILENT (\n\
         \x20 set \"CNODES_SILENT=1\"\n\
         \x20 if exist \"%~dp0cnodes-silent.vbs\" (\n\
         \x20   start \"\" wscript.exe \"%~dp0cnodes-silent.vbs\" \"%~f0\"\n\
         \x20   exit /b 0\n\
         \x20 )\n\
         )\n\
         cd /d \"{root}\"\n\
         if not exist \"{cmd}\" exit /b 2\n\
         set \"LOG={log}\"\n\
         if exist \"%LOG%\" for %%I in (\"%LOG%\") do if %%~zI GTR {limit} del \"%LOG%\"\n\
         call {command_line} >>\"%LOG%\" 2>&1\n\
         exit /b %ERRORLEVEL%\n",
        root = root.display(),
        cmd = root.join("cnodes.cmd").display(),
        log = log.display(),
        limit = TASK_LOG_LIMIT,
        command_line = command_line,
    )
}

fn ps_quote(text: impl AsRef<str>) -> String {
    format!("'{}'", text.as_ref().replace('\'', "''"))
}

fn run_powershell(script: &str) -> Result<String> {
    run_with_plan(script, "")
}

fn run_with_plan(script: &str, plan: &str) -> Result<String> {
    let output = Command::new("powershell.exe")
        .env("CNODES_TASK_PLAN", plan)
        .env("CNODES_TASK_COMMAND", script.trim_start_matches('\u{feff}'))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "& ([ScriptBlock]::Create($env:CNODES_TASK_COMMAND))",
        ])
        .output()
        .context("无法启动 powershell.exe")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        bail!(
            "powershell 计划任务命令失败（{}）：{}{}{}",
            output.status,
            stderr,
            if stdout.is_empty() { "" } else { " | " },
            stdout
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(windows)]
fn ensure_windows() -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
fn ensure_windows() -> Result<()> {
    bail!("计划任务安装仅支持 Windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_is_normalized_and_validated() {
        assert_eq!(normalize_time("3:07").unwrap(), "03:07");
        assert_eq!(normalize_time("23:59").unwrap(), "23:59");
        for bad in ["", "24:00", "12:60", "12", "12:00:00", "a:b"] {
            assert!(normalize_time(bad).is_err(), "{bad:?} 应被拒绝");
        }
    }

    #[test]
    fn task_script_quotes_root_and_args() {
        let root = Path::new(r"F:\Documents\clash eval");
        let log = root.join("data").join("ops").join("maintain-task.log");
        let flags = MaintainFlags {
            apply: true,
            throughput: true,
            bypass: Some("auto"),
            min_interval_mins: 60,
        };
        let script = task_script(
            root,
            "maintain",
            flags,
            Some(Path::new("config/settings.yaml")),
            &log,
        );
        assert!(script.contains(r#"cd /d "F:\Documents\clash eval""#));
        assert!(!script.contains("start \"\" wscript.exe"));
        assert!(!script.contains("CNODES_SILENT"));
        let cmd = root.join("cnodes.cmd");
        assert!(script.contains(&format!(
            r#""{}" --config "config/settings.yaml" maintain --throughput --apply --bypass auto --min-interval-mins 60"#,
            cmd.display()
        )));
        assert!(script.contains("exit /b %ERRORLEVEL%"));
        assert!(script.contains("GTR 5242880"));
    }

    #[test]
    fn maintain_script_pattern_allows_known_flags_and_rejects_injection() {
        let root = r"F:\Documents\clash eval";
        let cmd = r"F:\Documents\clash eval\cnodes.cmd";
        let cfg = r"F:\Documents\clash eval\config\settings.yaml";
        let log = r"F:\Documents\clash eval\data\ops\maintain-task.log";
        let re = regex::Regex::new(&maintain_script_pattern(root, cmd, Some(cfg), log)).unwrap();
        let valid = task_script_escaped(
            root,
            cmd,
            "maintain",
            MaintainFlags {
                apply: true,
                throughput: true,
                bypass: Some("auto"),
                min_interval_mins: 60,
            },
            Some(cfg),
            log,
        );
        assert!(re.is_match(&valid));
        assert!(!re.is_match(&valid.replace("--apply", "--apply & calc")));
        assert!(!re.is_match(&valid.replace("--throughput", "--evil")));
        assert!(!re.is_match(&valid.replace("--bypass auto", "--bypass bogus")));
    }

    #[test]
    fn normalize_windows_drive_path_uppercases_drive_and_slashes() {
        assert_eq!(
            normalize_windows_drive_path(Path::new(
                r"f:\Documents\clash-eval\config/settings.yaml"
            )),
            PathBuf::from(r"F:\Documents\clash-eval\config\settings.yaml")
        );
        assert_eq!(
            normalize_windows_drive_path(Path::new(r"c:/Users/test/config/settings.yaml")),
            PathBuf::from(r"C:\Users\test\config\settings.yaml")
        );
        assert_eq!(
            normalize_windows_drive_path(Path::new("/tmp/a/b")),
            PathBuf::from("/tmp/a/b")
        );
        assert_eq!(
            normalize_windows_drive_path(Path::new("config/settings.yaml")),
            PathBuf::from("config/settings.yaml")
        );
    }

    #[test]
    fn serve_and_maintain_patterns_accept_drive_case_and_mixed_slashes_but_reject_tampering() {
        let root = r"F:\Documents\clash-eval";
        let cmd = r"F:\Documents\clash-eval\cnodes.cmd";
        let cfg = r"F:\Documents\clash-eval\config\settings.yaml";
        let log_serve = r"F:\Documents\clash-eval\data\ops\serve-task.log";
        let log_maintain = r"F:\Documents\clash-eval\data\ops\maintain-task.log";

        let serve_re =
            regex::Regex::new(&serve_script_pattern(root, cmd, Some(cfg), log_serve)).unwrap();
        let maintain_re =
            regex::Regex::new(&maintain_script_pattern(root, cmd, Some(cfg), log_maintain))
                .unwrap();

        let serve_canonical = task_script_escaped(
            root,
            cmd,
            "serve",
            MaintainFlags::default(),
            Some(cfg),
            log_serve,
        );
        let maintain_canonical = task_script_escaped(
            root,
            cmd,
            "maintain",
            MaintainFlags {
                apply: true,
                throughput: true,
                bypass: Some("auto"),
                min_interval_mins: 60,
            },
            Some(cfg),
            log_maintain,
        );

        let variants = [
            (root, cmd, cfg, log_serve, log_maintain),
            (
                root,
                cmd,
                r"F:\Documents\clash-eval\config/settings.yaml",
                log_serve,
                log_maintain,
            ),
            (
                r"f:\Documents\clash-eval",
                r"f:\Documents\clash-eval\cnodes.cmd",
                r"f:\Documents\clash-eval\config\settings.yaml",
                r"f:\Documents\clash-eval\data\ops\serve-task.log",
                r"f:\Documents\clash-eval\data\ops\maintain-task.log",
            ),
            (
                r"f:\Documents\clash-eval",
                r"f:\Documents\clash-eval\cnodes.cmd",
                r"f:\Documents\clash-eval\config/settings.yaml",
                r"f:\Documents\clash-eval\data\ops\serve-task.log",
                r"f:\Documents\clash-eval\data\ops\maintain-task.log",
            ),
        ];

        for (r, c, f, ls, lm) in variants {
            let s = task_script_escaped(r, c, "serve", MaintainFlags::default(), Some(f), ls);
            let m = task_script_escaped(
                r,
                c,
                "maintain",
                MaintainFlags {
                    apply: true,
                    throughput: true,
                    bypass: Some("auto"),
                    min_interval_mins: 60,
                },
                Some(f),
                lm,
            );
            assert!(serve_re.is_match(&s), "serve 应匹配变体：{s}");
            assert!(maintain_re.is_match(&m), "maintain 应匹配变体：{m}");
        }

        // 目录名大小写被改、额外参数、命令注入与未知 flag 均须拒绝。
        assert!(!serve_re.is_match(&serve_canonical.replace("clash-eval", "Clash-Eval")));
        assert!(!serve_re.is_match(&serve_canonical.replace(" serve ", " serve --port 1234 ")));
        assert!(!serve_re.is_match(&serve_canonical.replace(" serve ", " serve & calc ")));
        assert!(!maintain_re.is_match(&maintain_canonical.replace("clash-eval", "Clash-Eval")));
        assert!(!maintain_re.is_match(&maintain_canonical.replace("--apply", "--apply & calc")));
        assert!(!maintain_re.is_match(&maintain_canonical.replace("--throughput", "--evil")));
    }

    #[test]
    fn task_plan_normalizes_mixed_slash_config_and_lowercase_drive_root() {
        let root = PathBuf::from(r"f:\Documents\clash-eval");
        let cfg_path = PathBuf::from(r"f:\Documents\clash-eval\config/settings.yaml");
        let cfg = Config::new(crate::runtime_cfg::defaults(), Some(cfg_path.clone()), root);
        let raw = task_plan(
            &cfg,
            "restart",
            MaintainFlags::default(),
            &["03:17".into()],
            Some(&cfg_path),
        )
        .unwrap();
        let plan: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(plan["root"].as_str(), Some(r"F:\Documents\clash-eval"));
        let serve = &plan["items"][0];
        let text = serve["text"].as_str().unwrap();
        assert!(text.contains(r#"cd /d "F:\Documents\clash-eval""#));
        assert!(text.contains(r#"--config "F:\Documents\clash-eval\config\settings.yaml""#));
        assert!(!text.contains("config/settings.yaml"));
        let pattern = serve["script_pattern"]
            .as_str()
            .expect("serve 应包含 script_pattern");
        let re = regex::Regex::new(pattern).unwrap();
        let norm_text = text.replace("\r\n", "\n");
        assert!(re.is_match(&norm_text));
        assert!(re.is_match(&norm_text.replace(r"config\settings.yaml", "config/settings.yaml")));
        assert!(re.is_match(&norm_text.replace(r"F:\Documents", r"f:\Documents")));

        // 确认 maintain 也包含规范正文与 script_pattern。
        let raw_install = task_plan(
            &cfg,
            "install",
            MaintainFlags {
                apply: true,
                ..MaintainFlags::default()
            },
            &["03:17".into()],
            Some(&cfg_path),
        )
        .unwrap();
        let install_plan: serde_json::Value = serde_json::from_str(&raw_install).unwrap();
        for item in install_plan["items"].as_array().unwrap() {
            let item_text = item["text"].as_str().unwrap();
            assert!(
                item_text.contains(r#"--config "F:\Documents\clash-eval\config\settings.yaml""#)
            );
            assert!(!item_text.contains("config/settings.yaml"));
            let item_re = regex::Regex::new(item["script_pattern"].as_str().unwrap()).unwrap();
            assert!(item_re.is_match(&item_text.replace("\r\n", "\n")));
        }
    }

    #[test]
    fn daily_schedule_times_expands_intervals_within_day() {
        assert_eq!(
            daily_schedule_times("09:00", Some(3)).unwrap(),
            vec!["09:00", "12:00", "15:00", "18:00", "21:00"]
        );
        assert_eq!(
            daily_schedule_times("9:00", Some(4)).unwrap(),
            vec!["09:00", "13:00", "17:00", "21:00"]
        );
        assert_eq!(daily_schedule_times("03:17", None).unwrap(), vec!["03:17"]);
        assert_eq!(
            daily_schedule_times("22:30", Some(3)).unwrap(),
            vec!["22:30"]
        );
        assert!(daily_schedule_times("09:00", Some(0)).is_err());
        assert!(daily_schedule_times("09:00", Some(24)).is_err());
    }

    #[test]
    fn task_plan_includes_silent_vbs_and_legacy_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::new(crate::runtime_cfg::defaults(), None, dir.path().to_owned());
        let raw = task_plan(
            &cfg,
            "install",
            MaintainFlags {
                apply: true,
                ..MaintainFlags::default()
            },
            &["03:17".into()],
            None,
        )
        .unwrap();
        let plan: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(plan["time"].as_str(), Some("03:17"));
        assert_eq!(plan["times"], serde_json::json!(["03:17"]));
        assert!(plan["vbs_path"]
            .as_str()
            .unwrap()
            .ends_with("cnodes-silent.vbs"));
        assert_eq!(plan["vbs_text"].as_str(), Some(SILENT_VBS));
        assert!(SILENT_VBS.contains("quote & quote & target & quote & quote"));
        assert_eq!(
            plan["legacy_vbs_texts"].as_array().unwrap(),
            &vec![serde_json::json!(LEGACY_SILENT_VBS)]
        );
        assert_eq!(plan["all_task_names"].as_array().unwrap().len(), 2);
        for item in plan["items"].as_array().unwrap() {
            assert!(!item["text"].as_str().unwrap().contains("CNODES_SILENT"));
            let legacy = item["legacy_texts"].as_array().unwrap();
            assert!(legacy.len() >= 2);
            assert!(legacy[0]
                .as_str()
                .unwrap()
                .contains("\r\n  set \"CNODES_SILENT=1\"\r\n"));
            assert!(legacy[0]
                .as_str()
                .unwrap()
                .contains("\r\n    start \"\" wscript.exe"));
        }
    }

    #[test]
    fn serve_script_does_not_apply() {
        let root = Path::new(r"F:\repo");
        let script = task_script(
            root,
            "serve",
            MaintainFlags {
                apply: true,
                throughput: true,
                bypass: Some("auto"),
                min_interval_mins: 60,
            },
            None,
            &root.join("data/ops/serve.log"),
        );
        assert!(script.contains(" serve"));
        assert!(!script.contains("--apply"));
        assert!(!script.contains("--throughput"));
        assert!(!script.contains("--bypass"));
        assert!(!script.contains("--min-interval-mins"));
    }

    #[test]
    fn task_prefix_rejects_injection_characters() {
        let mut cfg = Config::new(
            crate::runtime_cfg::defaults(),
            None,
            PathBuf::from(r"F:\repo"),
        );
        assert_eq!(task_prefix(&cfg).unwrap(), "cnodes");
        cfg.data["ops"]["task_prefix"] = serde_json::json!("bad name");
        assert!(task_prefix(&cfg).is_err());
    }

    #[test]
    fn cmd_escape_escapes_percent_and_rejects_quotes_or_newlines() {
        assert_eq!(
            cmd_escape(Path::new(r"F:\100%repo\cnodes.cmd")).unwrap(),
            r"F:\100%%repo\cnodes.cmd"
        );
        assert!(cmd_escape(Path::new("bad\"path")).is_err());
        assert!(cmd_escape(Path::new("bad\npath")).is_err());
        assert!(cmd_escape(Path::new("bad\rpath")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn simulated_task_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::new(crate::runtime_cfg::defaults(), None, dir.path().to_owned());
        cfg.data["ops"]["task_prefix"] = serde_json::json!("custom");
        std::fs::create_dir_all(dir.path().join("data/ops")).unwrap();
        let times = daily_schedule_times("09:00", Some(3)).unwrap();
        let plan = task_plan(
            &cfg,
            "install",
            MaintainFlags {
                apply: true,
                throughput: true,
                bypass: Some("auto"),
                min_interval_mins: 60,
            },
            &times,
            None,
        )
        .unwrap();
        let script = include_str!("../../../test-support/scheduler-mock.ps1")
            .replace("# MANAGEMENT", MANAGEMENT.trim_start_matches('\u{feff}'));
        assert_eq!(run_with_plan(&script, &plan).unwrap(), "ok");
    }

    #[cfg(windows)]
    #[test]
    fn registration_commands_parse_as_powershell() {
        powershell_parses(MANAGEMENT).unwrap();
        let names = vec!["cnodes-serve".to_string(), "cnodes-maintain".to_string()];
        powershell_parses(&status_command(&names)).expect("查询命令必须能被 PowerShell 解析");
    }

    #[cfg(windows)]
    fn powershell_parses(script: &str) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("command.ps1");
        std::fs::write(&path, script)?;
        let parse = format!(
            "$null = [ScriptBlock]::Create((Get-Content -Raw -LiteralPath {}))",
            ps_quote(path.to_string_lossy())
        );
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &parse])
            .output()?;
        if output.status.success() {
            return Ok(());
        }
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim())
    }
}
