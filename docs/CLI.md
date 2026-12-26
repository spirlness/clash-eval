# cnodes 命令参考

[English](en/CLI.md) · [首页](../README.md) · [升级](UPGRADE.md)

在安装目录运行。Windows 使用 `.\cnodes.cmd`，Linux 使用 `./cnodes`。`--config` 优先于 CNODES_CONFIG。相对数据路径基于 CNODES_ROOT 或当前工作目录。用 `maintain --plan --json --publish none` 检查计划，`maintain --preview` 仍会实际联网。发布目标 phone 为默认，both 包括电脑，none 跳过发布。显式 --publish 不与 --apply 或 --preview 混用。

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
[测试开发指南](TESTING.md)。维护模式和恢复限制见[运维手册](RUNBOOK.md#维护模式和续跑)。

## 运行指标

```powershell
.\cnodes-dev.cmd metrics --last 5
.\cnodes-dev.cmd metrics --run $run
.\cnodes-dev.cmd compare --base $before --candidate $after
```

这两个命令仅读取已有运行目录，输出 JSON，不访问控制器或手机服务。运行名来自 history。
测试入口及验收要求见 [测试开发指南](TESTING.md)。

## 命令

| 命令 | 作用 | 关键参数 |
| --- | --- | --- |
| `diagnose` | 本地脱敏诊断，报告成功不代表健康 | `--json` `--output` |
| `init` | 自动探测本机 Clash 客户端并生成 `config/settings.yaml` | `--interactive` `--dry-run` `--force` `--clash-dir` `--mihomo` `--mmdb` |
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
阶段耗时、样本数量和日志位置见 [运维手册](RUNBOOK.md#查看维护耗时)。

所有源（包括 proxypool / 聚合项目）都只是**候选源**：它们自己的“可用”结论不参与
下发，必须重新 `pool → scan → verify`。各项目的入口、边界与新增源的方法见
[docs/SOURCES.md](SOURCES.md)。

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
