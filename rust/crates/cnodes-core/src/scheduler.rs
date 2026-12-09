//! Windows 计划任务：定时维护与订阅服务持久化。
//!
//! 只管理本工具生成的 `cnodes-*` 任务，不查询或清理其他任务/进程。

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::types::Config;
use crate::util::{log, write_text};

pub const DEFAULT_PREFIX: &str = "cnodes";
const TASK_LOG_LIMIT: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Daily,
    AtLogOn,
}

#[derive(Debug, Clone)]
struct TaskSpec {
    name: String,
    script: PathBuf,
    root: PathBuf,
    trigger: Trigger,
    time: String,
    description: String,
    restart_count: u32,
    restart_minutes: u32,
    execution_hours: u32,
}

#[derive(Debug)]
pub struct Installed {
    pub tasks: Vec<String>,
    pub directory: PathBuf,
}

pub fn install(
    cfg: &Config,
    apply: bool,
    daily_at: &str,
    config_path: Option<&Path>,
) -> Result<Installed> {
    ensure_windows()?;
    let time = normalize_time(daily_at)?;
    let prefix = task_prefix(cfg)?;
    let dir = cfg.path("paths.data", Some("data"))?.join("ops");
    std::fs::create_dir_all(&dir)?;

    let maintain_script = dir.join("maintain-task.cmd");
    let serve_script = dir.join("serve-task.cmd");
    write_text(
        &maintain_script,
        &task_script(
            &cfg.root,
            "maintain",
            apply,
            config_path,
            &dir.join("maintain-task.log"),
        ),
    )
    .with_context(|| format!("写入 {}", maintain_script.display()))?;
    write_text(
        &serve_script,
        &task_script(
            &cfg.root,
            "serve",
            false,
            config_path,
            &dir.join("serve-task.log"),
        ),
    )
    .with_context(|| format!("写入 {}", serve_script.display()))?;

    let serve_name = format!("{prefix}-serve");
    let maintain_name = format!("{prefix}-maintain");
    let serve = TaskSpec {
        name: serve_name.clone(),
        script: serve_script.clone(),
        root: cfg.root.clone(),
        trigger: Trigger::AtLogOn,
        time: String::new(),
        description: "cnodes 手机订阅 HTTP 服务（登录时启动）".to_string(),
        restart_count: 10,
        restart_minutes: 1,
        execution_hours: 0,
    };
    let maintain = TaskSpec {
        name: maintain_name.clone(),
        script: maintain_script.clone(),
        root: cfg.root.clone(),
        trigger: Trigger::Daily,
        time: time.clone(),
        description: "cnodes 每日维护（抓取→扫描→验证→手机/电脑下发）".to_string(),
        restart_count: 3,
        restart_minutes: 5,
        execution_hours: 6,
    };

    if let Err(err) = register(&serve) {
        let _ = remove_tasks(&[serve_name.clone(), maintain_name]);
        return Err(err.context("安装 serve 计划任务失败，已尝试回滚"));
    }
    if let Err(err) = register(&maintain) {
        let _ = remove_tasks(&[serve_name.clone(), maintain_name]);
        return Err(err.context("安装 maintain 计划任务失败，已尝试回滚"));
    }
    // 安装后立即拉起订阅服务；维护任务等每日触发，避免安装命令意外跑长任务。
    if let Err(err) = start_task(&serve_name) {
        log(format!("!! 订阅服务任务已安装但启动失败：{err:#}"));
    }
    log(format!("已安装计划任务：{maintain_name}（每日 {time}）"));
    log(format!("已安装计划任务：{serve_name}（用户登录时）"));
    Ok(Installed {
        tasks: vec![maintain_name, serve_name],
        directory: dir,
    })
}

