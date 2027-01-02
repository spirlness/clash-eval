//! Explicit Windows acceptance. All writes except the checked TUN pair are isolated.
mod process;
mod sandbox;
mod station;

use crate::{
    evidence::{is_registered_exit_digest, nodes, read, SITES},
    gate::{evaluate, SIDES},
    sample::{detect_fallback, file_sha, fixed_sample, recent_sample, verify_baseline},
};
use anyhow::{ensure, Context, Result};
use cnodes_core::util::write_text;
use process::{tree_rss, Running};
use sandbox::{with_sandbox, Sandbox};
use serde_json::{json, Value};
use station::Workstation;
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(clap::Args)]
pub struct Args {
    #[arg(long, default_value = "config/settings.yaml")]
    config: PathBuf,
    #[arg(
        long,
        default_value = "data/compare/live-gate-20261213/burst/previous.exe"
    )]
    baseline: PathBuf,
    #[arg(long)]
    baseline_hash: Option<String>,
    #[arg(long, default_value = "data/compare/exit-fixtures/20261228/pool.json")]
    exit_fixture: PathBuf,
    #[arg(long)]
    candidate_hash: String,
    #[arg(long, default_value = "rust/target/candidate/release/cnodes.exe")]
    candidate: PathBuf,
    #[arg(long)]
    base_pool: Option<PathBuf>,
    #[arg(long)]
    verified_seed: Option<PathBuf>,
    #[arg(long)]
    sources_hash: Option<String>,
    #[arg(long, default_value = "config/sources.txt")]
    sources: PathBuf,
    #[arg(long)]
    expected_sources: Option<usize>,
    /// Verify prerequisites and workstation state without changing TUN or publishing.
    #[arg(long)]
    preflight: bool,
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

fn save(path: &Path, data: &Value) -> Result<()> {
    // Historical trial JSON used Windows text-mode newlines. The recent
    // sample manifest pins these exact bytes, including the line endings.
    write_text(path, &serde_json::to_string_pretty(data)?)?;
    Ok(())
}

fn clean_command(binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    for (name, _) in env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("CNODES_")
        {
            cmd.env_remove(name);
        }
    }
    cmd
}

fn validate(cfg: &Value, sources: &str, expected: Option<usize>) -> Result<()> {
    ensure!(
        cfg["fetch"].get("backoff").is_none_or(|v| v == false)
            && cfg["fetch"].get("outage_guard").is_none_or(|v| v == false)
            && cfg["fetch"].get("total_timeout_ms").is_none_or(|v| v == 0),
        "Live requires all sources"
    );
    ensure!(
        cfg["network"]
            .get("control_min_ms")
            .is_none_or(|v| v.as_f64().is_some_and(|n| n >= 1500.)),
        "unsafe control threshold"
    );
    let required = &cfg["verify"]["require"];
    ensure!(
        required.as_object().is_some_and(|m| m.len() == SITES.len())
            && SITES
                .iter()
                .all(|&(site, code)| required[site].as_f64() == Some(f64::from(code)))
            && cfg["scan"].is_object()
            && cfg["scan"].get("max_profiles").is_none_or(|v| v == 6144)
            && cfg["scan"].get("quality_budget").is_none_or(|v| v == false),
        "unexpected validation settings"
    );
    let count = sources
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .count();
    ensure!(
        count > 0 && expected.is_none_or(|n| n == count),
        "unexpected source count"
    );
    Ok(())
}

fn latest_seed(data: &Path) -> Result<Option<PathBuf>> {
    let mut candidates = Vec::new();
    for entry in fs::read_dir(data.join("runs"))? {
        let file = entry?.path().join("verified.json");
        if file.is_file() {
            candidates.push((file.metadata()?.modified()?, file));
        }
    }
    Ok(candidates.into_iter().max().map(|(_, path)| path))
}

struct Program {
    path: PathBuf,
    digest: String,
}

struct Trial<'a> {
    folder: &'a Path,
    station: &'a Workstation,
    baseline: Program,
    candidate: Program,
}

