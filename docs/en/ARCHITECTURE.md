# How cnodes evaluates a subscription

[中文](../ARCHITECTURE.md) · [Home](../../README.en.md) · [Operations](RUNBOOK.md) · [Security](SECURITY.md)

A feed supplies candidate connection profiles. A successful check describes one network path at one point in time. The operator of a public node can still be untrustworthy.

## Where decisions happen

| Rust crate | Responsibility |
| --- | --- |
| `cnodes-cli` | Parse options, handle setup and planning, acquire the maintenance lock and report exit codes. |
| `cnodes-core` | Coordinate downloads, evaluation, publication, recovery and scheduling. |
| `cnodes-domain` | Define versioned settings, protocol rules, candidate types, quality checks and selection policy. |
| `cnodes-runtime` | Manage temporary cores, sockets, bypass selection, TUN recovery, file transactions and Windows tasks. |

The CLI loads schema 2 settings. An explicit `--config` takes precedence over `CNODES_CONFIG` and the default `config/settings.yaml`. The working directory or `CNODES_ROOT` determines the base for data paths. Mode and throughput overrides apply to a snapshot of the settings.

## Follow a profile through one run

1. **Fetch.** Read `config/sources.txt`, download bounded responses and record per-source outcomes in `sources.index.json`. Failed downloads do not replace complete input files.
2. **Pool.** Parse YAML, Base64 and URI input. Normalize supported parameters, compare with the baseline and write `pool.json` and `new.json`. Two entries can share a host and port while requiring different handshakes.
3. **Scan.** Prioritize current subscriptions and recent successes, then rotate endpoints within the budget. Reuse TCP reachability by endpoint. Check individual profiles through a temporary core, retest and probe the exit IP. `scan.json` contains the results. Optional geographic filtering uses server locations, which can differ from exit locations.
4. **Verify.** Send concurrent requests for one profile to the configured targets. The worker waits for those requests before switching its core to the next profile. Connection pooling across profiles would invalidate attribution. Results go to `verified.json`.
5. **Select.** The required sites in `verify.require` determine eligibility. Builders consume a `VerifiedBatch`. Older records can carry a boolean result alone. When site details exist they must meet the current requirements. Treat run directories as trusted local state.
6. **Publish.** The phone builder applies regional quotas and protocol support. The PC builder produces a preview and can recheck retained entries. The two outputs can have different counts.

## Isolation and recovery

Temporary mihomo instances have separate work directories, ports and controller credentials. A worker can reuse a compatible core across stages. It must finish the previous node's requests before switching. The direct-path check protects measurements from accidental routing through the user's existing proxy.

When TUN must be disabled, cnodes records its original state in `data/tun-recovery.json` first. It checks the route, attempts restoration on exit and verifies the controller state. A pending record survives failed recovery. The next locked operation can retry recovery, including during a live preview.

Phone publication stages a complete generation under the output root and switches the active pointer. The HTTP server reads that generation. PC publication backs up the subscription, profile and runtime, journals their targets, reloads the client and checks the result. A failure can trigger rollback. The phone and PC steps commit separately.

## Observability

The default run tree is `data/runs/<run>/`. A maintenance run updates `summary.json` as stages finish. `checkpoint.json` records resumable work after pooling and scanning. The scanner and verifier also write stage metrics. Manual stages write their own records. Use `history` to inspect a run and `metrics` or `compare` to investigate changes under comparable workloads.

The daemon waits between runs without holding the maintenance lock. Manual runs and scheduled work still contend for that lock. See the [operations guide](RUNBOOK.md) for interruption handling and the [test guide in Chinese](../TESTING.md) for isolated replay and release checks.
