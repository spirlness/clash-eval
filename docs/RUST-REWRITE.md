# Rust 重写契约（/batch 用）

> **2026-12-09 状态**：迁移已完成——`cnodes.cmd` 已指向 Rust 二进制，Python `cnodes/`
> 已按用户决定移除。下文保留为迁移期的原始契约与验收记录；其中「保留 Python 版」
> 等约束只具历史意义。

目标：在 `rust/` 下实现与现有 Python `cnodes` **完整对等**的 CLI，保留 Python 版
作为对照，直到验收全部通过。本文是并行 agent 的共享契约；改动本文需要集成者同意。

## 硬约束

- 不改 Python 代码（`cnodes/`），不删除 Python 版；Rust 是对等实现，不是替换。
- 不写线上订阅/profile/runtime，不执行 `build-pc --apply`，不占用 59192，不切换线上 TUN。
- 不读取或提交 `config/settings.yaml`、`data/`、`output/`、`legacy/`；测试用
  `rust/fixtures/` 下的小样本和临时目录。
- 所有相对路径相对仓库根目录解析；保留 `CNODES_CONFIG` 环境变量。
- 不修改 `data/runs/<run>` 的既有产物；测试只读或写入临时目录。
- 每个 agent 只改自己负责的模块文件；共享类型/`Cargo.toml`/`lib.rs` 由 foundation
  工作流维护。合并前跑 `cargo fmt`、`cargo clippy -- -D warnings`、`cargo test`。

## 建议布局

```
rust/
├── Cargo.toml                     # workspace
├── crates/
│   ├── cnodes-core/
│   │   └── src/
│   │       ├── lib.rs             # 声明全部模块
│   │       ├── types.rs           # Node/Config/Run/ScanResult...
│   │       ├── config.rs
│   │       ├── parsing.rs
│   │       ├── sanitize.rs
│   │       ├── state.rs
│   │       ├── sources.rs
│   │       ├── pool.rs
│   │       ├── geo.rs
│   │       ├── net.rs
│   │       ├── core.rs
│   │       ├── scan.rs
│   │       ├── verify.rs
│   │       ├── select.rs
│   │       ├── build_pc.rs
│   │       ├── build_phone.rs
│   │       ├── server.rs
│   │       ├── status.rs
│   │       └── util.rs
│   └── cnodes-cli/
│       └── src/main.rs            # clap 子命令
└── fixtures/                      # 提交到仓库的小样本
```

## crate 选型（建议，遇到阻塞可在 PR 说明）

- CLI：`clap` 4（derive）
- 序列化：`serde` + `serde_json`；YAML 用 `serde_yml`（`serde_yaml` 已停止维护），
  proxies 用 `Mapping/Value` 保留任意协议字段
- 异步/网络：`tokio`（rt-multi-thread、net、time、process、fs）、`reqwest`
  （rustls-tls，支持 HTTP/SOCKS 代理）
- 编码/校验：`base64`、`url`、`regex`、`uuid`（或等价校验）
- 二维码/图片/压缩：`qrcode` + `image`、`zip`
- HTTP 服务：`axum` + `tower-http` 的 `ServeDir`（或 `tiny_http`，只需静态文件）
- 错误/日志：`anyhow` + `thiserror`、`tracing` + `tracing-subscriber`
- 时间：`chrono`（本地时区时间戳）
- 测试：`tempfile`、`assert_cmd`（CLI 黑盒）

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

## 数据契约（必须一致）

- 节点：mihomo `proxies` 字段 + `_src/_why/_srv_cc/_tcp_ms/_rounds/_best/_ip/
  _exit/_exit_city/_exit_ip/_isp/_https_ok/_https`；下发前剥离 `_` 前缀。
- `_https_ok` 只由 `verify` 写；`build_pc`/`build_phone` 只信任它。
- 运行目录：`data/runs/<YYYYMMDD-HHMM>/`，文件同名同义；默认取最新目录。
- `scan`/`verify` 的 TUN 生命周期：读取原状态 → 关闭 → 控制探测 ≥1500ms →
  `finally` 恢复；临时内核用 `coretest/` 作 `-d`，端口默认 9099/7893。
- `build_pc` 组装：4 个底座、每地区最多 3 条新直连、新底座端点不得重复为直连、
  历史直连/底座同端点保留；分组名称与配置键保持一致。
- 手机端：`_https_ok` 且协议 vless/vmess/trojan/ss/hysteria2；HK/US/JP 各 2，
  其他合并 2；URI 编码与现 Python 输出一致。

## 验收标准

1. `cargo fmt --check`、`cargo clippy -- -D warnings`、`cargo test` 全绿。
2. 解析 fixture：YAML、base64、vless/vmess/trojan/ss/hy2 URI 各至少 2 例，字段与
   Python `parsing.py` 一致。
3. `pool` 对 `rust/fixtures/sources/` 的节点数、类型分布与 Python 结果一致。
4. `build-phone` 对 `rust/fixtures/verified.json` 生成的 6 条 URI 与 Python
   `build_phone.py` 逐字符串一致，PNG 可解码。
5. `build-pc` 对 `rust/fixtures/{verified.json,subscription.yaml}` 的 dry-run 与
   Python 生成相同名称的 proxies/groups，并用 `mihomo -t` 校验通过。
6. `serve --port 59193 --dir <temp>` 返回 200；不占用 59192。
7. 不执行 `--apply`；`git status` 无 `data/`、`output/`、`config/settings.yaml`。
8. 性能目标：解析 49k 条 < 2s；dry-run < 1s；扫描/验证不慢于 Python（网络为主）。

## 实施状态（2026-12-09）

`rust/` 已完成全部 10 个工作单元并合入 `main`；验收 1–8 的结果见 `rust/README.md`
的「验收记录」。同一天按用户决定完成切换：`cnodes.cmd` 指向 Rust 二进制
（`rust\target\release\cnodes.exe`，缺失时回退 debug），Python `cnodes/`、
`pyproject.toml`、`requirements.txt` 已移除。任何 `--apply` 直接写入线上仍需单独评审。

## /batch 工作流拆分

- **F0 foundation（必须先合并）**：workspace、`types.rs`、`config.rs`、`state.rs`、
  `lib.rs`、CLI 骨架、fixtures 目录；定义所有共享类型与函数签名。
- **F1 parsing**：`parsing.rs`、`sanitize.rs`、`pool.rs`、`sources.rs` + fixture 测试。
- **F2 scan**：`net.rs`、`core.rs`、`scan.rs`、`verify.rs`；TUN/临时内核生命周期。
- **F3 build**：`select.rs`、`build_pc.rs`、`build_phone.rs`、`geo.rs`、`status.rs`。
- **F4 integration**：`server.rs`、`cnodes-cli/main.rs`、端到端 parity 测试、README。

依赖顺序：F0 →（F1、F2、F3 可并行）→ F4。并行 agent 若需要改共享类型，先在
worktree 中标注 TODO，由 F4 统一合并；不要各自扩展 `types.rs`。

## 迁移策略

1. 先让 Rust 在 `rust/` 内自测通过，不接管线上。
2. 用 fixture + 12-09 运行目录（只读绝对路径）做 parity；确认 phone/pc 预览一致。
3. ~~人工确认后，才把 `cnodes.cmd` 指向 Rust 二进制；Python 版保留一个版本周期。~~
   2026-12-09 已按用户要求直接切换并移除 Python 版，未保留过渡周期。
4. 任何 `--apply`/`serve` 切换都要单独评审，不在并行 agent 中执行。