impl Trial<'_> {
    fn execute(
        &self,
        router: &Sandbox<'_>,
        slot: &str,
        side: &str,
        stage: &str,
        dir: &Path,
    ) -> Result<()> {
        ensure!(!INTERRUPTED.load(Ordering::Acquire), "interrupted");
        ensure!(
            self.station.unchanged()? && router.alive()?,
            "state changed before trial"
        );
        let program = if side == "A" {
            &self.baseline
        } else {
            &self.candidate
        };
        ensure!(file_sha(&program.path)? == program.digest, "binary changed");
        let maintain = stage == "maintain";
        router.begin(maintain)?;
        let mut cmd = clean_command(&program.path);
        cmd.arg("--config")
            .arg(self.folder.join("settings.json"))
            .arg(stage)
            .arg("--run");
        if maintain {
            cmd.arg("live")
                .arg("--sources")
                .arg(self.folder.join("sources.txt"))
                .args(["--throughput", "--apply"]);
        } else {
            cmd.arg(dir);
            if stage == "scan" {
                cmd.args(["--all", "--no-sub"]);
            }
        }
        println!("Live {slot} {stage} started");
        let logfile = dir.join(format!("{stage}.log"));
        let start = Instant::now();
        let mut child = Running::start(&mut cmd, &logfile)?;
        let mut peak = 0;
        let mut cancelled = None;
        let status = loop {
            if let Some(code) = child.0.try_wait()? {
                break code;
            }
            // Let the CLI's Ctrl-C handler restore first. The sandbox restores
            // independently on error, including if the child must be terminated.
            if INTERRUPTED.load(Ordering::Acquire) {
                ensure!(
                    cancelled.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(15),
                    "interrupted"
                );
            }
            ensure!(router.alive()?, "sandbox exited early");
            if let Ok(bytes) = tree_rss(child.0.id(), router.pid) {
                peak = peak.max(bytes);
            }
            child.wait_for_sample()?;
        };
        let seconds = (start.elapsed().as_secs_f64() * 1000.).round() / 1000.;
        drop(child);
        ensure!(
            status.success()
                && self.station.unchanged()?
                && router.finished()?
                && router.alive()?,
            "execution or recovery failed"
        );
        ensure!(!INTERRUPTED.load(Ordering::Acquire), "interrupted");
        let log = fs::read(logfile)?;
        let fallback = detect_fallback(stage, dir, &String::from_utf8_lossy(&log))?;
        let mut row = json!({
            "slot": slot, "side": side, "stage": stage, "seconds": seconds, "rc": 0,
            "unchanged": true, "peakMiB": (peak as f64 / 1_048_576.0 * 100.0).round() / 100.0,
            "fallback": fallback, "binary": program.digest,
        });
        if !maintain {
            let records = nodes(dir.join(if stage == "verify" {
                "verified.json"
            } else {
                "scan.json"
            }))?;
            row["count"] = json!(records.len());
            row["passed"] = json!(records.iter().filter(|n| n["_https_ok"] == true).count());
        }
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.folder.parent().unwrap().join("metrics.jsonl"))?;
        write!(file, "{row}\r\n")?;
        println!("Live {slot} {seconds} s");
        Ok(())
    }

    fn batches(&self, router: &Sandbox<'_>, fixture: &Path) -> Result<()> {
        self.execute(router, "trial", "B", "maintain", self.folder)?;
        let results = nodes(self.folder.join("runs/live/verified.json"))?;
        let sample = Value::Array(fixed_sample(&results)?);
        let recent = recent_sample(
            &nodes(self.folder.join("runs/seed/verified.json"))?,
            &results,
        )?;
        let frozen = self.folder.join("recent-pool.json");
        let mut batches = vec![("verify", "q"), ("scan", "missing")];
        if !recent.is_empty() {
            save(&frozen, &Value::Array(recent))?;
            save(
                &self.folder.join("recent-exits.json"),
                &json!({"sha256":file_sha(&frozen)?}),
            )?;
            batches.push(("scan", "recent"));
        }
        for (stage, prefix) in batches {
            for (i, side) in SIDES.iter().enumerate() {
                let slot = format!("{prefix}{}{side}", i + 1);
                let dir = self.folder.join(&slot);
                fs::create_dir(&dir)?;
                if stage == "verify" {
                    save(&dir.join("scan.json"), &sample)?;
                } else {
                    fs::copy(
                        if prefix == "missing" {
                            fixture
                        } else {
                            &frozen
                        },
                        dir.join("pool.json"),
                    )?;
                }
                self.execute(router, &slot, side, stage, &dir)?;
            }
        }
        Ok(())
    }
}

