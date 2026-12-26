# cnodes command reference

[中文](../CLI.md) · [Home](../../README.en.md) · [Upgrade](UPGRADE.md)

Run from the installation root. Prefix commands with `.\cnodes.cmd` on Windows or `./cnodes` on Linux. Explicit --config wins over CNODES_CONFIG. Relative data paths use CNODES_ROOT or the working directory. Use `--help` on any command for its options.

| Command | Behavior |
| --- | --- |
| init --dry-run | Inspect local candidates without writing. |
| init --interactive | Select paths and confirm in a terminal. Use --mihomo, --clash-dir or --mmdb to pin paths. Plain init is noninteractive. --force resets existing settings after backup. |
| config validate / config migrate | Check schema 2 or preview migration. Only migrate --apply writes. |
| diagnose --json | Offline report, including partially readable installations. Use --output with a new filename. |
| status --check / doctor | Check health or dependencies. These can contact local services. |
| maintain --plan --json --publish none | Offline plan only. Check conflicts, stages and budget before proceeding. |
| maintain --preview | Perform real network checks without publication. May temporarily disable TUN. |
| maintain | Publish phone by default. --publish both also writes PC settings. Do not combine --publish with --apply or --preview. |
| fetch / pool / geo | Download sources, merge candidates and annotate countries. |
| scan / verify | Test handshakes, exits and HTTPS. --bypass auto can temporarily disable TUN. |
| build-phone / build-pc | Generate phone artifacts or preview PC changes. PC --apply writes client files. |
| serve / daemon | Serve subscriptions or combine serving with scheduling. Protect tokens and limit exposure. Stop with Ctrl-C or SIGTERM and wait for cleanup. |
| ops | Windows Task Scheduler only. |
| metrics / resume | Inspect run metrics or resume an eligible checkpoint. |
| recover | Resolve interrupted transactions. Restore a completed publication separately from backup. Check --help and the matching backup first. |
| prune | Preview cleanup before considering --apply. |

A run records stages and counts under data/runs. Do not share this tree. On interruption stop scheduling, preserve backups, and check recovery before retrying. See [troubleshooting](TROUBLESHOOTING.md), [operations](../RUNBOOK.md) and [architecture](../ARCHITECTURE.md).
