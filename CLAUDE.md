# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## 项目定位

Windows 本机上的个人免费节点流水线：从公开订阅源抓取节点，经直连扫描和真实流量
验证后，下发到电脑端 Clash Verge（mihomo）和手机端 Shadowrocket。它不是常驻
服务型项目，而是一套每天手动/半自动运行的运维工具；运行结果直接改变本机正在
使用的代理配置，因此“默认安全、可回滚”比功能数量重要。

仓库已初始化 git（`main` 分支，基线提交 `dbdc0fc`）；代码在 Rust workspace `rust/` 中，
`cargo test --workspace` 可用。`docs/reports/` 含节点凭据，已被忽略，不要提交或外发。

## 运行方式

- Rust workspace 在 `rust/`，二进制是 `rust\target\release\cnodes.exe`；`cnodes.cmd`
  是包装脚本，优先用 release，未构建时回退 debug，并自动 `cd /d %~dp0`。
- 首次运行或改代码后构建：`cargo build --release --manifest-path rust\Cargo.toml`。
- 所有命令都从项目根目录执行（`cnodes.cmd` 会自动切换目录）。
- 日志是 UTF-8；控制台代码页不是 UTF-8 时先 `chcp 65001` 或使用 Windows Terminal。

```powershell
.\cnodes.cmd status                  # 运行目录、线上订阅、控制器、手机服务
.\cnodes.cmd fetch                   # 下载 config/sources.txt 的全部源
.\cnodes.cmd pool                    # 解析并合并候选池
.\cnodes.cmd scan                    # TCP → 临时内核握手 → 出口
.\cnodes.cmd verify                  # gstatic/google/cloudflare 真实请求
.\cnodes.cmd build-phone             # 生成 output/shadowrocket/
.\cnodes.cmd build-pc                # 只写 data/runs/<run>/pc-preview.yaml
.\cnodes.cmd build-pc --apply        # 备份后写线上并热加载
.\cnodes.cmd serve                   # 发布手机端产物（默认 59192）
.\cnodes.cmd maintain                # 串起完整流程；手机产物会更新，电脑端仍默认 dry-run
```

静态检查：

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

冒烟验证（改动后至少跑这些）：

```powershell
.\cnodes.cmd status
.\cnodes.cmd build-pc --run <最近run>          # dry-run，应通过 mihomo -t
.\cnodes.cmd build-phone --run <最近run> --out data\phone-check
# 对比 output\shadowrocket\shadowrocket-nodes.txt 与临时目录，确认节点未意外变化
```

单节点/小样本调试：`scan --limit N --no-sub`、`verify --limit N`、`build-pc --run <run>`。
`scan`/`verify` 会短暂关闭 TUN，并在 `finally` 中按原状态恢复。

## 架构大图

数据流固定为六段，每段落盘到 `data/runs/<YYYYMMDD-HHMM>/`：

```
sources → parsing/sanitize → pool → scan → verify → select → build_pc / build_phone
```

- `sources.rs`：读 `config/sources.txt`（名称<TAB>URL），并发下载，代理失败回退直连。
- `parsing.rs` + `sanitize.rs`：把 YAML/base64/URI 统一成 mihomo node dict；清洗
  reality short-id、UUID、ss cipher 等；带 `_` 前缀的是流水线元数据，下发前剥离。
- `pool.rs`：解析当天源，与 `data/pools/base.json` 对比，产出 `pool.json`（全量）
  和 `new.json`（当天新增端点）。
- `scan.rs`：候选 = 当天新增 + 历史池中的 UDP/reality + 当前订阅节点。先 TCP 探测，
  再用**独立 mihomo 实例**（9099 控制 / 7893 混合端口）做握手与两轮复测，最后逐节点
  查真实出口（Cloudflare trace，ip-api 兜底）。只有这一步会写 `_best/_exit`。
- `verify.rs`：按地区/UDP/最快样本抽样，逐节点请求 gstatic 204、google 204、
  cloudflare 200；三站全过才写 `_https_ok=true`。
- `select.rs`：纯策略模块。电脑端组 4 个底座（hy2/tuic 优先）+ 每地区最多 3 条直连，
  旧链路节点保留；手机端按 HK/US/JP 各 2、其他合并 2 的配额挑选。