pub fn uninstall(cfg: &Config) -> Result<()> {
    ensure_windows()?;
    let prefix = task_prefix(cfg)?;
    let names = [format!("{prefix}-serve"), format!("{prefix}-maintain")];
    remove_tasks(&names)?;
    let dir = cfg.path("paths.data", Some("data"))?.join("ops");
    for name in ["maintain-task.cmd", "serve-task.cmd"] {
        let path = dir.join(name);
        if path.exists() {
            std::fs::remove_file(&path).with_context(|| format!("删除 {}", path.display()))?;
        }
    }
    log("计划任务与生成的启动脚本已卸载");
    Ok(())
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

fn task_script(
    root: &Path,
    command: &str,
    apply: bool,
    config_path: Option<&Path>,
    log: &Path,
) -> String {
    let mut command_line = format!("\"{}\"", root.join("cnodes.cmd").display());
    if let Some(config) = config_path {
        command_line.push_str(&format!(" --config \"{}\"", config.display()));
    }
    command_line.push(' ');
    command_line.push_str(command);
    if apply {
        command_line.push_str(" --apply");
    }
    format!(
        "@echo off\n\
         setlocal\n\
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

fn register(task: &TaskSpec) -> Result<()> {
    run_powershell(&register_command(task)).map(|_| ())
}

fn register_command(task: &TaskSpec) -> String {
    let trigger = match task.trigger {
        Trigger::Daily => format!(
            "$trigger = New-ScheduledTaskTrigger -Daily -At {}",
            ps_quote(&task.time)
        ),
        Trigger::AtLogOn => "$trigger = New-ScheduledTaskTrigger -AtLogOn".to_string(),
    };
    let execution_limit = if task.execution_hours == 0 {
        "([TimeSpan]::Zero)".to_string()
    } else {
        format!("(New-TimeSpan -Hours {})", task.execution_hours)
    };
    let argument = format!("/c \"\"{}\"\"", task.script.display());
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         $action = New-ScheduledTaskAction -Execute {} -Argument {} -WorkingDirectory {}\n\
         $settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -MultipleInstances IgnoreNew -RestartCount {} -RestartInterval (New-TimeSpan -Minutes {}) -ExecutionTimeLimit {} -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries\n\
         {trigger}\n\
         Register-ScheduledTask -TaskName {} -Action $action -Trigger $trigger -Settings $settings -Description {} -Force | Out-Null",
        ps_quote("cmd.exe"),
        ps_quote(&argument),
        ps_quote(task.root.to_string_lossy()),
        task.restart_count,
        task.restart_minutes,
        execution_limit,
        ps_quote(&task.name),
        ps_quote(&task.description),
    )
}

fn start_task(name: &str) -> Result<()> {
    run_powershell(&start_command(name)).map(|_| ())
}

fn start_command(name: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'; Start-ScheduledTask -TaskName {}",
        ps_quote(name)
    )
}

fn remove_tasks(names: &[String]) -> Result<()> {
    run_powershell(&remove_command(names)).map(|_| ())
}

fn remove_command(names: &[String]) -> String {
    let names = names.iter().map(ps_quote).collect::<Vec<_>>().join(", ");
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         foreach ($n in @({names})) {{ Unregister-ScheduledTask -TaskName $n -Confirm:$false -ErrorAction SilentlyContinue }}"
    )
}

fn ps_quote(text: impl AsRef<str>) -> String {
    format!("'{}'", text.as_ref().replace('\'', "''"))
}

fn run_powershell(script: &str) -> Result<String> {
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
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
        let script = task_script(
            root,
            "maintain",
            true,
            Some(Path::new("config/settings.yaml")),
            &log,
        );
        assert!(script.contains(r#"cd /d "F:\Documents\clash eval""#));
        assert!(script.contains(r#""F:\Documents\clash eval\cnodes.cmd" --config "config/settings.yaml" maintain --apply"#));
        assert!(script.contains("exit /b %ERRORLEVEL%"));
        assert!(script.contains("GTR 5242880"));
    }

    #[test]
    fn serve_script_does_not_apply() {
        let root = Path::new(r"F:\repo");
        let script = task_script(root, "serve", false, None, &root.join("data/ops/serve.log"));
        assert!(script.contains(" serve"));
        assert!(!script.contains("--apply"));
    }

    #[test]
    fn task_prefix_rejects_injection_characters() {
        let mut cfg = Config {
            data: crate::config::defaults(),
            source: None,
            root: PathBuf::from(r"F:\repo"),
        };
        assert_eq!(task_prefix(&cfg).unwrap(), "cnodes");
        cfg.data["ops"]["task_prefix"] = serde_json::json!("bad name");
        assert!(task_prefix(&cfg).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn registration_commands_parse_as_powershell() {
        let root = tempfile::tempdir().unwrap();
        for (trigger, time, hours) in [
            (Trigger::Daily, "03:17".to_string(), 6),
            (Trigger::AtLogOn, String::new(), 0),
        ] {
            let task = TaskSpec {
                name: "cnodes-test".to_string(),
                script: root.path().join("task.cmd"),
                root: root.path().to_path_buf(),
                trigger,
                time,
                description: "test's task".to_string(),
                restart_count: 3,
                restart_minutes: 1,
                execution_hours: hours,
            };
            powershell_parses(&register_command(&task)).expect("注册命令必须能被 PowerShell 解析");
        }
        let names = vec!["cnodes-serve".to_string(), "cnodes-maintain".to_string()];
        powershell_parses(&status_command(&names)).expect("查询命令必须能被 PowerShell 解析");
        powershell_parses(&start_command("cnodes-serve"))
            .expect("启动命令必须能被 PowerShell 解析");
        powershell_parses(&remove_command(&names)).expect("卸载命令必须能被 PowerShell 解析");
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
