# rust/ — cnodes 实现

`cnodes` 流水线的唯一实现（Rust workspace）。此前的 Python 版已于 2026-12-09 移除，
迁移期的 parity 测试保留为回归测试。

```powershell
cargo build --release --manifest-path rust\Cargo.toml
cargo test --workspace --manifest-path rust\Cargo.toml
cargo run -p cnodes-cli --manifest-path rust\Cargo.toml -- --help
```

`cnodes.cmd` 从仓库根执行；cargo 命令带 `--manifest-path rust\Cargo.toml`（根目录没有
Cargo.toml）。数据契约、选点策略与运行目录见根目录 README 与 `docs/ARCHITECTURE.md`；
本文只记录实现层面的约定。

## 布局

```
rust/
├── Cargo.toml                  # workspace
├── crates/
│   ├── cnodes-core/            # 核心库
│   │   └── src/
│   │       ├── lib.rs          # 模块声明
│   │       ├── types.rs        # Node/Config/Run/Args/统计类型
│   │       ├── config.rs       # settings.yaml + 内置默认值
│   │       ├── state.rs        # data/runs/<时间戳>
│   │       ├── util.rs         # 日志、JSON/YAML、节点键
│   │       ├── parsing.rs      # YAML/base64/URI → 节点
│   │       ├── sanitize.rs     # reality/uuid/ss 字段清洗
│   │       ├── sources.rs      # 源下载
│   │       ├── pool.rs         # 候选池
│   │       ├── geo.rs          # 服务器国别标注
│   │       ├── net.rs          # Clash 控制面 / TUN / TCP / HTTP
│   │       ├── core.rs         # 临时 mihomo 内核
│   │       ├── interrupt.rs    # 进程级 Ctrl-C 分发与清理 guard
│   │       ├── scan.rs         # 直连扫描
│   │       ├── verify.rs       # 真实流量验证
│   │       ├── select.rs       # 选点策略
│   │       ├── build_pc.rs     # 电脑订阅构建与下发
│   │       ├── transaction.rs  # 下发备份、原子替换与崩溃恢复
│   │       ├── build_phone.rs  # 手机 URI/二维码/订阅页
│   │       ├── server.rs       # 静态 HTTP 服务
│   │       ├── status.rs       # 一屏状态
│   │       ├── ops.rs          # 运行摘要与无人值守健康检查
│   │       └── scheduler.rs    # Windows 计划任务安装/查询/卸载
│   └── cnodes-cli/
│       └── src/main.rs         # clap 子命令
└── fixtures/                   # 提交到仓库的小样本（无凭据）
```

## 设计决策

1. **同步 + rayon，而不是 tokio。** 与旧实现的线程池模型一一对应，避免 async 着色
   到全部模块；HTTP 用 `reqwest::blocking`，并发用 rayon。
2. **`serde_yaml_ng` 而不是 `serde_yml`。** 同为 serde_yaml 的维护分支，API 与 0.10 一致。
3. **`tiny_http` 而不是 axum。** 只需静态文件服务，线程模型也更简单。

## 语义约定

- **YAML 输出复现 PyYAML 1.1 引号规则**：`off` / `yes` / `1_000` / 日期等字符串加单引号，
  否则会被 YAML 1.1 解析器读成布尔/数字（如 `find-process-mode: off` 被读成 `false`，
  mihomo 报 `invalid find process mode`）。
- **手机端文本产物按 Python 文本模式落盘**：Windows 上 `\n` 翻译为 CRLF，与旧产物
  逐字节一致（`util::write_text`）。
- JSON 缩进 2 空格；YAML 不要求逐字节一致，只要求语义一致且通过 `mihomo -t`。

## 测试

fixture 在 `rust/fixtures/`，不含真实节点凭据。需要 `mihomo -t` 的测试会从
`coretest/Country.mmdb` 只读复制到临时目录，也可用 `CNODES_TEST_COUNTRY_MMDB`
指定其他路径。测试一律用临时目录与 `127.0.0.1:0` 临时端口，不碰线上 9097、
`phone.port` 与 `data/`、`output/`，可随时运行（包括 `serve` 在跑时）。

```powershell
cargo fmt --all --manifest-path rust\Cargo.toml -- --check
cargo clippy --workspace --all-targets --manifest-path rust\Cargo.toml -- -D warnings
cargo test --workspace --manifest-path rust\Cargo.toml
```
