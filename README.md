# <img src="docs/assets/cnodes.svg" width="26" height="26" alt=""> clash-eval · cnodes

[![Rust CI](https://github.com/spirlness/clash-eval/actions/workflows/rust.yml/badge.svg)](https://github.com/spirlness/clash-eval/actions/workflows/rust.yml)
[![GitHub Release](https://img.shields.io/github/v/release/spirlness/clash-eval)](https://github.com/spirlness/clash-eval/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)

[English](README.en.md) · [下载](https://github.com/spirlness/clash-eval/releases) · [安装指南](docs/QUICKSTART.md) · [升级与回退](docs/UPGRADE.md) · [命令参考](docs/CLI.md)

**用本机的 mihomo 验证公开节点，生成 Shadowrocket 和 Clash Meta 订阅。**

`cnodes` 是用 Rust 编写的本地命令行工具，适合已经在使用 mihomo 的个人用户。它合并多个订阅源，在你的网络上测试候选节点，再按地区和质量选出要保留的节点。你也可以让它直接更新 Clash Verge 配置。

> [!WARNING]
> 公开节点由第三方运营。通过 HTTPS 验证只说明当时能连通，请勿用它们传输敏感信息。首次使用先看离线计划。实际维护可能临时关闭 TUN，默认会更新手机订阅。

## cnodes 如何筛选节点？

| 使用时的疑问 | 处理方式 |
| --- | --- |
| 多个来源里有重复节点怎么办？ | 合并 YAML、Base64 和 URI 订阅。同一端点的不同凭据和协议参数分别验证。 |
| 端口能连，网站也能打开吗？ | 检查 TCP、握手和出口 IP，再通过隔离的 mihomo 实例访问指定 HTTPS 站点。 |
| 候选太多，先测哪些？ | 优先复查当前订阅和近期可用的配置，剩余名额按端点轮换。 |
| 会改动电脑配置吗？ | 生成手机订阅和二维码，电脑端默认只预览，选择写入时先备份。 |
| 中途退出怎么办？ | 根据 TUN 原状态和事务记录恢复，符合条件的任务可从检查点续跑。 |
| 如何自动维护？ | 用 `daemon` 定时更新，用 `history` 和 `metrics` 查看结果与耗时。 |

### 离线终端演示

![cnodes 校验配置、预览不发布的维护计划，再查看合成历史记录](docs/assets/terminal.gif)

演示回放了真实 CLI 输出，校验结果仅展示 `data` 字段，历史记录使用合成样本并省略时间戳。示例中计划无冲突，12 份配置有 8 份通过 HTTPS 验证，两端均未发布。

## 从候选节点到订阅

```mermaid
flowchart TD
    A["汇集订阅源"] --> B["清洗与去重"]
    B --> C["TCP、握手与出口探测"]
    C --> D["HTTPS 验证"]
    D --> E["按质量选点"]
    E --> F["Shadowrocket"]
    E --> G["电脑配置预览"]
    E --> H["Clash Meta"]
    G -->|选择写入时| I["备份原配置"]
    I --> J["更新 Clash Verge"]
```

**一次维护的结果** · [2026-12-25 Windows 隔离实测](https://github.com/spirlness/clash-eval/blob/v2.0.1/docs/benchmarks/20261225-p0-p1.md#实网维护)

| 评估阶段 | 实测结果 |
| --- | ---: |
| 订阅来源 | 57 |
| 候选配置 | 40,643 |
| 扫描预算 | 6,144 |
| 握手通过 | 56 |
| HTTPS 通过 / 已验证 | 37 / 39 |
| 手机端选中 | 4 |
| 电脑端选中 | 25 |

这次运行只抽测了候选池中的一部分配置。两端按各自的规则选点。该候选版在另一项测试中未通过固定出口保留检查。

## 快速开始

已有安装请按[升级指南](docs/UPGRADE.md)操作，跳过初始化。新安装请在可写的空目录中准备文件。实际扫描前需准备可信的 mihomo、客户端配置目录和 `Country.mmdb`，并确保控制器可访问。

### 1. 选择安装方式

- **Windows x64** · 从 [v2.1.0 正式版](https://github.com/spirlness/clash-eval/releases/tag/v2.1.0) 下载 `cnodes-v2.1.0-windows-x86_64.zip` 和 `SHA256SUMS.txt` 到同一目录。按下方步骤校验并解压后，在解压目录使用 `.\cnodes.cmd`。
- **Linux x64 GNU** · 从 [v2.1.0 正式版](https://github.com/spirlness/clash-eval/releases/tag/v2.1.0) 下载 `cnodes-v2.1.0-linux-x86_64.tar.gz` 和 `SHA256SUMS.txt`，按[安装指南](docs/QUICKSTART.md)校验并解压后使用 `./cnodes`；也可从源码构建使用 `./rust/target/release/cnodes`。
- **其他版本** · 查看[发布资产](https://github.com/spirlness/clash-eval/releases)并按[安装指南](docs/QUICKSTART.md)核验 SHA-256。

<details>
<summary>Windows v2.1.0 校验与解压 · 在下载目录中打开 PowerShell</summary>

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

**从源码构建**需要 Rust 1.89+。在仓库根目录执行，后续命令也在这里运行。

```sh
cargo build --locked --release --manifest-path rust/Cargo.toml
```

### 2. 初始化并检查离线计划

逐行执行，遇到错误立即停止。第一行只预览探测结果，核对路径后再运行第二行。`init` 会写入本地配置和缺失的种子文件，可能复制数据库。路径有误时先查看 `init --help` 中的 `--mihomo`、`--clash-dir` 和 `--mmdb`。

**Windows · PowerShell**

```powershell
.\cnodes.cmd init --dry-run
.\cnodes.cmd init
.\cnodes.cmd config validate --config config/settings.yaml
.\cnodes.cmd maintain --plan --json --publish none
```

**Linux · Bash（源码构建）**

```bash
./rust/target/release/cnodes init --dry-run
./rust/target/release/cnodes init
./rust/target/release/cnodes config validate --config config/settings.yaml
./rust/target/release/cnodes maintain --plan --json --publish none
```

> [!TIP]
> v2.1.0 起已内置交互式初始化向导 `init --interactive` 与脱敏诊断 `diagnose`。在交互终端中可用 `init --interactive` 替换上面的第二行，确认后输入 `y` 写入；自动化脚本继续使用普通 `init`。

### 3. 读懂结果

配置校验应成功退出。最后一条命令只读本地文件，不联网、不切换 TUN。以下为正常计划的 JSON 节选。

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

两项发布标记均为 `false`，表示计划不发布到任一端。`changes_tun_possible` 提醒你**实际执行**时可能切换 TUN。若 `conflicts` 非空或存在待恢复事务，先[排查原因](docs/TROUBLESHOOTING.md)，即使命令退出码为 0 也应暂停。

## 第一次维护与日常使用

下方只列子命令，运行时加上前面的命令入口，例如 `.\cnodes.cmd doctor`。先检查环境，再根据目标选择一条维护命令。预览后再发布会重新执行维护。

- `doctor` · 检查依赖和控制器 — 可能访问本机服务
- `maintain --preview` · 联网评估，不发布新订阅 — 真实扫描、写入运行记录，可能切换 TUN 或恢复未完成的事务
- `maintain` · 更新手机订阅 — 默认联网维护，电脑端仅预览
- `maintain --publish both` · 同时更新 Clash Verge — 联网维护，发布手机订阅并写入电脑配置
- `history --last 1` · 查看最近一次结果 — 查看 HTTPS 合格数、发布状态和各阶段耗时
- `status --check` · 检查服务与订阅 — 检查本机服务，异常时返回非零退出码

`doctor` 也会检查手机订阅 HTTP 内容。首次发布并启动服务前，这一项可能失败。内核、控制器或恢复记录异常时，请先排查。

**离线查看请保留 `--plan`。** 单用 `--publish none` 仍会联网。`--publish` 不能与 `--apply` 或 `--preview` 混用。

<details>
<summary>Windows 快捷控制台预览 · 双击 start.cmd</summary>

```text
                 clash-eval 快捷控制台
============================================================
  [1] 一键维护并下发（推荐：高并发更新手机 + 电脑端）
  [2] 仅更新手机端（高并发，电脑端仅预览）
  [3] 查看当前状态与计划任务
  [4] 启动 / 重启手机订阅服务
```

以上为菜单节选。首次打开可用 `[3]` 查看状态。`[2]` 更新手机订阅，`[4]` 启动或重启订阅服务。`[1]` 和 `[7]` 会写入电脑配置。按 `[0]` 退出。

</details>

### 在手机上使用订阅

发布成功后，默认发布目录为 `output/shadowrocket/`。Shadowrocket 使用 `shadowrocket-sub.txt`，Clash Meta 使用 `clash.yaml`。发布文件和启动 HTTP 服务是两个步骤。

- **仅在本机检查**时，运行 `serve --bind 127.0.0.1`。手机无法通过此地址访问。
- **在可信局域网内导入**时，确认令牌已启用，再运行 `serve`。默认监听 `0.0.0.0:59192`。在交互终端中找到对应的完整订阅地址或二维码页，用手机导入。服务需保持运行才能刷新订阅。

HTTP 路径令牌控制访问，传输内容仍为明文。请勿将服务暴露到公网，或分享链接、二维码和令牌。详见[订阅服务与运维](docs/RUNBOOK.md)。

## 文档与贡献

- **安装、迁移或回退** · [安装指南](docs/QUICKSTART.md) · [升级与回退](docs/UPGRADE.md)
- **调整选点、定时维护或恢复事务** · [命令参考](docs/CLI.md) · [运维手册](docs/RUNBOOK.md) · [来源说明](docs/SOURCES.md)
- **定位问题或私下报告漏洞** · [脱敏排障](docs/TROUBLESHOOTING.md) · [安全策略](SECURITY.md)
- **理解代码与验证结果** · [架构设计](docs/ARCHITECTURE.md) · [测试指南](docs/TESTING.md) · [性能验证](rust/README.md#性能验证)
- **参与开发** · [贡献指南](CONTRIBUTING.md) · [变更记录](CHANGELOG.md) · [路线图](ROADMAP.md)

提交反馈前请人工检查并脱敏。`config/settings.yaml`、`data/`、`output/`、`coretest/`、`docs/reports/` 和备份可能含密钥、节点凭据或本机路径，请勿提交或外发。

## 许可与使用范围

源码采用 [MIT 许可证](LICENSE)。请自行准备 mihomo 和 `Country.mmdb`，并遵守各自的许可证和数据使用条款。本项目仅供个人网络连通性评估与技术研究，不提供或托管代理服务。请仅使用获授权的资源并遵守当地法律法规。
