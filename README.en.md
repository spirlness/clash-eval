# clash-eval · cnodes

[中文](README.md) · [Five-minute setup](docs/en/QUICKSTART.md) · [Upgrade and rollback](docs/en/UPGRADE.md) · [Roadmap](docs/en/ROADMAP.md)

cnodes is a local CLI for people who already run mihomo. It collects public subscription entries, checks handshakes and HTTPS connectivity, then builds subscriptions for Shadowrocket and Clash Meta. Updating a local Clash Verge profile is optional.

**A working proxy can still be untrustworthy.** Avoid sending sensitive traffic through public nodes. Real maintenance may temporarily change TUN and publishes the phone subscription by default. Start with a read-only plan.

## Get started

Choose a Windows x64 ZIP or Linux x64 GNU tar.gz and SHA256SUMS.txt from the [same release](https://github.com/spirlness/clash-eval/releases). Older releases may lack Linux assets, the wizard or diagnostics. Follow the [platform instructions](docs/en/QUICKSTART.md) to verify the download. Existing users should [upgrade](docs/en/UPGRADE.md) instead of initializing again.

From source, use Rust 1.89+ and run `cargo build --locked --release --manifest-path rust/Cargo.toml` from the repository root. Use `.\cnodes.cmd` on Windows or `./rust/target/release/cnodes` on Linux.

## Using cnodes

See the [command reference](docs/en/CLI.md) for maintenance, daemon operation and recovery, or [troubleshooting](docs/en/TROUBLESHOOTING.md) for a shareable report. Detailed [architecture](docs/ARCHITECTURE.md) and [operations](docs/RUNBOOK.md) are in Chinese. [Contributions](CONTRIBUTING.md) and [private security reports](SECURITY.md) are welcome.

[MIT](LICENSE). Supply mihomo and Country.mmdb separately under their respective licenses. The project does not operate a proxy service. Use only authorized resources and comply with local law.