pub fn run(args: Args) -> Result<bool> {
    let cwd = env::current_dir()?;
    let exe = env::var_os("CNODES_TEST_MIHOMO")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Clash Verge\verge-mihomo.exe"));
    let db = env::var_os("CNODES_TEST_COUNTRY_MMDB")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("coretest/Country.mmdb"));
    let exe = cwd.join(exe);
    let db = cwd.join(db);
    let mut cfg: Value =
        serde_yaml_ng::from_slice(&fs::read(&args.config)?).context("invalid settings YAML")?;
    validate(
        &cfg,
        &fs::read_to_string(&args.sources)?,
        args.expected_sources,
    )?;
    ensure!(exe.is_file() && db.is_file(), "missing mihomo or database");
    let candidate = Program {
        path: cwd.join(&args.candidate),
        digest: args.candidate_hash.to_ascii_lowercase(),
    };
    ensure!(
        file_sha(&candidate.path).context("missing or unreadable candidate")? == candidate.digest,
        "wrong candidate"
    );
    let baseline = Program {
        digest: verify_baseline(&args.baseline, args.baseline_hash.as_deref())?,
        path: cwd.join(&args.baseline),
    };
    let fixture_digest =
        file_sha(&args.exit_fixture).context("missing or unreadable exit fixture")?;
    ensure!(
        is_registered_exit_digest(&fixture_digest),
        "unregistered pinned exit input"
    );
    let station = Workstation::new(&cfg).context("cannot verify workstation state")?;
    ensure!(
        clean_command(&candidate.path)
            .arg("--config")
            .arg(&args.config)
            .arg("doctor")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success(),
        "doctor failed"
    );
    let source_digest = file_sha(&args.sources)?;
    ensure!(
        args.sources_hash
            .as_ref()
            .is_none_or(|h| h.eq_ignore_ascii_case(&source_digest)),
        "source list changed"
    );
    let base = args
        .base_pool
        .unwrap_or_else(|| station.data.join("pools/base.json"));
    ensure!(base.is_file(), "missing base pool");
    let seed = match args.verified_seed {
        Some(path) => Some(path),
        None if station.data.join("runs").try_exists()? => latest_seed(&station.data)?,
        None => None,
    };
    let seed_digest = seed.as_ref().map(|path| file_sha(path)).transpose()?;
    let base_digest = file_sha(&base)?;
    if args.preflight {
        println!("Live preflight passed");
        return Ok(true);
    }
    ctrlc::set_handler(|| INTERRUPTED.store(true, Ordering::Release))?;
    let parent = cwd.join("data").join("compare");
    fs::create_dir_all(&parent)?;
    let root = tempfile::Builder::new()
        .prefix(
            &jiff::Timestamp::now()
                .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .strftime("live-%Y%m%d-%H%M%S-")
                .to_string(),
        )
        .tempdir_in(parent)?
        .keep();
    let folder = root.join("trial");
    fs::create_dir(&folder)?;
    let evidence = folder.strip_prefix(&cwd)?;
    println!("Private evidence: {}", evidence.display());
    save(
        &root.join("baseline.json"),
        &json!({
            "programs": {"A": baseline.digest, "B": candidate.digest},
            "exit_fixture_sha256": fixture_digest,
            "sources_sha256": source_digest,
            "source_count": args.expected_sources,
            "base_pool_sha256":base_digest,
            "verified_seed_sha256":seed_digest,
        }),
    )?;
    for name in ["pools", "runs/seed", "coretest"] {
        fs::create_dir_all(folder.join(name))?;
    }
    fs::copy(base, folder.join("pools/base.json"))?;
    let copy = folder.join("runs/seed/verified.json");
    ensure!(
        file_sha(&folder.join("pools/base.json"))? == base_digest,
        "base pool changed"
    );
    if let Some(seed) = seed {
        fs::copy(&seed, &copy)?;
        ensure!(
            Some(file_sha(&copy)?) == seed_digest,
            "verified seed changed"
        );
        File::options()
            .write(true)
            .open(copy)?
            .set_modified(seed.metadata()?.modified()?)?;
    } else {
        save(&copy, &json!([]))?;
    }
    fs::copy(&db, folder.join("coretest/Country.mmdb"))?;
    fs::copy(&station.files[0], folder.join("subscription.yaml"))?;
    fs::copy(args.sources, folder.join("sources.txt"))?;
    ensure!(
        file_sha(&folder.join("sources.txt"))? == source_digest,
        "source list changed during copy"
    );
    for (key, path) in [
        ("data", folder.clone()),
        ("backup", folder.join("backups")),
        ("output", folder.join("phone")),
        ("coretest", folder.join("coretest")),
    ] {
        cfg["paths"][key] = json!(path);
    }
    for key in ["subscription", "profile", "runtime"] {
        cfg["clash"][key] = json!(folder.join(format!("{key}.yaml")));
    }
    let trial = Trial {
        folder: &folder,
        station: &station,
        baseline,
        candidate,
    };
    with_sandbox(&folder, &mut cfg, &station, &exe, &db, |router, _| {
        trial.batches(router, &args.exit_fixture)
    })?;
    ensure!(station.unchanged()?, "final state changed");
    let mut report = evaluate(&folder)?;
    report["baseline_sha256"] = json!(trial.baseline.digest);
    report["candidate_sha256"] = json!(trial.candidate.digest);
    report["exit_fixture_sha256"] = json!(fixture_digest);
    report["recent_replayed"] = json!(folder.join("recent-exits.json").is_file());
    report["sources_sha256"] = json!(source_digest);
    report["source_count"] = json!(args.expected_sources);
    report["controller_restored"] = json!(true);
    report["mihomo_sha256"] = json!(file_sha(&exe)?);
    report["country_db_sha256"] = json!(file_sha(&db)?);
    report["evidence"] = json!(evidence);
    report["scan"] = read(folder.join("runs/live/scan-metrics.json"))?;
    report["verification"] = read(folder.join("runs/live/verify-metrics.json"))?;
    save(&root.join("result.json"), &report)?;
    save(&cwd.join("rust/target/live-result.json"), &report)?;
    println!("{}", report["gates"]);
    Ok(report["accepted"] == true)
}

