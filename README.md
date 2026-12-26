# clash-eval

[![Rust CI](https://github.com/spirlness/clash-eval/actions/workflows/rust.yml/badge.svg)](https://github.com/spirlness/clash-eval/actions/workflows/rust.yml)
[![Release](https://github.com/spirlness/clash-eval/actions/workflows/release.yml/badge.svg)](https://github.com/spirlness/clash-eval/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)

个人免费节点流水线：从公开订阅源抓取节点，经直连扫描和真实流量验证后，下发到
电脑端 Clash Verge（mihomo）、手机端 Shadowrocket 以及通用 Clash Meta 客户端。默认在本机手动执行，也可通过
`daemon` 跨平台常驻守护，或通过 `ops` 安装 Windows 计划任务，实现每日维护与订阅服务持久化。

设计目标：**可重复、可检查、可回滚**——每步落盘证据，出错不破坏正在使用的网络。
节点"当天有效"，不承诺长期可用；当前线上状态以 `.\cnodes.cmd status` 为准。

## 快速开始

Windows 用户可下载 [最新 Release](https://github.com/spirlness/clash-eval/releases/latest) 的完整 ZIP，按 SHA256SUMS.txt 校验并解压，直接使用 cnodes.cmd，无需安装 Rust。请先执行 `.\cnodes.cmd init --dry-run` 检查探测结果，再执行 `.\cnodes.cmd init` 和 `.\cnodes.cmd doctor`。扫描和验证可能临时切换 TUN。

从源码构建时，锁定依赖要求 Rust 1.89+。构建与测试使用已提交的 `rust/Cargo.lock`。

```powershell
cargo build --locked --release --manifest-path rust\Cargo.toml
.\cnodes.cmd init
```

`cnodes init` 会自动探测本机 Clash Verge / Mihomo Party 路径、控制器端口、密钥、生成随机手机订阅令牌 `phone.token`，并尝试准备 `coretest/Country.mmdb` 与种子订阅 `data/pc-subscription.yaml`（可加 `--dry-run` 预览，覆盖原有配置请加 `--force`）。随后用 `.\cnodes.cmd status` 核对本机配置。分步维护、
电脑下发和计划任务见 [运维手册](docs/RUNBOOK.md)。构建检查见 [Rust 实现说明](rust/README.md#测试)。

## 日常入口

### v2 契约预览命令（开发分支）

### 从 v1.3.0 升级到 v2.0（配置迁移）

```powershell
.\cnodes.cmd config migrate --config config/settings.yaml            # 预览迁移后的 v2 配置
.\cnodes.cmd config migrate --apply --config config/settings.yaml   # 备份为 .v1.bak 并写入 schema_version: 2
.\cnodes.cmd config validate --config config/settings.yaml
```

v2 生产命令要求配置包含 `schema_version: 2`。升级前可继续使用 1.3.0 程序运行；迁移后回滚 1.3.0 程序前，可将 `settings.yaml.v1.bak` 复制回 `settings.yaml`。全新安装可直接执行 `cnodes init`，生成的即为 v2 格式配置。

在 v2 分支中可以单独使用以下只读接口验证强类型配置与执行计划：

```powershell
.\cnodes.cmd config validate --config config/settings.yaml
.\cnodes.cmd maintain --plan --json --config config/settings.yaml
```

`config validate` 要求配置带有 `schema_version: 2`，补齐默认值后检查字段类型、取值范围和端口冲突，拒绝未知键及 1.x 无版本配置。生产命令拒绝未迁移的旧配置。迁移预览会隐藏密钥和地址，不能直接用作配置。已有备份与源文件内容不同时会停止迁移，重复迁移 v2 文件不写入磁盘。

`maintain --plan --json` 显示模式、发布目标、有效预算、阶段和冲突，不创建运行目录、不访问网络、不切换 TUN。默认目标为 `phone`，`--publish none` 只生成预览，`--publish both` 同时下发电脑。使用 `--publish` 时不能再传 `--apply` 或 `--preview`。预算 0 表示不限。

### 旧版退役演练（只读）

```powershell
.\cnodes.cmd retire-check --root <旧版根目录>
```

该命令不停止进程或删除任何文件，只检查 `tun-recovery.json` 与备份目录中的 `apply-journal.json` 是否已完结（`committed` 或 `restored`）。若存在未完结事务则返回退出码 `10`，并输出需要人工处理的项；否则输出安全退役检查清单与回滚演练步骤。

Windows 日常推荐直接双击根目录的 `start.cmd` 打开交互式中文控制台（一键高并发维护并下发、自动旁路维护（必要时临时关闭 TUN） `[7]`、查状态、重启手机订阅服务、续跑；也可在终端执行 `.\start.cmd 1`..`8` 直达对应功能）。空回车仅刷新菜单。[5] 续跑原本要求下发电脑的维护，[8] 续跑手机更新或预览。

开发期间可以用 `.\cnodes-dev.cmd` 运行独立构建。它与 `.\cnodes.cmd` 共享本机配置和数据，
不会自动替换计划任务使用的程序。两者执行维护时都可能改变线上状态。


```powershell
.\cnodes.cmd doctor
.\cnodes.cmd status --json --check
.\cnodes.cmd history --last 5
.\cnodes.cmd sources status
```

首次开发先执行 `.\rust\check.ps1 -Suite Fast`。完整验证、模拟故障、基准和独立构建见
[测试开发指南](docs/TESTING.md)。维护模式和恢复限制见[运维手册](docs/RUNBOOK.md#维护模式和续跑)。

## 运行指标

```powershell
.\cnodes-dev.cmd metrics --last 5
.\cnodes-dev.cmd metrics --run $run
.\cnodes-dev.cmd compare --base $before --candidate $after
```

这两个命令仅读取已有运行目录，输出 JSON，不访问控制器或手机服务。运行名来自 history。
测试入口及验收要求见 [测试开发指南](docs/TESTING.md)。

## 命令

| 命令 | 作用 | 关键参数 |
| --- | --- | --- |
| `init` | 自动探测本机 Clash 客户端并生成 `config/settings.yaml` | `--dry-run` `--force` `--clash-dir` `--mihomo` `--mmdb` |
| `fetch` | 下载候选源并生成 `sources.index.json` | `--sources` `--workers` |
| `pool` | 解析源并合并候选池 | `--dir` `--base` |
| `geo` | 标注服务器国别（按国家扫描前使用） | `--country` |
| `scan` | 按预算选样，依次 TCP → 握手 → 复测 → 并发出口探测 | `--country` `--all` `--no-sub` `--limit` `--bypass` |
| `verify` | 并发请求同一节点的必需 HTTPS 站点 | `--limit` `--diagnostics` `--bypass` |
| `build-pc` | 构建电脑订阅（默认 dry-run） | `--apply` `--no-prune` |
| `build-phone` | 生成手机端产物及通用 `clash.yaml` 订阅 | `--out` |
| `serve` | 启动订阅 HTTP 服务（支持并发与令牌鉴权） | `--port` `--bind` `--dir` `--token` |
| `daemon` | 跨平台守护模式（单进程并发 HTTP 服务 + 定时维护） | `--interval-hours` `--daily-at` `--run-on-start` `--apply` `--bypass` `--max-runs` |
| `status` | 只读汇总：运行目录、订阅、控制器、服务、健康 | `--check`（异常时非零退出） |
| `doctor` / `history` | 环境检查、历史阶段耗时 | `--last 5` |
| `sources` | 统计近期源健康，check 会实际下载 | `status` / `report` / `check` |
| `resume` | 在原目录中续跑未完成的维护 | `--run` / `--apply` |
| `maintain` | 恢复中断事务后执行 fetch → pool → scan → verify → phone → pc | `--sources` `--mode` `--throughput` `--apply` `--preview` `--bypass` `--min-interval-mins` |
| `ops install` | 安装每日维护与登录启动服务任务 | `--apply` `--daily-at` `--every-hours` `--throughput` `--bypass` `--min-interval-mins` |
| `ops restart-serve` | 按当前配置重启手机订阅任务，未安装时前台启动 | — |
| `ops status` / `ops uninstall` | 查看 / 卸载本工具的计划任务 | — |
| `prune` | 安全清理旧运行目录、手机旧版本与已完结备份（默认 dry-run） | `--apply` `--keep-runs` `--keep-generations` `--keep-backups` `--min-age-mins` |

配置依次取显式 `--config`、`CNODES_CONFIG` 和 `config/settings.yaml`。根目录由
`CNODES_ROOT` 或当前目录决定。用 `CNODES_EXE` 可覆盖 `cnodes.cmd` 选择的二进制，
用 `.\cnodes.cmd help <命令>` 查看完整参数。

`--run` 分两类：`fetch` / `maintain` 每次**新建**运行目录（`--run` 只用于命名，重名
自动追加 `-2` / `-3`）；`pool` / `geo` / `scan` / `verify` / `build-pc` /
`build-phone` **默认按目录创建时间取最近一次**，`--run` 可指定已有运行；`init` / `serve` / `daemon` / `status` / `ops` / `prune` 不接受
`--run`。

`maintain` 创建运行目录后，正常完成或报错退出都会写 `<run>/summary.json`。`status` 据此显示维护
结果和电脑下发状态。`status --check` 会检查维护摘要、恢复记录、手机订阅 HTTP 内容、控制器及电脑订阅。任一检查失败时返回非零，普通、JSON 和详细模式的退出条件相同。

`build-pc --apply` 与 `maintain --apply` 会下发新电脑订阅。`build-pc` 和 `maintain`
启动时会自动恢复未完成的下发事务，即使是 dry-run 也可能将线上文件恢复为旧版本。
`scan`、`verify`、`build-pc`、`maintain`、`resume` 与 `prune --apply` 共用跨进程锁，已有命令运行时会报忙退出。
`scan` / `verify` 默认临时关闭 TUN。`--bypass interface|process` 保持 TUN 开启，旁路不可用时中止。`--bypass auto` 在旁路不可用时可临时关闭 TUN，退出前核对恢复结果。恢复失败会返回非零，下一次持锁运行会重试。

## 数据流

```
config/sources.txt
      │ fetch
      ▼
<run>/sources/                yaml / base64 / URI 源文件
<run>/sources.index.json       源文件映射及下载结果
      │ pool
      ▼
pool.json（全量）  new.json（相对 base 的新连接配置）
      │ scan        TUN 关闭 → 控制探测 → TCP → 临时内核握手/复测 → 并发查询出口
      ▼
scan.json                     可用节点 + 延迟 + 真实出口
      │ verify      TUN 关闭 → 默认最多 6 个隔离内核（最高可配 12 个，`--throughput` 使用 10 个）验证 HTTPS，各内核逐节点切换
      ▼
verified.json                 只有 _https_ok=true 才允许下发
      ├─ build-pc    ──► 线上订阅 / profile / runtime（仅 --apply）
      └─ build-phone ──► output/shadowrocket/ 下的活动版本
```

`select` 不是独立阶段，是 `build-pc` / `build-phone` 内部调用的纯策略模块。
`geo → scan --country` 为可选旁路，按服务器国别缩小扫描范围。

同地址换凭据或协议参数后会重新握手和验证。端点仍用于复用 TCP 探测结果和控制最终
订阅的重复项。手机端整批成功后才发布，HTTP 服务同时提供 `/shadowrocket-sub.txt` 与通用 `/clash.yaml`（及别名 `/clash-meta.yaml`）。

默认扫描会保留当前订阅里的有效候选，之后优先安排近期通过的连接配置，再按端点
轮流选择候选。同端点的连接配置各自验证，延后的候选可用 `scan --all` 补测。
出口探测默认最多使用 6 个隔离的临时内核（最高可配 12 个，`--throughput` 使用 10 个）。设 `scan.exit_workers: 1` 可减少内存占用。
阶段耗时、样本数量和日志位置见 [运维手册](docs/RUNBOOK.md#查看维护耗时)。

所有源（包括 proxypool / 聚合项目）都只是**候选源**：它们自己的“可用”结论不参与
下发，必须重新 `pool → scan → verify`。各项目的入口、边界与新增源的方法见
[docs/SOURCES.md](docs/SOURCES.md)。

## 目录结构

```
clash-eval/
├── start.cmd                    # Windows 交互式中文控制台入口
├── cnodes.cmd                   # 命令入口，优先使用 release
├── cnodes-dev.cmd               # 候选构建验证入口（target/candidate）
├── rust/                        # Rust workspace
│   ├── crates/cnodes-cli/       # 命令行与跨进程锁
│   ├── crates/cnodes-core/      # 下载、候选池、扫描、验证和发布
│   ├── test-support/            # Rust 验收工具、隔离回放与测试内核
│   ├── fixtures/                # 测试样本
│   ├── check.ps1                # 测试、回放与实网验收套件入口
│   ├── start.ps1                # 交互式菜单脚本实现
│   └── target/release/cnodes.exe # 本机运行程序
├── config/
│   ├── settings.yaml            # 本机配置（含密钥，不入库）
│   ├── settings.example.yaml
│   └── sources.txt              # 订阅源清单
├── data/
│   ├── runs/                    # 每轮维护的输入、结果、摘要和日志
│   ├── pools/                   # 历史候选基线
│   ├── ops/                     # 计划任务脚本与日志
│   └── compare/                 # 基准对比和验证归档
├── output/shadowrocket/         # 手机订阅发布根目录
├── coretest/                    # 临时内核工作目录（Country.mmdb）
└── docs/                        # 架构、运维与测试文档（benchmarks/ 存放基准归档）
```

`data/`、`output/`、`coretest/`、`docs/reports/` 与 `config/settings.yaml`
是运行数据或敏感内容，不进入版本管理。

## 文档

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)：分层、模块边界、数据契约、选点策略、不变量
- [docs/RUNBOOK.md](docs/RUNBOOK.md)：日常运维、下发与回滚、排障、配置键
- [文件保留与清理](docs/RUNBOOK.md#文件保留与清理)：可重建文件、运行证据和恢复数据
- [docs/SOURCES.md](docs/SOURCES.md)：候选源与 proxypool 类项目、新增源的方法
- [rust/README.md](rust/README.md)：实现说明与设计决策
- [性能验证](rust/README.md#性能验证)：固定负载回放、真实网络对照与内存开销
- [CONTRIBUTING.md](CONTRIBUTING.md)：贡献指南、不可破坏不变量与扩展清单
- [SECURITY.md](SECURITY.md)：漏洞反馈渠道与安全使用边界
- [CHANGELOG.md](CHANGELOG.md)：版本变更记录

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
