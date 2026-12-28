//! Private acceptance tools. The production cnodes executable does not depend on these.
mod evidence;
mod freeze;
mod gate;
#[cfg(windows)]
mod live;
#[cfg(any(windows, test))]
mod sample;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::{path::PathBuf, process::ExitCode};

#[derive(Parser)]
#[command(about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate one private trial offline. Print aggregate results only.
    Gate { folder: PathBuf },
    /// Recompute a historical exit fixture. Never overwrite an existing one.
    FreezeExits {
        /// Production run YYYYMMDD-HHMM.
        #[arg(long)]
        anchor: String,
        /// Exclusive Live cutoff YYYYMMDD-HHMMSS.
        #[arg(long)]
        before_utc: String,
        #[arg(long)]
        write: bool,
    },
    /// Freeze a fixed exit cohort from two completed production runs only.
    #[cfg(windows)]
    FreezeVerified {
        #[arg(long)]
        previous: String,
        #[arg(long)]
        anchor: String,
        #[arg(long)]
        write: bool,
    },
    /// Run isolated Windows acceptance. Temporarily switches workstation TUN.
    #[cfg(windows)]
    Live(Box<live::Args>),
}

fn run(command: Command) -> Result<bool> {
    match command {
        Command::Gate { folder } => {
            let report = gate::evaluate(&folder)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(report["accepted"] == true)
        }
        Command::FreezeExits {
            anchor,
            before_utc,
            write,
        } => {
            println!(
                "{}",
                freeze::freeze(&std::env::current_dir()?, &anchor, &before_utc, write)?
            );
            Ok(true)
        }
        #[cfg(windows)]
        Command::FreezeVerified {
            previous,
            anchor,
            write,
        } => {
            println!(
                "{}",
                freeze::verified(&std::env::current_dir()?, &previous, &anchor, write)?
            );
            Ok(true)
        }
        #[cfg(windows)]
        Command::Live(args) => live::run(*args),
    }
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            // Never echo a deserializer's input, controller reply or URL.
            let reason = error
                .downcast_ref::<&'static str>()
                .copied()
                .unwrap_or("inspect private inputs and logs");
            eprintln!("Acceptance stopped: {reason}");
            ExitCode::from(2)
        }
    }
}
