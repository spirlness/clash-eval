# Troubleshooting

[中文](../TROUBLESHOOTING.md) · [Home](../../README.en.md)

Run in the installation directory. On Windows replace ./cnodes with .\cnodes.cmd. A missing configuration does not prevent reporting.

```sh
./cnodes diagnose
./cnodes diagnose --json --output report.json
```

Reports stay local. Schema 1 contains version, platform, configuration state, dependency presence and a recent run summary. Exit 0 means generation succeeded. Use status --check for health. Choose a new file in a private directory. Review before sharing. Never attach logs, settings, paths, nodes, QR codes, tokens or subscription URLs.

| Symptom | Next step |
| --- | --- |
| missing or invalid_schema | Check the working directory and --config. See [migration](UPGRADE.md) for older versions. |
| invalid_yaml or invalid_config | Run config validate locally. Keep raw errors private. |
| blocked, unsupported or unavailable | Check links, permissions and the 1 MiB input limit. A fresh install may have no summary. |
| Missing or corrupt core / MMDB | Check `--mihomo`, `--clash-dir`, `--mmdb` and custom `paths.coretest`; on Unix run `chmod +x` if not executable; replace empty/corrupt files and run `doctor` before maintenance. |
| Port conflict or controller HTTP 401 / unreachable | For `401`/`403` verify `clash.secret` matches your client; for connection errors verify the client is running, `clash.controller` points to the external controller port and check port conflicts privately. |
| Pending transaction or recovery failure | Stop scheduling/daemon, keep `tun-recovery.json` and backup directories intact, and run `cnodes recover`; use `--config <original> recover` for controller mismatches; inspect corrupt journals via the [operations guide](RUNBOOK.md). |

[Report security issues privately](SECURITY.md).
