use anyhow::Result;
use cnodes_core::{
    init::{self, ProbeEnv},
    types::InitArgs,
};
use std::{
    io::{self, BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

pub fn run(root: &Path, target: Option<&Path>, args: InitArgs) -> ExitCode {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        eprintln!("--interactive 需要终端，脚本请使用 init --dry-run 或 init");
        return ExitCode::from(2);
    }
    match interact(
        root,
        target,
        args,
        &ProbeEnv::from_system(),
        &mut io::stdin().lock(),
        &mut io::stderr().lock(),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("初始化失败：{e}");
            ExitCode::from(3)
        }
    }
}

fn interact(
    root: &Path,
    target: Option<&Path>,
    mut args: InitArgs,
    env: &ProbeEnv,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<()> {
    let mut plan = init::prepare(root, target, &args, env)?;
    let r = plan.report();
    writeln!(
        out,
        "{} | {} | 配置 {}",
        std::env::consts::OS,
        if plan.replacing() {
            "已存在"
        } else {
            "新建"
        },
        r.config_path.display()
    )?;
    let mut changed = false;
    for (label, arg, detected) in [
        ("mihomo", &mut args.mihomo, &r.clash_exe),
        ("Clash 目录", &mut args.clash_dir, &r.clash_dir),
        ("Country.mmdb", &mut args.mmdb, &r.mmdb),
    ] {
        write!(
            out,
            "{label} [{}]",
            detected
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "未找到".into())
        )?;
        if arg.is_some() {
            writeln!(out, " (命令行指定)")?;
            continue;
        }
        write!(out, " 输入路径，回车自动选择或跳过 > ")?;
        out.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            writeln!(out, "已取消")?;
            return Ok(());
        }
        if !line.trim().is_empty() {
            *arg = Some(PathBuf::from(line.trim().trim_matches('"')));
            changed = true
        }
    }
    if changed {
        plan = init::prepare(root, target, &args, env)?;
    }
    let r = plan.report();
    if plan.replacing() && !args.dry_run {
        if let Err(err) = cnodes_core::config::load_strict_v2(Some(&r.config_path)) {
            anyhow::bail!("已有配置未通过校验（{err}）；请先执行 config validate，旧版 1.x 配置请使用 config migrate");
        }
    }
    writeln!(
        out,
        "仅本地写入，不联网、不下发。配置 {}，控制器密钥已设置={}，警告数={}",
        r.config_path.display(),
        r.secret_set,
        r.warnings.len()
    )?;
    for (name, path) in [
        ("内核", &r.clash_exe),
        ("客户端目录", &r.clash_dir),
        ("本地配置", &r.profile),
    ] {
        writeln!(
            out,
            "{name} {}",
            path.as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "未找到".into())
        )?;
    }
    if r.clash_exe.is_none() || r.clash_dir.is_none() || r.mmdb.is_none() {
        writeln!(out, "依赖未齐，请在维护前补齐路径并运行 doctor")?;
    }
    for w in &r.warnings {
        writeln!(out, "警告：{w}")?;
    }
    if !r.subscription.exists() {
        writeln!(out, "创建种子 {}", r.subscription.display())?;
    }
    if let Some(src) = &r.mmdb {
        writeln!(
            out,
            "数据库 {} → {}（目标不同时复制并替换）",
            src.display(),
            plan.mmdb_destination().display()
        )?;
    }
    if plan.replacing() {
        writeln!(
            out,
            "重置配置，保留有效令牌，备份至 {}.bak",
            r.config_path.display()
        )?;
    }
    if args.dry_run {
        writeln!(out, "预览结束，未写入")?;
        return Ok(());
    }
    write!(out, "确认写入？[y/N] ")?;
    out.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        plan.commit()?;
        writeln!(
            out,
            "已完成。下一步：cnodes config validate --config \"{}\"",
            plan.report().config_path.display()
        )?;
    } else {
        writeln!(out, "已取消")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_confirmation_writes() {
        let tmp = tempfile::tempdir().unwrap();
        for (reply, dry_run, expected) in [
            ("", false, false),
            ("\n\n\n\n", false, false),
            ("\n\n\ny\n", true, false),
            ("\n\n\ny\n", false, true),
        ] {
            let args = InitArgs {
                force: false,
                dry_run,
                clash_dir: None,
                mihomo: None,
                mmdb: None,
            };
            interact(
                tmp.path(),
                None,
                args,
                &ProbeEnv::default(),
                &mut reply.as_bytes(),
                &mut Vec::new(),
            )
            .unwrap();
            assert_eq!(tmp.path().read_dir().unwrap().next().is_some(), expected);
        }
    }
}
