# CLAUDE.md

## 项目定位

Windows 本机的个人免费节点流水线（Rust）：抓公开订阅 → 直连扫描 → 真实流量验证 →
下发 Clash Verge 与 Shadowrocket。运行结果直接改变本机代理配置，"默认安全、可回滚"
优先；完整目标与设计见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

`config/settings.yaml`、`data/`、`output/`、`docs/reports/` 含敏感数据，不要提交或外发。

## 运行

- 构建：`cargo build --locked --release --manifest-path rust\Cargo.toml`
- 入口：`cnodes.cmd`（自动切到仓库根；优先 release，回退 debug；可用 `CNODES_EXE` 覆盖）
- `cnodes.cmd` 命令从项目根执行；cargo 命令一律带 `--manifest-path rust\Cargo.toml`。
- 日志与命令输出为 UTF-8；控制台乱码时先 `chcp 65001` 或改用 Windows Terminal。

完整命令表与参数见 README.md。常用：

```powershell
.\cnodes.cmd status
.\cnodes.cmd maintain                     # 更新手机订阅并生成电脑端预览
$run = '<已有运行目录名称>'
.\cnodes.cmd build-pc --run $run           # 生成电脑端预览
```

构建与测试检查（均带 `--manifest-path rust\Cargo.toml`）：

```powershell
cargo fmt --all --manifest-path rust\Cargo.toml -- --check
cargo clippy --locked --workspace --all-targets --manifest-path rust\Cargo.toml -- -D warnings
cargo test --locked --workspace --manifest-path rust\Cargo.toml
```

用测试样本在临时目录验证构建与下发恢复。线上冒烟步骤及副作用见
[运维手册](docs/RUNBOOK.md#下发与回滚)。

## 架构大图

```
sources → parsing/sanitize → pool → scan → verify → build_pc / build_phone
```

产物落盘 `data/runs/<YYYYMMDD-HHMM>/`。`build_phone` 在发布根目录下生成完整版本后，
切换活动版本供 HTTP 服务读取。
`select` 是 build 内部的纯策略模块；`geo → scan --country` 是可选旁路。
模块职责、数据契约、运行目录、扩展点见 `docs/ARCHITECTURE.md`。

## 不可破坏的约束

1. **测直连必须隔离线上代理（默认关 TUN 或启用核准旁路）。** 默认模式下 `scan` / `verify` 读取 `/configs` 的 `tun.enable`，关闭后用
   `network.control_target`（默认 `1.2.3.4:443`）控制探测，耗时低于
   `network.control_min_ms`（默认 1500ms）则中止；恢复必须写回**读到的原状态**
   并向控制器读回核对。恢复失败要返回错误并保留 `tun-recovery.json` 供下次尝试。
2. **临时内核与线上隔离。** 主临时内核默认使用 9099/7893（`temp_core.*`）和
   `paths.coretest`。辅助实例使用独立临时数据目录和独立回环端口。
   每个内核串行切换自己的 GLOBAL（或单核 `IN-USER` 隔离认证路由）。HTTPS 验证要等待当前节点的站点请求全部完成，
   才切换 GLOBAL；两个阶段的代理客户端均禁用连接复用。
3. **`-t` 报错按 `proxy N:` 删除。** mihomo 索引 0-based；删后重建含 GLOBAL 的配置，
   循环到 `test is successful`；上限：扫描 300 次、下发校验 60 次。
4. **下发只走 CLI。** `build-pc` 默认 dry-run。显式加 `--apply` 或使用 `maintain --publish both` 才会下发新配置，写前
   备份到 `paths.backup`（为空时为 `<paths.data>/backups/`）。恢复未完成的下发事务可以写回旧配置，
   包括在下次 dry-run 开始时。
5. **终端节点必须有 `_https_ok`。** 电脑端历史链路节点是例外（保留，但参与全量复核；
   无可用底座时随底座一起丢弃）；手机端无例外；无合格节点时 `build-phone` 报错且
   不覆盖旧产物。
6. **不要手工改线上 YAML。** 重新跑 `scan → verify → build-pc --apply`。
7. **涉及 Clash 的 CLI 命令共用跨进程锁。** `scan`、`verify`、`build-pc` 和
   `maintain` 须在锁内执行，包括启动时的事务恢复和预览。

## 代码地图

- `rust/crates/cnodes-core/src/`：全部业务逻辑；模块清单与职责见 `docs/ARCHITECTURE.md`。
  唯一必须记住的编辑陷阱：新增协议要同步的清单见 ARCHITECTURE「扩展点」，漏一处
  会被静默过滤。
- `rust/crates/cnodes-cli/src/main.rs`：clap 子命令。维护和续跑编排在 `cnodes-core/src/pipeline.rs`。
- `rust/crates/cnodes-runtime/src/maintenance_lock.rs`：跨进程维护锁。
- `config/settings.example.yaml` 和 `cnodes-domain/src/schema.rs`：配置模板与内置默认值。
  `config/settings.yaml` 存放本机覆盖项，键表见 [运维手册](docs/RUNBOOK.md#配置键)。

## 本机事实

- Clash Verge 控制器 `127.0.0.1:9097`，secret 在 `settings.yaml`；TUN 为 gVisor。
- 线上订阅、profile、runtime 的具体路径只在 `settings.yaml` 维护，不在文档中复述。
- 手机订阅服务由 `cnodes.cmd serve` 发布（`phone.port`，默认 59192）；手动启动是会话内
  进程，会话退出可能终止。需要持久化时用 `ops install` 注册 `<prefix>-serve` 登录启动
  任务；手机打不开时先 `status` 看端口，必要时重新 `serve` 或启动任务。
- 路由器已做 IP/MAC 绑定（`phone.host=auto` 时探测私有网段 192.168 / 10 / 172，优先
  192.168，兜底 127.0.0.1）；换路由器/网卡需重新绑定。
