# 贡献指南 (Contributing)

感谢你对 `clash-eval` 的关注与贡献！本项目强调**可重复、可检查、可回滚**的工程可靠性，任何改动都应确保不破坏正在使用的本机网络与线上配置。

## 开发环境准备

- **Rust 工具链**：`1.89+`（需包含 `rustfmt` 与 `clippy`）
- **PowerShell**：Windows PowerShell 7（`pwsh`）
- **离线回放与完整 CI 套件（可选）**：Node.js `22+` 与 Windows `.NET Framework 4` 的 `csc.exe`

## 构建与测试工作流

所有 Cargo 命令均在仓库根目录执行，并显式传入 `--manifest-path rust\Cargo.toml` 与 `--locked`：

```powershell
# 首次开发先缓存依赖，Fast 强制离线
cargo fetch --locked --manifest-path rust/Cargo.toml

# 日常开发快速检查（格式、Clippy 零警告、离线验收规则及全部可移植 Rust 单元与集成测试）
.\rust\check.ps1 -Suite Fast

# 修改调度、进程/TUN 生命周期、下发事务或恢复逻辑时必跑（含模拟控制器故障注入与独立 release 构建）
.\rust\check.ps1 -Suite Offline
```

依赖本机 `verge-mihomo.exe` 与 `coretest/Country.mmdb` 的测试已标记为 `#[ignore]`，仅在本地运行 `-Suite Full` 或 `-Suite Live` 时执行；详细测试口径见 [测试开发指南](docs/TESTING.md)。

## 不可破坏的核心不变量

修改核心逻辑前请务必熟悉 [架构设计文档](docs/ARCHITECTURE.md)，确保始终遵守以下不变量：

1. **直连探测必须核对实际路径**：物理网卡、进程旁路及 TUN 已关闭时不应强制切换。仅在确需临时关闭 TUN 时执行以下步骤。`scan` 与 `verify` 须先读取 `/configs` 中 `tun.enable` 的原状态并落盘 `tun-recovery.json`，关闭 TUN 后用 `network.control_target` 耗时校验绕过生效，并在正常退出及 `Ctrl-C` 回调时恢复原状态且读回核对。
2. **临时内核与线上完全隔离**：临时 `mihomo` 实例须使用独立的控制器/代理端口与工作目录；出口探测与 HTTPS 验证的代理客户端必须禁用连接复用（`pool_max_idle_per_host(0)`），且等待当前节点请求全部完成后再切换 `GLOBAL`。
3. **电脑端下发默认 `dry-run`**：仅显式传入 `--apply` 或 `maintain --publish both` 时才可写入线上配置，写前必须备份并维护 `apply-journal.json` 原子事务状态，失败自动回滚。
4. **终端节点必须通过真实 HTTPS 验证**：除电脑端保留复核的历史链路外，所有下发节点必须具有 `_https_ok == true`。
5. **涉及 Clash 的命令共用跨进程维护锁**：`scan`、`verify`、`build-pc` 与 `maintain` 必须在维护锁保护下执行。

## 扩展清单（防静默过滤陷阱）

### 1. 新增代理协议

协议白名单、手机端支持标记和底座优先级已集中在 `rust/crates/cnodes-domain/src/protocols.rs`。
新增协议时应：

1. 在 `protocols::PROTOCOLS` 中增加唯一注册项，声明 `ProtocolKind`、名称、`phone_supported` 与 `base_rank`。
2. 在 `parsing.rs` 中实现 URI 解析和必填字段校验（复用注册表判断协议是否受支持）。
3. 在 `sanitize::clean_node` 中补充参数规范化与安全清洗。
4. 若 `phone_supported: true`，必须在 `build_phone::builder_for` 中补充对应序列化实现；`registry_is_unique_and_covers_all_six_protocols` 及解析测试会检查注册表完整性。

### 2. 新增候选订阅源

- 请先阅读 [候选源说明](docs/SOURCES.md)，切勿提交需要登录、携带个人凭据或一次性 Token 的 URL。
- 按日期归档发布的公开源请使用动态日期占位符（如 `{YYYY}/{MM}/{YYYYMMDD}.yaml` 或 `{YYYYMMDD:-1d}`），避免硬编码具体日期很快失效。

## 提交与 Pull Request 规范

- 测试 fixture 与单测中仅允许使用合成凭据（如 `00000000-0000-4000-8000-...`）和保留域名（`.example` / `.invalid`），严禁提交真实节点、运行数据或本机 `settings.yaml`。
- 推送或发起 PR 前，请确认 `.\rust\check.ps1 -Suite Fast` 通过，并运行 `git diff --check` 确认无多余空白或行尾符问题。

## 产品化贡献 / Product changes

请参照[路线图](ROADMAP.md)和[测试指南](docs/TESTING.md)。涉及命令、默认值或风险提示时，请同步中英文文档，使用临时目录和合成数据，并说明回退步骤。

See the [roadmap](docs/en/ROADMAP.md). Keep both languages in sync, test with synthetic inputs in temporary directories, and explain rollback. Never attach credentials, real settings or unredacted logs.
