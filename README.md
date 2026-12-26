# clash-eval

[![Rust CI](https://github.com/spirlness/clash-eval/actions/workflows/rust.yml/badge.svg)](https://github.com/spirlness/clash-eval/actions/workflows/rust.yml)
[![Release](https://github.com/spirlness/clash-eval/actions/workflows/release.yml/badge.svg)](https://github.com/spirlness/clash-eval/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)

[English](README.en.md) · [五分钟安装](docs/QUICKSTART.md) · [升级与回退](docs/UPGRADE.md) · [路线图](ROADMAP.md)

**cnodes 是给已有 mihomo 环境的个人用户使用的本地命令行工具。** 它从公开订阅中整理候选节点，通过握手和 HTTPS 请求检查当下可用性，生成 Shadowrocket、Clash Meta 订阅，也可更新 Clash Verge 的本地配置。

公开节点由第三方运营。连通性通过并不证明可信，请勿传输敏感信息。完整维护可能临时切换 TUN，默认会发布手机订阅。初次使用请先查看只读计划。

## 快速开始

从 [正式发布页](https://github.com/spirlness/clash-eval/releases) 选择同版本的安装包和 SHA256SUMS.txt。以下是本分支的交付目标，旧版可能没有 Linux 包、向导或 diagnose。缺少对应资产时请从源码构建。

| 系统 | 安装包 | 解压后的入口 |
| --- | --- | --- |
| Windows x64 | `cnodes-版本-windows-x86_64.zip` | `.\cnodes.cmd` |
| Linux x64 GNU | `cnodes-版本-linux-x86_64.tar.gz` | `./cnodes` |

[按平台校验并安装](docs/QUICKSTART.md)。在全新目录中，Windows 用户可依次运行以下命令。

```powershell
.\cnodes.cmd init --dry-run
.\cnodes.cmd init --interactive
.\cnodes.cmd config validate --config config/settings.yaml
.\cnodes.cmd maintain --plan --json --publish none
```

计划中 `data.writes_pc: false` 和 `data.publishes_phone: false` 表示两个目标均不发布。该命令不扫描、不修改网络。若已安装，请先读[升级指南](docs/UPGRADE.md)，不要重新初始化。

源码构建需要 Rust 1.89+。在仓库根运行 `cargo build --locked --release --manifest-path rust/Cargo.toml`。Windows 使用自带脚本，Linux 在仓库根使用 `./rust/target/release/cnodes`。

## 日常入口

| 目标 | 从这里开始 |
| --- | --- |
| 了解命令、指标与目录 | [CLI 参考](docs/CLI.md) · [架构](docs/ARCHITECTURE.md) |
| 维护、订阅服务、守护与恢复 | [运维手册](docs/RUNBOOK.md) · [来源说明](docs/SOURCES.md) |
| 出现错误 | [脱敏排障](docs/TROUBLESHOOTING.md) · [安全报告](SECURITY.md) |
| 参与开发 | [贡献指南](CONTRIBUTING.md) · [变更记录](CHANGELOG.md) · [路线图](ROADMAP.md) |

## 注意

- `config/settings.yaml`（控制器密钥）、`data/`、`output/`、`docs/reports/` 含节点凭据，
  不要提交、外发或粘贴到聊天工具。
- 本项目只处理公开订阅源里的节点，不提供、不托管任何代理服务。

## 许可证与免责声明

- 本项目源码基于 [MIT License](LICENSE) 开源。
- 运行时依赖的第三方组件需由用户按其各自许可证自行准备与使用：
  - `mihomo` 内核（如 Clash Verge 附带的 `verge-mihomo.exe`）遵循 GPL-3.0 许可证；
  - `Country.mmdb`（MaxMind GeoLite2 数据库）遵循 CC BY-SA 4.0 及 MaxMind 相关使用条款。
- **免责声明**：本项目仅用于个人网络连通性评估与技术研究，所有候选源均来自公开网络。请严格遵守所在国家与地区的法律法规，不得将本项目用于任何违法违规用途。
