# <img src="docs/assets/cnodes.svg" width="26" height="26" alt=""> clash-eval · cnodes

[![Rust CI](https://github.com/spirlness/clash-eval/actions/workflows/rust.yml/badge.svg)](https://github.com/spirlness/clash-eval/actions/workflows/rust.yml)
[![GitHub Release](https://img.shields.io/github/v/release/spirlness/clash-eval)](https://github.com/spirlness/clash-eval/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)

[中文](README.md) · [Download](https://github.com/spirlness/clash-eval/releases) · [Installation](docs/en/QUICKSTART.md) · [Upgrade and rollback](docs/en/UPGRADE.md) · [CLI reference](docs/en/CLI.md)

**Test public proxies with your local mihomo installation and build subscriptions for Shadowrocket and Clash Meta.**

`cnodes` is a Rust CLI for people who already run mihomo. It collects candidates from multiple subscriptions, tests a selection on your network, and picks nodes by region and quality. You can also use it to update a local Clash Verge profile.

> [!WARNING]
> Third parties operate public proxies. A successful HTTPS check only shows that a site was reachable at the time. Keep sensitive traffic off public nodes. Start with an offline plan. A live run can temporarily disable TUN and updates the phone subscription by default.

## What does cnodes check?

| Question | How cnodes answers it |
| --- | --- |
| Do two entries point to the same server? | Merge YAML, Base64 and URI feeds. Test different credentials and protocol settings separately. |
| Can a node reach the sites I use? | Check TCP, the handshake and exit IP, then send HTTPS requests to required sites through isolated mihomo instances. |
| How much gets scanned? | Prioritize existing selections and recent successes, then rotate endpoints within the scan budget. |
| What changes on my devices? | Generate phone subscriptions and QR codes. Preview PC changes and back up files before applying them. |
| What if a run stops? | Check the saved TUN state and transaction journal. Recover pending writes and resume eligible checkpoints. |
| Can I leave it running? | Schedule updates with `daemon` and review stage timings with `history` and `metrics`. |

### Offline terminal demo

![cnodes validates settings, plans a run without publishing and reads a sample history](docs/assets/terminal.gif)

Real CLI output with a synthetic history. The replay shows the validation `data` field and omits timestamps. The Chinese output shows zero conflicts, 8 of 12 HTTPS checks passing and no publication to either device.

## From public sources to a subscription

```mermaid
flowchart TD
    A["Collect feeds"] --> B["Clean and deduplicate"]
    B --> C["TCP, handshake and exit checks"]
    C --> D["HTTPS checks"]
    D --> E["Select nodes"]
    E --> F["Shadowrocket"]
    E --> G["Preview PC settings"]
    E --> H["Clash Meta"]
    G -->|If applying| I["Back up settings"]
    I --> J["Update Clash Verge"]
```

**One maintenance run** · [Windows test in an isolated directory, December 25, 2026 (Chinese)](https://github.com/spirlness/clash-eval/blob/v2.0.1/docs/benchmarks/20261225-p0-p1.md#实网维护)

| Stage | Result |
| --- | ---: |
| Feeds | 57 |
| Candidate profiles | 40,643 |
| Scan budget | 6,144 |
| Handshakes passed | 56 |
| HTTPS passed / tested | 37 / 39 |
| Phone picks | 4 |
| PC picks | 25 |

This run sampled the pool. Phone and PC selection use different criteria. The candidate build failed a separate check for retention of previously observed exit IPs.

## Quick start

Already installed? Follow the [upgrade guide](docs/en/UPGRADE.md) and skip initialization. For a new installation, start in an empty writable directory. Before a live scan, prepare a trusted mihomo executable, your client configuration directory and `Country.mmdb`. Make sure the controller is reachable.

### 1. Choose an installation method

- **Windows x64** · Get `cnodes-v2.1.0-windows-x86_64.zip` and `SHA256SUMS.txt` from [v2.1.0](https://github.com/spirlness/clash-eval/releases/tag/v2.1.0). Save both in one directory. Verify and extract below, then run `.\cnodes.cmd` from the extracted directory.
- **Linux x64 GNU** · Get `cnodes-v2.1.0-linux-x86_64.tar.gz` and `SHA256SUMS.txt` from [v2.1.0](https://github.com/spirlness/clash-eval/releases/tag/v2.1.0). Follow the [setup guide](docs/en/QUICKSTART.md) to verify and extract, then run `./cnodes` (or build from source and run `./rust/target/release/cnodes`).
- **Other versions** · Check the [release assets](https://github.com/spirlness/clash-eval/releases) and verify SHA-256 with the [setup guide](docs/en/QUICKSTART.md).

<details>
<summary>Verify and extract Windows v2.1.0 · open PowerShell in the download directory</summary>

```powershell
$ErrorActionPreference = 'Stop'
$zip = 'cnodes-v2.1.0-windows-x86_64.zip'
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash
$sums = Get-Content SHA256SUMS.txt
if ($sums -notcontains "$hash  $zip") {
    throw 'Checksum mismatch'
}
if (Test-Path cnodes-local) {
    throw 'Use a clean directory'
}
Expand-Archive $zip cnodes-local
Set-Location -LiteralPath cnodes-local
```

</details>

**Building from source?** Use Rust 1.89+ and run this command from the repository root. Stay in that directory for the remaining steps.

```sh
cargo build --locked --release --manifest-path rust/Cargo.toml
```

### 2. Initialize and inspect the offline plan

Run one line at a time and stop on errors. The first line previews detected paths. Check them before running the second line, which writes local settings, creates a missing seed file and may copy the database. To correct a path, see `--mihomo`, `--clash-dir` and `--mmdb` in `init --help`.

**Windows · PowerShell**

```powershell
.\cnodes.cmd init --dry-run
.\cnodes.cmd init
.\cnodes.cmd config validate --config config/settings.yaml
.\cnodes.cmd maintain --plan --json --publish none
```

**Linux · Bash (source build)**

```bash
./rust/target/release/cnodes init --dry-run
./rust/target/release/cnodes init
./rust/target/release/cnodes config validate --config config/settings.yaml
./rust/target/release/cnodes maintain --plan --json --publish none
```

> [!TIP]
> Starting with v2.1.0, `init --interactive` and redacted `diagnose` are built in. In a terminal you can replace the second line with `init --interactive` and enter `y` to confirm writes; keep plain `init` for scripts.

### 3. Check the result

Configuration validation should exit successfully. The last command only reads local files. It makes no network requests and leaves TUN unchanged. A typical plan includes these fields.

```json
{
  "data": {
    "publish_target": "none",
    "writes_pc": false,
    "publishes_phone": false,
    "changes_tun_possible": true,
    "tun_recovery_pending": false,
    "conflicts": []
  }
}
```

Both publication flags are `false`, so the plan leaves both subscriptions unchanged. `changes_tun_possible` warns that a **live run** may change TUN. If `conflicts` contains any entries or recovery is pending, [investigate](docs/en/TROUBLESHOOTING.md) before continuing, even if the command exited with code 0.

## First run and everyday commands

Add the command prefix from step 1 to each entry, as in `.\cnodes.cmd doctor`. Check your environment first, then choose one maintenance command. Publishing after a preview runs maintenance again.

- `doctor` · Check dependencies and the controller — May contact local services
- `maintain --preview` · Test without publishing new subscriptions — Scans live, records results and may change TUN or recover unfinished transactions
- `maintain` · Update the phone subscription — Runs live and previews PC changes by default
- `maintain --publish both` · Also update Clash Verge — Runs live, publishes the phone subscription and writes PC settings
- `history --last 1` · Review the last run — Shows HTTPS pass counts, publication status and stage timings
- `status --check` · Check services and subscriptions — Checks local services and exits with a nonzero code on failure

`doctor` also checks the phone subscription over HTTP. That check can fail before you publish and start the service. Resolve any core, controller or recovery errors before scanning.

**Keep `--plan` for offline checks.** Using `--publish none` alone still runs live. Do not combine `--publish` with `--apply` or `--preview`.

<details>
<summary>Windows console preview · double-click start.cmd</summary>

```text
                 clash-eval 快捷控制台
============================================================
  [1] 一键维护并下发（推荐：高并发更新手机 + 电脑端）
  [2] 仅更新手机端（高并发，电脑端仅预览）
  [3] 查看当前状态与计划任务
  [4] 启动 / 重启手机订阅服务
```

The console is in Chinese. This excerpt shows the first four options. Start with `[3]` for status and scheduled tasks. `[2]` updates the phone subscription and `[4]` starts or restarts its service. Both `[1]` and `[7]` write PC settings. Press `[0]` to exit.

</details>

### Import a subscription on your phone

By default, cnodes publishes files under `output/shadowrocket/`. Shadowrocket uses `shadowrocket-sub.txt` and Clash Meta uses `clash.yaml`. Publishing the files and starting the HTTP service are separate steps.

- **For a local check**, run `serve --bind 127.0.0.1`. Your phone cannot connect to this loopback address.
- **For a trusted LAN**, confirm that token protection is enabled, then run `serve`. It listens on `0.0.0.0:59192` by default. Import the full subscription URL or use the QR page shown in the interactive terminal. Keep the service running for refreshes.

The URL token controls access. HTTP still sends the contents in clear text. Keep the service off the public internet and keep links, QR codes and tokens private. See the [operations guide](docs/en/RUNBOOK.md).

## Documentation and contributing

- **Install, migrate or roll back** · [Installation](docs/en/QUICKSTART.md) · [Upgrade and rollback](docs/en/UPGRADE.md)
- **Tune selection, schedule updates or recover** · [CLI reference](docs/en/CLI.md) · [Operations](docs/en/RUNBOOK.md) · [Sources (Chinese)](docs/SOURCES.md)
- **Investigate an issue or report a vulnerability privately** · [Troubleshooting](docs/en/TROUBLESHOOTING.md) · [Security policy](docs/en/SECURITY.md)
- **Explore the implementation and test results** · [Architecture](docs/en/ARCHITECTURE.md) · [Testing (Chinese)](docs/TESTING.md) · [Benchmarks (Chinese)](rust/README.md#性能验证)
- **Contribute** · [Contribution guide](CONTRIBUTING.md) · [Changelog](CHANGELOG.md) · [Roadmap](docs/en/ROADMAP.md)

Review and redact reports before sharing. Never post `config/settings.yaml`, `data/`, `output/`, `coretest/`, `docs/reports/` or backups. They may contain secrets, node credentials or local paths.

## License and scope

The source code is available under the [MIT License](LICENSE). Supply mihomo and `Country.mmdb` separately and follow their respective licenses and data terms. This project is for personal connectivity assessment and technical research. It does not provide or host proxy services. Use only authorized resources and follow local laws.
