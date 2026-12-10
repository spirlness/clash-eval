# clash-eval

个人免费节点流水线：从公开订阅源抓取节点，经直连扫描和真实流量验证后，下发到
电脑端 Clash Verge（mihomo）和手机端 Shadowrocket。默认在本机手动执行，也可通过
`ops` 安装 Windows 计划任务，实现每日维护与手机订阅服务持久化。

设计目标：**可重复、可检查、可回滚**——每步落盘证据，出错不破坏正在使用的网络。
节点"当天有效"，不承诺长期可用；当前线上状态以 `.\cnodes.cmd status` 为准。

## 快速开始

依赖 Rust 1.85+（见 `rust/Cargo.toml` 的 `rust-version`）。

```powershell
cargo build --release --manifest-path rust\Cargo.toml
copy config\settings.example.yaml config\settings.yaml    # 仅首次；填写 clash.* 与 paths.*
.\cnodes.cmd status
```

日常维护流程（分步命令、一键 `maintain` / `maintain --apply`、按国家扫描、耗时参考）
见 [docs/RUNBOOK.md](docs/RUNBOOK.md)；各命令含义见下方命令表。

## 命令

| 命令 | 作用 | 关键参数 |
| --- | --- | --- |
| `fetch` | 下载全部源到 `<run>/sources/` | `--sources` `--workers` |
| `pool` | 解析源并合并候选池 | `--dir` `--base` |
| `geo` | 标注服务器国别（按国家扫描前使用） | `--country` |
| `subs-check` | 运行外部 subs-check，把存活候选并入本轮 `sources/` | `--run` |
| `scan` | TCP → 握手 → 复测 → 出口 | `--country` `--all` `--no-sub` `--limit` |
| `verify` | 三站真实流量验证 | `--limit` |
| `build-pc` | 构建电脑订阅（默认 dry-run） | `--apply` `--no-prune` |
| `build-phone` | 生成手机端产物 | `--out` |
| `serve` | 启动订阅 HTTP 服务 | `--port` `--bind` `--dir` |
| `status` | 只读汇总：运行目录、订阅、控制器、服务、健康 | `--check`（异常时非零退出） |
| `maintain` | 依次执行 fetch→subs-check→pool→scan→verify→phone→pc | `--sources` `--apply` |
| `ops install` | 安装每日维护与登录启动服务任务 | `--apply` `--daily-at 03:17` |
| `ops status` / `ops uninstall` | 查看 / 卸载本工具的计划任务 | — |

全局参数：`--config <路径>`（同 `CNODES_CONFIG`）；根目录由 `CNODES_ROOT` 或当前目录
决定；`cnodes.cmd` 使用的二进制可用 `CNODES_EXE` 覆盖。完整参数以 `cnodes --help` 为准。

`--run` 分两类：`fetch` / `maintain` 每次**新建**运行目录（`--run` 只用于命名，重名
自动追加 `-2` / `-3`）；`pool` / `geo` / `subs-check` / `scan` / `verify` / `build-pc` /
`build-phone` **默认取最近一次**，`--run` 可复现旧结果；`serve` / `status` / `ops` 不接受
`--run`。

每次 `maintain` 结束都会写 `<run>/summary.json`；`status` 据此判断维护是否过期、
最近是否失败、电脑订阅是否随成功维护下发。`status --check` 在任一项异常时返回
非零，可直接用于计划任务或外部监控。

只有 `build-pc --apply` 与 `maintain --apply` 会写线上订阅 / profile / runtime；
`scan` / `verify` 会临时关闭 TUN（结束按原状态恢复）；其余命令只写 `data/`、`output/`。

## 数据流

```
config/sources.txt
      │ fetch
      ▼
<run>/sources/                原始 yaml / base64 / URI
      │ subs-check（可选）   TUN 关闭 → 同批源宽口径测活 → 只导入存活候选
      ▼
<run>/sources/subs-check.yaml
      │ pool
      ▼
pool.json（全量）  new.json（相对 base 的新端点）
      │ scan        TUN 关闭 → 控制探测 → TCP → 临时内核握手/复测 → 逐节点出口
      ▼
scan.json                     可用节点 + 延迟 + 真实出口
      │ verify      TUN 关闭 → 逐节点真实 HTTPS
      ▼
verified.json                 只有 _https_ok=true 才允许下发
      ├─ build-pc    ──► 线上订阅 / profile / runtime（仅 --apply）
      └─ build-phone ──► output/shadowrocket/
```

`select` 不是独立阶段，是 `build-pc` / `build-phone` 内部调用的纯策略模块。
`geo → scan --country` 为可选旁路，按服务器国别缩小扫描范围。

`subs-check` 是可选的外部宽口径候选发现器：它只负责从同一批源里多找存活节点，
结果写回 `<run>/sources/` 后仍由本项目的 `scan` / `verify` 复核；不参与下发决策。
在 `config/settings.yaml` 设置 `subs_check.enabled: true` 与 `subs_check.exe` 后，
`maintain` 会自动执行；手动只跑这一步用 `.\cnodes.cmd subs-check --run <run>`。

所有源（包括 proxypool / 聚合项目）都只是**候选源**：它们自己的“可用”结论不参与
下发，必须重新 `pool → scan → verify`。各项目的入口、边界与新增源的方法见
[docs/SOURCES.md](docs/SOURCES.md)。

## 目录结构

```
clash-eval/
├── rust/               # Rust workspace（唯一实现）
├── cnodes.cmd          # 入口：优先 release，回退 debug
├── config/
│   ├── settings.yaml   # 本机配置（含密钥，不入库）
│   ├── settings.example.yaml
│   └── sources.txt     # 源清单：名称<TAB>URL
├── data/               # runs/<时间戳>/、pools/base.json、external/（外部工具）
├── output/shadowrocket/# 手机端产物（HTTP 服务根目录）
├── coretest/           # 临时内核工作目录（Country.mmdb）
├── docs/               # 架构、运维文档
└── legacy/             # 旧脚本与数据归档（只读）
```

`data/`、`output/`、`coretest/`、`legacy/`、`docs/reports/` 与 `config/settings.yaml`
是运行数据或敏感内容，不进入版本管理。

## 文档

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)：分层、模块边界、数据契约、选点策略、不变量
- [docs/RUNBOOK.md](docs/RUNBOOK.md)：日常运维、下发与回滚、排障、配置键
- [docs/SOURCES.md](docs/SOURCES.md)：候选源与 proxypool 类项目、新增源的方法
- [rust/README.md](rust/README.md)：实现说明与设计决策

## 注意

- `config/settings.yaml`（控制器密钥）、`data/`、`output/`、`docs/reports/` 含节点凭据，
  不要提交、外发或粘贴到聊天工具。
- 本项目只处理公开订阅源里的节点，不提供、不托管任何代理服务。
