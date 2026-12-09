# CLAUDE.md

## 项目定位

Windows 本机的个人免费节点流水线（Rust）：抓公开订阅 → 直连扫描 → 真实流量验证 →
下发 Clash Verge 与 Shadowrocket。运行结果直接改变本机代理配置，"默认安全、可回滚"
优先；完整目标与设计见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

仓库已初始化 git（`main` 分支）。`config/settings.yaml`、`data/`、`output/`、
`docs/reports/` 含敏感数据，不要提交或外发。

## 运行

- 构建：`cargo build --release --manifest-path rust\Cargo.toml`
- 入口：`cnodes.cmd`（自动切到仓库根；优先 release，回退 debug；可用 `CNODES_EXE` 覆盖）
- `cnodes.cmd` 命令从项目根执行；cargo 命令一律带 `--manifest-path rust\Cargo.toml`。
- 日志与命令输出为 UTF-8；控制台乱码时先 `chcp 65001` 或改用 Windows Terminal。

完整命令表与参数见 README.md。常用：

```powershell
.\cnodes.cmd status
.\cnodes.cmd maintain --apply             # 完整流程 + 下发电脑端
.\cnodes.cmd build-pc --run <run>         # dry-run，应通过 mihomo -t
.\cnodes.cmd build-phone --run <run> --out data\phone-check   # 冒烟
.\cnodes.cmd scan --limit N --no-sub      # 单点调试
```

静态检查（均带 `--manifest-path rust\Cargo.toml`）：

```powershell
cargo fmt --all --manifest-path rust\Cargo.toml -- --check
cargo clippy --workspace --all-targets --manifest-path rust\Cargo.toml -- -D warnings
cargo test --workspace --manifest-path rust\Cargo.toml
```

冒烟：`status` → `build-pc --run <最近run>`（dry-run）→ `build-phone --run <run> --out data\phone-check`，
与 `output\shadowrocket\shadowrocket-nodes.txt` 对比确认节点未意外变化。

## 架构大图

```
sources → parsing/sanitize → pool → scan → verify → build_pc / build_phone
```

产物落盘 `data/runs/<YYYYMMDD-HHMM>/`（`build_phone` 写 `output/shadowrocket/`）。
`select` 是 build 内部的纯策略模块；`geo → scan --country` 是可选旁路。
模块职责、数据契约、运行目录、扩展点见 `docs/ARCHITECTURE.md`。

## 不可破坏的约束

1. **测直连必须关 TUN。** `scan` / `verify` 读取 `/configs` 的 `tun.enable`，关闭后用
   `network.control_target`（默认 `1.2.3.4:443`）控制探测，耗时低于
   `network.control_min_ms`（默认 1500ms）则中止；恢复必须写回**读到的原状态**
   （RAII guard + Ctrl-C 兜底），禁止硬编码打开或删除恢复逻辑。
2. **临时内核与线上隔离。** 候选节点绝不进入线上 9097；临时内核默认 9099/7893
   （`temp_core.*`），`coretest/` 为工作目录（依赖其中 `Country.mmdb`）。
3. **`-t` 报错按 `proxy N:` 删除。** mihomo 索引 0-based；删后重建含 GLOBAL 的配置，
   循环到 `test is successful`；上限：扫描 300 次、下发校验 60 次。
4. **下发只走 CLI。** `build-pc` 默认 dry-run；只有 `--apply` / `maintain --apply` 写
   `clash.subscription` / `profile` / `runtime`，写前备份到 `paths.backup`（为空时
   `<run>/backup/`），失败必须从备份恢复。
5. **终端节点必须有 `_https_ok`。** 电脑端历史链路节点是例外（保留，但参与全量复核；
   无可用底座时随底座一起丢弃）；手机端无例外；无合格节点时 `build-phone` 报错且
   不覆盖旧产物。
6. **`legacy/` 只读。** 新代码不得 import 或依赖。
7. **不要手工改线上 YAML。** 重新跑 `scan → verify → build-pc --apply`。

## 代码地图

- `rust/crates/cnodes-core/src/`：全部业务逻辑；模块清单与职责见 `docs/ARCHITECTURE.md`。
  唯一必须记住的编辑陷阱：新增协议要同步的清单见 ARCHITECTURE「扩展点」，漏一处
  会被静默过滤。
- `rust/crates/cnodes-cli/src/main.rs`：clap 子命令定义。
- `config/settings.yaml`：所有阈值、地区、路径与凭据（键表见 RUNBOOK）。

## 本机事实

- Clash Verge 控制器 `127.0.0.1:9097`，secret 在 `settings.yaml`；TUN 为 gVisor。
- 线上订阅、profile、runtime 的具体路径只在 `settings.yaml` 维护，不在文档中复述。
- 手机订阅服务由 `cnodes.cmd serve` 发布（`phone.port`，默认 59192）；手动启动是会话内
  进程，会话退出可能终止。需要持久化时用 `ops install` 注册 `<prefix>-serve` 登录启动
  任务；手机打不开时先 `status` 看端口，必要时重新 `serve` 或启动任务。
- 路由器已做 IP/MAC 绑定（`phone.host=auto` 时探测私有网段 192.168 / 10 / 172，优先
  192.168，兜底 127.0.0.1）；换路由器/网卡需重新绑定。
