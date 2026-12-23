# rust/ — cnodes 实现

`cnodes` 流水线的唯一实现（Rust workspace）。此前的 Python 版已于 2026-12-09 移除，
迁移期的 parity 测试保留为回归测试。

```powershell
cargo build --locked --release --manifest-path rust\Cargo.toml
cargo run --locked -p cnodes-cli --manifest-path rust\Cargo.toml -- --help
```

`cnodes.cmd` 从仓库根执行；cargo 命令带 `--manifest-path rust\Cargo.toml`（根目录没有
Cargo.toml）。数据契约、选点策略与运行目录见 [架构说明](../docs/ARCHITECTURE.md)。

## 布局

```
rust/
├── Cargo.toml                  # workspace
├── check.ps1                   # 测试、回放与实网验收套件入口
├── start.ps1                   # Windows 交互式中文控制台菜单
├── crates/
│   ├── cnodes-core/            # 核心库
│   │   └── src/
│   │       ├── lib.rs          # 模块声明
│   │       ├── types.rs        # Node/Config/Run/Args/统计类型
│   │       ├── config.rs       # settings.yaml + 内置默认值
│   │       ├── init.rs         # 本机 Clash 客户端自动探测与配置初始化
│   │       ├── state.rs        # data/runs/<时间戳>
│   │       ├── util.rs         # 日志、JSON/YAML、节点键
│   │       ├── progress.rs     # 终端阶段进度条与计时展示
│   │       ├── parsing.rs      # YAML/base64/URI → 节点
│   │       ├── sanitize.rs     # reality/uuid/ss 字段清洗
│   │       ├── sources.rs      # 源下载
│   │       ├── pool.rs         # 候选池
│   │       ├── mmdb.rs         # 离线 MaxMind GeoLite2 数据库查询
│   │       ├── geo.rs          # 服务器国别标注
│   │       ├── net.rs          # Clash 控制面 / TUN / TCP / HTTP
│   │       ├── tun.rs          # 记录、核对、恢复 TUN 原状态
│   │       ├── bypass.rs       # 免关 TUN 网卡绑定与进程规则旁路
│   │       ├── delay.rs        # 延迟测量结果与结构化错误分类
│   │       ├── core.rs         # 临时 mihomo 内核与私有作业对象
│   │       ├── interrupt.rs    # 进程级 Ctrl-C 分发与清理 guard
│   │       ├── pipeline.rs     # 维护入口和阶段编排，checkpoint 子模块负责续跑
│   │       ├── workers.rs      # 直连会话、临时内核池和隔离队列
│   │       ├── scan.rs         # 扫描入口，子模块负责预算、缓存、握手和出口
│   │       ├── verify.rs       # 验证入口，子模块负责抽样、调度与站点检查
│   │       ├── metrics.rs      # 指标汇总和运行对比
│   │       ├── select.rs       # 选点策略
│   │       ├── build_pc.rs     # 电脑订阅构建与下发
│   │       ├── transaction.rs  # 下发备份、原子替换与崩溃恢复
│   │       ├── build_phone.rs  # 手机 URI/二维码/订阅页/通用 clash.yaml
│   │       ├── phone_output.rs # 手机产物版本及发布指针
│   │       ├── server.rs       # 静态 HTTP 服务与令牌鉴权
│   │       ├── daemon.rs       # 跨平台常驻守护（HTTP 服务 + 定时维护）
│   │       ├── status.rs       # 一屏状态与健康检查
│   │       ├── ops.rs          # 运行摘要与无人值守健康判定
│   │       └── scheduler.rs    # Windows 计划任务安装/查询/卸载
│   └── cnodes-cli/
│       └── src/                # clap 子命令与跨进程维护锁
├── test-support/               # cnodes-test-support，独立于生产构建
│   ├── src/                    # gate、freeze-exits、live（Windows）
│   ├── replay.cjs              # 隔离回放
│   ├── scheduler-mock.ps1      # 计划任务生命周期离线模拟
│   └── FixtureCore.cs          # 模拟内核
└── fixtures/                   # 提交到仓库的小样本（无凭据）
```

## 设计决策

1. HTTP 请求使用 `reqwest::blocking`。下载、TCP、握手、复测和同节点的 HTTPS 检查使用
   有界 rayon 线程池。出口探测内核各自串行处理节点，空闲时从同一个队列取任务。
2. `serde_yaml_ng` 解析与生成 YAML，写出时兼容 mihomo 使用的 YAML 1.1 字符串规则。
3. `tiny_http` 提供静态订阅服务，按每次请求读取活动发布版本。

