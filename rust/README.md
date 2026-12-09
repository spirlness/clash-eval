# rust/ — cnodes 的 Rust 对等实现

`cnodes` 流水线的 Rust 实现，也是当前唯一实现：同样的子命令、产物与数据契约。
此前的 Python 版已移除；本文保留迁移期的对等验收记录。

```powershell
cargo build --workspace
cargo test --workspace
cargo run -p cnodes-cli -- --help
```

所有命令都从**仓库根目录**执行（与 `cnodes.cmd` 的行为一致）；产物路径、运行目录、
配置读取与迁移前一致。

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
│   │       ├── scan.rs         # 直连扫描
│   │       ├── verify.rs       # 真实流量验证
│   │       ├── select.rs       # 选点策略
│   │       ├── build_pc.rs     # 电脑订阅构建与下发
│   │       ├── build_phone.rs  # 手机 URI/二维码/订阅页
│   │       ├── server.rs       # 静态 HTTP 服务
│   │       └── status.rs       # 一屏状态
│   └── cnodes-cli/
│       └── src/main.rs         # clap 子命令
└── fixtures/                   # 提交到仓库的小样本（无凭据）
```

## CLI 对等表

| 命令 | 关键参数 | 产物/行为 |
| --- | --- | --- |
| `fetch` | `--run --sources --workers` | 下载到 `<run>/sources/` |
| `pool` | `--run --dir --base` | `pool.json`、`new.json`、`pool-stats.json` |
| `geo` | `--run --country` | `pool-geo.json`、`_srv_cc` |
| `scan` | `--run --country --all --no-sub --limit` | `scan.json`、`tcp-cache.json` |
| `verify` | `--run --limit` | `verified.json` |
| `build-pc` | `--run --apply --no-prune` | 默认只写 `pc-preview.yaml` |
| `build-phone` | `--run --out` | `output/shadowrocket/` 六件套 |
| `serve` | `--port --bind --dir` | 静态服务；订阅路径固定 `/shadowrocket-sub.txt` |
| `status` | 无 | 只读汇总 |
| `maintain` | `--sources --apply --run` | 串起全流程，默认不下发电脑端 |

通用参数：`--run <名称>` 指定运行目录，默认最近一次；`--config <路径>` 指定配置文件
（也可用 `CNODES_CONFIG`）。相对路径相对仓库根（`CNODES_ROOT`，否则当前工作目录）。

## 设计决策

契约 `docs/RUST-REWRITE.md` 的 crate 列表是建议；实现时做了三处有意选择：

1. **同步 + rayon，而不是 tokio**。Python 用 `ThreadPoolExecutor`，同步移植是一一对应的，
   避免 async 着色到全部模块；HTTP 用 `reqwest::blocking`，并发用 rayon。
2. **`serde_yaml_ng` 而不是 `serde_yml`**。同为 serde_yaml 的维护分支，API 与 0.10 一致。
3. **`tiny_http` 而不是 `axum`**。只需静态文件服务，线程模型也更贴近 Python 的
   `ThreadingTCPServer`。

其余与迁移前 Python 版的已知差异（语义不受影响，记录备查）：

- JSON 缩进用 2 空格（Python 用 1 空格）；YAML 文本格式不要求逐字节一致，
  只要求语义一致且通过 `mihomo -t`。
- YAML 输出对字符串复现 PyYAML 的 YAML 1.1 引号规则（`off`/`yes`/`1_000`/日期等
  加单引号），保证 YAML 1.1 解析器读回时仍是字符串而不是布尔/数字——否则
  `find-process-mode: off` 会被读成 `false`，mihomo 报 `invalid find process mode`。
- 手机端文本产物（`shadowrocket-nodes.txt` / `shadowrocket-sub.txt` / `index.html`）
  按 Python `Path.write_text` 的文本模式语义落盘：Windows 上 `\n` 翻译为 CRLF，
  因此与 Python 产物**逐字节一致**（`util::write_text`）。
- PyYAML 按 YAML 1.1 解析 `yes/no/on/off` 为布尔；serde 系按 1.2。布尔字段读取保持
  Python 真值语义（非空字符串为真）。
- `pc-preview.yaml` / `status` 的日志行文本可能略有差异；节点、分组、URI 与文件内容
  保持一致。

## 安全约束

- `build-pc` 默认 dry-run；只有显式 `--apply` 才写线上订阅/profile/runtime，写前备份、
  失败回滚。
- `scan` / `verify` 会读取并关闭 TUN，结束后按**读到的原状态**恢复；RAII guard 覆盖
  错误与 panic，Ctrl-C 由处理器兜底恢复。
- 临时内核使用独立端口（默认 9099/7893）与 `coretest/` 工作目录，与线上 9097/7897 隔离。
- 手机端订阅服务默认 59192；测试一律使用其他端口。
- `config/settings.yaml`、`data/`、`output/`、`legacy/` 不进入版本管理，也不要外发。

## 测试

fixture 在 `rust/fixtures/`，各模块自建小样本；不包含真实节点凭据。

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

迁移期与 Python 的 parity 由各模块的 `tests/*.rs` 断言（URI 逐字节、pool 计数、
select 名称序列、build-pc 分组名称），集成 parity 见 F4 的端到端测试；这些断言
现在作为回归测试保留。

`mihomo -t` 相关测试需要 `Country.mmdb`；缺失时测试会从
`F:/Documents/clash-eval/coretest/Country.mmdb` 只读复制到临时目录。

## 验收记录（2026-12-09，迁移期 Python 对照）

| 验收项 | 结果 |
| --- | --- |
| `cargo fmt --check` / `clippy -D warnings` / `test --workspace` | 全绿（library 30 + 各集成测试） |
| 解析 fixture（`fixtures/parsing/` 8 组、六协议 25 节点） | 与 Python `parse_text/parse_file` 输出逐值相等 |
| `pool`（`fixtures/pool/sources/`，5 文件 14 条目） | stats（files/raw/valid/unique/base/new/union）、类型分布、端点集合与 Python 完全一致 |
| `build-phone`（`fixtures/build-phone/`，6 条） | 6 条 URI 逐字节一致；`shadowrocket-nodes.txt`/`shadowrocket-sub.txt` 落盘字节一致；PNG 可解码 |
| `build-pc` dry-run（`fixtures/select/`） | 22 节点 / 6 分组，proxies 与 proxy-groups 深度相等；两份预览均通过 `mihomo -t` |
| 真实运行目录 dry-run（`data/runs/20261209-1430`） | 36 节点 / 6 分组，proxies、proxy-groups 与全部顶层键和 Python 预览一致；`find-process-mode: 'off'` 经 PyYAML 回写后 `mihomo -t` 通过 |
| `serve --port 59193` | 订阅与首页 200、订阅字节与文件一致、路径穿越 404；59192（线上服务）未被占用 |
| 解析性能（49,000 条，release，含去重与落盘） | ≈1.3s（同机 Python ≈2.5s） |
| `build-pc` dry-run 耗时（release，含 `mihomo -t`） | ≈0.37s |

`--apply` 全程未执行；`git status` 不含 `data/`、`output/`、`config/settings.yaml`。

## 迁移状态

- `cnodes.cmd` 已指向 Rust 二进制：优先 `rust\target\release\cnodes.exe`，
  缺失时回退 `rust\target\debug\cnodes.exe`；可用 `CNODES_EXE` 覆盖。
- 构建：`cargo build --release --manifest-path rust\Cargo.toml`。
- Python 版已移除；本目录是唯一实现。任何 `--apply` / 线上服务切换仍需单独评审。
