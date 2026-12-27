# Operating cnodes

[中文](../RUNBOOK.md) · [Home](../../README.en.md) · [Commands](CLI.md) · [Security](SECURITY.md)

Run commands from the installation root. Prefix each subcommand with `.\cnodes.cmd` on Windows, `./cnodes` in a Linux archive or `./rust/target/release/cnodes` in a Linux source checkout. For a new installation follow [setup](QUICKSTART.md). For existing settings use [upgrade and rollback](UPGRADE.md).

## Before the first live run

1. Check `config validate --config config/settings.yaml`. On a schema error, review migration before making changes. Keep backups private.
2. Run `maintain --plan --json --publish none`. Check the scan budget, bypass mode, target and conflicts. Resolve missing source files and pending recovery before continuing. Planning does not contact the controller or prove reachability.
3. Use `doctor` to check the core, database, controller and ports. Expect the phone HTTP check to fail until the service has a published subscription. Address other failures individually.
4. Review the trusted source list and client paths. Choose a time when a temporary TUN change will not interrupt critical work.

## Choose a run

| Goal | Command |
| --- | --- |
| Live evaluation with private previews | `maintain --preview` |
| Refresh phone files and preview the PC profile | `maintain` |
| Refresh both devices | `maintain --publish both` |
| Cap a quick scan at 1,024 profiles | `maintain --mode quick` |
| Scan the full pool with normal verification sampling | `maintain --mode full` |

The last two commands also publish phone files by default. Use `--plan` to inspect a proposed command offline. Use `--preview` for a real scan without new publication. Remove explicit `--publish` before adding `--preview`. Every live run can recover pending transactions, write local data and temporarily change TUN. A later publication repeats the checks.

The default direct path can temporarily disable TUN. With `--bypass auto` the tool tries a bypass and can fall back to changing TUN. Explicit `interface` or `process` modes stop if the requested bypass cannot be established. Check platform support first.

## Verify the result

Read `history --last 1` for HTTPS pass counts, stage times and the two publication flags. Review `data/runs/<run>/summary.json` privately for failures. The phone preview is under `phone-preview/` in that run. The PC preview is `pc-preview.yaml`. An empty eligible phone selection can stop publication. Check the last active generation before assuming it changed.

For manual runs keep the run name returned by `fetch`. Pass the same `--run` to `pool`, `scan`, `verify` and the builders so another scheduled run cannot change the input. `build-pc` previews by default. `build-pc --apply` changes the client. The controller and existing runtime must be available for rollback.

## Serve and schedule

Start with `serve --bind 127.0.0.1` to check the current generation locally. To import on a phone, review [token and LAN precautions](SECURITY.md) first. On a trusted LAN, `serve` listens on all IPv4 interfaces, normally on port 59192. Use the complete tokenized URL shown in an interactive terminal. The server offers `shadowrocket-sub.txt`, `clash.yaml` and a QR page. Keep it running for refreshes.

Run `status --check` after publication and service startup. It checks content as well as reachability. If an import fails, compare `phone.host`, port, token and active output directory. A bind address controls listening. It does not rewrite the host in existing QR codes.

For unattended use, stop a standalone server before starting `daemon --daily-at 03:17`. It serves files and schedules maintenance. Use `--interval-hours 6` instead of a daily time for periodic runs. Add `--apply` only to enable PC writes. Windows Task Scheduler is another option via `ops install`. Inspect `ops status` and avoid duplicate schedules. Stop the daemon with Ctrl+C and allow cleanup to finish.

## Interruptions and rollback

- **Busy lock (7).** Wait for the other operation to finish. Stop duplicate scheduling before attempting recovery.
- **Interrupted operation.** Preserve the original directory, settings, controller and backups. Check `status` and `data/tun-recovery.json`. Restore controller access, then run `recover --json` with the original settings. This can write files and controller state. Verify TUN against its saved state.
- **PC publication failed (9) or recovery failed (10).** Code 9 indicates rollback. For 10, stop scheduling and inspect `apply-journal.json` in the matching backup. Check paths, hashes and controller access. Keep pending records until recovery succeeds. Never edit a journal to force completion.
- **Resume.** Use `resume --run <name>` within an hour of an eligible checkpoint with the same inputs, binary, configuration and dependencies. Repeat `--apply` if originally requested. HTTPS checks run again. A phone generation may be republished. Start fresh after PC publication has begun or inputs have changed.
- **Undo a completed update.** Recovery handles outstanding transactions. To undo a committed update, stop scheduling, preserve current files and restore the matching subscription, profile and runtime from the same backup using the journal's target mapping. Reload the client and verify its state. See [rollback](UPGRADE.md) before changing binaries.

## Maintenance hygiene

Use `sources status` for recent source failures and `metrics --last 5` for stage trends. `sources check` downloads feeds. Preview retention with `prune` and review every path before considering `prune --apply`. Keep recent working generations, recovery state and rollback copies. Use [troubleshooting](TROUBLESHOOTING.md) before sharing a report.