## 语义约定

- **YAML 输出复现 PyYAML 1.1 引号规则**：`off` / `yes` / `1_000` / 日期等字符串加单引号，
  否则会被 YAML 1.1 解析器读成布尔/数字（如 `find-process-mode: off` 被读成 `false`，
  mihomo 报 `invalid find process mode`）。
- **手机端文本产物按 Python 文本模式落盘**：Windows 上 `\n` 翻译为 CRLF，与旧产物
  逐字节一致（`util::write_text`）。
- JSON 缩进 2 空格；YAML 不要求逐字节一致，只要求语义一致且通过 `mihomo -t`。

## 测试

推荐从仓库根运行 `.\rust\check.ps1 -Suite Fast` 或 `.\rust\check.ps1 -Suite Offline`。见[测试开发指南](../docs/TESTING.md)。

测试样本在 `rust/fixtures/`。完整测试需要 Windows 上默认安装位置的 mihomo
（`C:\Program Files\Clash Verge\verge-mihomo.exe`）。内核集成测试会从
`coretest/Country.mmdb` 复制数据库到临时目录，也可用 `CNODES_TEST_COUNTRY_MMDB`
指定其他位置。测试使用临时目录和本地临时端口。`ip_api_live_lookup` 是显式忽略的联网测试。

```powershell
cargo fmt --all --manifest-path rust\Cargo.toml -- --check
cargo clippy --locked --workspace --all-targets --manifest-path rust\Cargo.toml -- -D warnings
cargo test --locked --workspace --manifest-path rust\Cargo.toml
```

改动上线前再构建 release 版本并用 `.\cnodes.cmd status` 核对本机状态。入口优先
使用 release；只构建或测试 debug 时，可用上面的 `cargo run` 验证新 CLI。

## 性能验证

用同一份归档源目录和 `base.json` 对比 `pool` 的耗时、峰值工作集和产出数量。
2026-12-10 的本机 release 回放使用 51 个源文件和 57,353 条原始记录，各运行 3 次。

| 指标 | 优化前 | 优化后 |
| --- | ---: | ---: |
| 耗时中位数 | 1.85 秒 | 1.63 秒 |
| 峰值工作集中位数 | 450.59 MiB | 189.93 MiB |
| 合并池连接配置数 | 38,617 | 38,617 |

这些数字来自本机离线回放。`scan` 的预算日志可核对送测配置数、端点数和延后数；
完整维护的阶段耗时与节点计数见该运行的 `summary.json`。

2026-12-11 的本地固定负载回放使用 8 个候选、固定 550ms 的代理响应延迟，
对修改前后的 release 各运行 3 次。表中为命令耗时中位数，包含 TUN 控制器模拟、
临时内核启动和清理。

| 命令 | 优化前 | 优化后 |
| --- | ---: | ---: |
| `scan` | 13.19 秒 | 10.17 秒 |
| `verify` | 22.85 秒 | 11.95 秒 |
| 两阶段中位数之和 | 36.04 秒 | 22.12 秒 |

真实网络单轮对照使用相同归档候选。`verify --limit 16` 从 209.6 秒降到 82.5 秒，
两轮各通过 5 个节点，其中 4 个相同。对相同的 24 个候选做冷缓存 `scan`，
旧版耗时 56.4 秒、通过握手 6 个，新版耗时 60.5 秒、通过握手 9 个。
真实网络数据适合结合各轮的有效节点数、出口地区及站点错误一起读。

同一批候选使用相同 TCP 缓存的单轮对照中，扫描耗时为 69.3 → 44.7 秒，
握手通过数为 10 → 7。每 200ms 采样一次，CLI 和临时内核的工作集之和峰值为
54.2 → 87.8 MiB。`scan.exit_workers: 1` 可减少并发内核占用。

本机对比归档在 `data/compare/perf-20261211/`。`paired.jsonl` 保存三轮固定负载结果，
`real-cold.jsonl`、`real-quality.jsonl` 和 `warm.jsonl` 保存真实网络对照，`smoke.jsonl`
记录诊断请求、内核回退和 Ctrl-C 恢复。已有归档时可从仓库根运行以下命令复跑本地负载。
脚本使用归档中的编译产物和模拟控制器，本机维护任务空闲时执行即可。

```powershell
node data\compare\perf-20261211\replay.cjs
```

运行日志的计时字段和查看方法见 [查看维护耗时](../docs/RUNBOOK.md#查看维护耗时)。