- `build_pc.rs`：生成订阅 → `mihomo -t` 逐条剔除非法节点 → dry-run 预览；`--apply`
  时备份订阅/profile/runtime，写入并热加载，全量 delay 复核后剔除失败再下发一次。
- `build_phone.rs`：只信任 `_https_ok`，输出 URI、二维码、`index.html`、base64 订阅。
- `server.rs`：静态服务 `output/shadowrocket/`，订阅 URL 固定为
  `http://<LAN-IP>:59192/shadowrocket-sub.txt`（换目录不换 URL）。

配置全部在 `config/settings.yaml`，由 `config.rs` 深合并内置默认值；相对路径相对
项目根目录。该文件含 Clash 控制器密钥与线上订阅路径，位于 `.gitignore` 中，不要
提交、外发或在文档里复述具体值。

## 不可破坏的约束

1. **测“直连”必须关 TUN。** `scan`/`verify` 先读 `/configs` 的 `tun.enable`，关闭后
   用 `1.2.3.4:443` 控制探测确认耗时 ≥ `network.control_min_ms`（默认 1500ms），
   否则中止；`finally` 必须恢复读到的原状态。不要把恢复逻辑改成硬编码打开。
2. **临时内核与线上隔离。** 候选节点绝不塞进 9097 的线上 Clash；临时实例用 9099/7893，
   `coretest/` 作为 `-d` 工作目录（依赖里面的 `Country.mmdb`）。
3. **`-t` 报错按 `proxy N:` 删。** mihomo 的索引是 0-based；删完要重建包含 GLOBAL
   分组的配置，循环直到 `test is successful`。扫描阶段上限 300 次，下发校验 60 次。
4. **下发只走 CLI。** `build-pc` 默认 dry-run；只有 `--apply` 才写
   `clash.subscription` / `clash.profile` / `clash.runtime`。写前必须备份三份文件，
   写失败或热加载失败必须从备份恢复并尝试重新 PUT 旧 runtime。
5. **终端节点必须有 `_https_ok`。** 电脑端历史链路节点是例外（保留项，但参与全量
   复核）；手机端没有例外，没有合格节点时 `build-phone` 直接报错、不覆盖旧产物。
6. **`legacy/` 只读。** 旧 `newscan` 脚本与数据仅用于追溯，新代码不得 import 或依赖。
7. **不要手工改线上 YAML 来“修节点”。** 重新跑 `scan → verify → build-pc --apply`；
   手工改会导致 profile 与订阅不一致，下次构建被覆盖。

## 常见改动入口

- 新协议：`rust/crates/cnodes-core/src/parsing.rs` 加 URI 解析、`sanitize.rs` 的
  `clean_node` 加清洗、`build_phone.rs` 的 URI 函数加输出；`parsing::is_valid`
  的必填字段也要同步。
- 新源：追加到 `config/sources.txt`，不需要改代码。
- 地区/配额/阈值：改 `config/settings.yaml` 的 `pc.*`、`phone.*`、`verify.*`；
  需要额外自动分组时加 `pc.group_regions`。
- 出口/验证目标：`scan.rs` 的 Cloudflare trace 与 `verify.rs` 的站点定义、
  `config/settings.yaml` 的 `verify.require`。
- 订阅端口/固定 IP：`phone.port`、`phone.host`（`auto` 时探测 `192.168.*`）。

## 已知环境事实

- Clash Verge 控制器：`127.0.0.1:9097`，secret 在 `settings.yaml`；TUN 为 gVisor。
- 线上订阅文件在 `C:\Users\Administrator\ClashSubscriptions\...`，profile/runtime 在
  `%APPDATA%\io.github.clash-verge-rev.clash-verge-rev\`；具体路径只在配置里维护。
- 手机端服务由 `cnodes.cmd serve` 发布，当前地址 `http://192.168.0.100:59192/`；电脑已在
  路由器做 IP/MAC 绑定，换网卡/路由器后需重新绑定或改 `phone.host`。
- 订阅服务目前是会话内后台进程，Claude Code 会话退出时可能被终止；手机打不开时先
  `.\cnodes.cmd status` 看端口，必要时重新执行 `.\cnodes.cmd serve`（或带自动重启的循环）。
- 旧数据归档在 `legacy/`（其中 `legacy/newscan` 约 137MB），确认不需要后可整体删除。