#[test]
fn trial_json_preserves_historical_sample_bytes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("recent-pool.json");
    save(&path, &json!([{"server": "测试.example", "port": 443}]))?;
    assert_eq!(
        fs::read_to_string(path)?,
        "[\r\n  {\r\n    \"server\": \"测试.example\",\r\n    \"port\": 443\r\n  }\r\n]"
    );
    Ok(())
}

#[test]
fn preflight_checks_budget_sites_and_source_count() {
    let cfg = json!({
        "scan": {}, "verify": {"require": {"gstatic": 204, "google": 204, "cf": 200}}
    });
    let sources = "\u{feff}# comment\n  \nhttps://sample.example\n";
    assert!(validate(&cfg, sources, Some(1)).is_ok());
    assert!(validate(&cfg, sources, Some(2)).is_err());
    assert!(validate(&cfg, "# empty", None).is_err());
    for (section, key, value) in [
        ("network", "control_min_ms", json!(1499)),
        ("scan", "max_profiles", json!(6143)),
        ("scan", "quality_budget", json!(true)),
        ("fetch", "backoff", json!(true)),
        ("fetch", "outage_guard", json!(true)),
        ("fetch", "total_timeout_ms", json!(500)),
        ("verify", "require", json!({"cf": 200})),
    ] {
        let mut bad = cfg.clone();
        bad[section][key] = value;
        assert!(validate(&bad, sources, None).is_err());
    }
}
