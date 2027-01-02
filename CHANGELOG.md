# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.1.1] - Candidate

### Security

- 升级 `tiny_http` 至 `0.12.4`，修复 `RUSTSEC-2026-0729`（HTTP Header 注入）与 `RUSTSEC-2026-0730`（HTTP 请求走私）。

### Added

- 新增 `core::inspect_exe` 与 `build_pc::pending_state` 只读诊断接口，并在 `init` / `doctor` / `recover` / `maintain --plan` / `wizard` / `schema` 中输出可执行的依赖与恢复提示。
- 新增 9 项离线回归测试，覆盖 `PATH` 内核解析、Unix 可执行位、独立 `mihomo` `config.yaml` 提取、损坏 `Country.mmdb` 与损坏 `apply-journal.json`、`doctor` HTTP 401 分类及跨控制器共存事务恢复提示。

### Changed

- 改进 `init` 跨平台探测候选（含独立 `mihomo` 目录与 `XDG_*` 变量），增强 `diagnose` 的 `PATH` 内核与自定义 `paths.coretest` MMDB 有效性校验（保持 schema v1 与 9 键脱敏契约不变）。
- 同步双语 `README`、`QUICKSTART` 至 `v2.1.0` 双平台正式发布指引，更新双语 `TROUBLESHOOTING` 排障表，并在 `ROADMAP` 中将 `v2.1.0` 产品化移入已完成。
- 升级依赖：`maxminddb 0.35.0`、`flate2 1.2.0`、`libc 0.2.192`、`indexmap 2.15.0`、`zip 9.10.1`；在 `.github/dependabot.yml` 中忽略 `dtolnay/rust-toolchain` 以保持 MSRV `1.89.0` 固定检查。
- 使用 `jiff 1.2.0` 替换 `chrono`，并清空 `rust/deny.toml` 中的 `RUSTSEC-2026-0543` 忽略项，实现零 ignore `cargo-deny` 审计。

### Fixed

- 统一 `config::load_strict_v2`、CLI 与诊断默认配置路径拼接为 `root.join("config").join("settings.yaml")`，避免 Windows 下混入正斜杠 `/`；在 Windows 计划任务脚本生成与校验中规范化盘符大小写与路径分隔符，并为 `serve` / `maintain` 均提供受控 `script_pattern` 匹配，修复 `ops restart-serve` / `ops install` / `ops uninstall` 误报脚本已修改的问题。

### Performance

- `check_interface_dns` 改为最多 16 个唯一域名的轻量化预检并在 TCP 流水线解析过程中实时拦截 Fake-IP，恢复纯 IP 先发与 DNS/TCP 并行重叠。
- 直连路由模式下将 `exit` 复核并发从 4/2 提升至 16/8，并修复 `verify` 阶段 `ProbeScheduler::defer` 在节点数低于 2 倍并发时几乎恒拒绝延后的问题。
- `fetch` 的 `outage_guard` 改为流式门控，任意首波健康源完成即刻放行剩余队列，消除首波慢源同步屏障。
- 握手分片派发优先调度 `recent_verified` 节点并均匀穿插 UDP 节点，避免队尾重试悬崖与队头黑洞 UDP 扎堆。
- 收紧出口探测单次请求超时（Cloudflare `10s → 6s`、`ip-api` `8s → 5s`、重试间隔 `800ms → 500ms`），保持客户端兜底超时不变。
- `build_pc` 线上复核首轮测得正延迟即短路跳过第 2 轮，单节点复核超时收紧至 `5s`，高并发档 `pc.recheck_workers` 提至 `16`，热加载后改用最短窗口 + 控制器就绪轮询。
- Windows `effective_tcp_workers` 上限由 `256` 提升至 `384`，`tcp_retries` 并发提至 `64`；`--throughput` 高并发档提升 `scan.tcp_workers`（`384`）、`scan.handshake_workers`（`128`）、`scan.refine_workers`（`48`）与 `verify.concurrency`（`32`，完整复用扫描阶段缓存的 32 个直连客户端），并将高并发启动日志改为动态读取配置。

## [2.1.0] - 2026-12-28

- 发布前核对程序、Cargo 与标签版本，检查双平台归档内的文档链接。
- 新增可选的 `init --interactive` 与本地脱敏 `diagnose`。初始化先校验再写入，已有不同内容的 .bak 时停止覆盖。
- 增加 Linux x86_64 GNU 候选打包与双平台发布核验、双语安装和回退指南、反馈模板及路线图。正式支持以通过验收的发布资产为准。

## [2.0.1] - 2026-12-26

- 修正维护锁冲突、回滚与恢复退出码。退役检查按指定根目录检查嵌套事务，无法确认状态时拒绝退役。
- 统一生产、校验、计划和迁移的配置检查。迁移拒绝未知版本和冲突备份，预览脱敏，保留旧版零预算和旁路别名。初始化失败不再写入默认配置。
- 修复匿名服务使用自定义目录时重启更换令牌的问题。统一维护计划的预算和发布目标，拒绝冲突参数。健康异常和恢复命令保持单份 JSON。
- 以强类型默认配置派生运行快照，验证与构建接入领域类型和质量规则。发布收据绑定候选清单，安全和覆盖率检查纳入必需任务。


## [2.0.0] - 2026-12-26

### Breaking changes

- 生产配置强制要求 `schema_version: 2`（强类型 `Settings`，拒绝未知键与端口冲突）。1.x 配置使用 `cnodes config migrate --apply` 自动备份并迁移到 `config/settings.yaml.v1.bak`；`cnodes init` 直接生成 v2 配置。
- 引入统一 v2 退出码：配置错误 `3`、锁冲突 `7`、下发失败并已回滚 `9`、恢复失败需干预 `10`、健康检查异常 `11`。
- 新增 `maintain --publish none|phone|both` 明确发布目标，`--publish none` 强制只预览，`--publish both` 等同于 `--apply`。

### Architecture

- 物理拆分为四个独立 crate：`cnodes-cli`、`cnodes-core`（流程编排）、`cnodes-domain`（类型、强类型配置、协议注册表、解析清洗、选点策略、节点状态类型与质量规则）、`cnodes-runtime`（内核生命周期、网络与 DNS、TUN 与旁路、状态目录、计划任务、事务、MMDB、互斥锁）。
- `Config` 携带强类型 `settings` 作为数据源，新增类型化节点状态 `Candidate` 与 `VerifiedNode`（只能通过 HTTPS 验证构造）和纯质量策略模块 `quality`。
- 新增 `cnodes recover` 显式恢复未完成 TUN 与下发事务，支持 `--json`。

### Security and quality

- 集成 `cargo-deny`（漏洞公告、许可证、来源策略，配置于 `rust/deny.toml`）与 `cargo-llvm-cov` 覆盖率基线门禁（70%），实测全工作区行覆盖率约 76%。
- 严格 Live 验收兼容 v2 配置，实网收据继续在 `release-receipts` 分支绑定精确二进制 SHA-256。

## [1.3.0] - 2026-12-26

### Fixed

- 提高最低 Rust 版本声明为 1.89，与锁定依赖 `zip 9.10.0` 的要求一致，并在 CI 中验证。
- 使用专门的单节点站点同步测试替代对批量回放瞬时重叠峰值的假设，避免在两核运行器上因请求排队误报并发失败。
- 启用 GitHub 私密漏洞报告，文档与预览路径的 TUN 行为说明与实际逻辑保持一致。

### Security

- 局域网订阅服务在未配置 `phone.token` 时自动启用持久化随机令牌并备份原配置，旧匿名链接返回 401。已有令牌的用户不受影响，仅本机回环访问仍允许匿名。升级后需按本机提示重新导入手机订阅；HTTP 传输内容本身不加密。

### Added

- 发布候选绑定提交与二进制 SHA-256 收据，正式标签发布前校验对应的实网验收结果；验收工具支持显式指定候选程序、冻结源清单哈希和独立测试输入。

## [1.2.0] - 2026-12-25

### Added

- 新增 `cnodes prune`：默认 dry-run，安全清理旧运行目录、手机端旧版本与已完结（`committed`/`restored`）的电脑备份；支持 `--apply` `--keep-runs` `--keep-generations` `--keep-backups` `--min-age-mins`，保护 `.cnodes-current` 指向的活动版本、未完结备份、正在运行或近期活跃的 `stage-*.json` 与 `logs/maintain.log`，拒绝跟随符号链接与 Windows NTFS junction/重解析点，部分删除失败时逐类报告并以非零退出。`--apply` 与其他维护命令共用跨进程锁。
- `cnodes status` 复用手机端 HTTP 连接并检查 `clash.yaml`，读取守护状态快照时显示 `last_status`、`last_run_at`，进程已退出时提示 `[进程已退出，快照陈旧]`（Linux `/proc`、Windows `OpenProcess`、其他 Unix `kill -0`）；`status --json` 增加 `daemon` 字段。
- 新增单内核并发路由模式（`temp_core.routing_mode: auto`，基于 `mode: rule` + `IN-USER` 规则与末尾 `MATCH,REJECT` 兜底，异常时自动回退至传统 `global` 多进程模式），并支持提前复测与提前出口探测重叠调度。
- Windows `ops` 原生支持 `wscript.exe` 无窗口静默计划任务（`cnodes-silent.vbs`），并兼容旧版 `cmd.exe` 任务校验与孤儿脚本拦截。
- 新增 8 个上游筛选候选订阅源，同步清理失效源并整理 `config/sources.txt` 与 `docs/SOURCES.md`。

### Changed

- 停机信号统一由 `ctrlc` 的 `termination` 特性处理：`Ctrl-C`、Unix `SIGTERM`/`SIGHUP` 与 Windows 控制台关闭/关机事件均触发优雅停机，订阅下载、gzip 解压落盘、验证与稳定期等待、直连会话探测均可及时取消。
- 直连 HTTP 客户端通过自定义 DNS 解析器在同一次查询中校验并固定公网地址，消除 DNS Rebinding 与检查/使用不一致（TOCTOU）窗口；`is_non_global_ip` 与解析模块的公网判定合并，补充 `0.0.0.0/8` 与 IPv6 特殊地址段；被拦截的重定向视为终止错误，代理客户端不再对重定向目标做本机直连解析。
- 出口 IP 探测限制响应体为 16 KiB 并规范化 `ip-api` 字段，探测、直连 worker 与验证代理客户端一律禁用自动重定向。
- 重构 `PATH` 可执行文件解析：Unix 校验执行位，移除 Windows 无扩展名回退，合并重复实现；旁路内核暂存先规范化源路径，修复相对符号链接失效并清理残留别名。
- 性能优化：下载阶段缩短默认超时、支持 `gzip` 解压与大源优先调度；`pool` 改为按路径顺序分批并行解析并复用连接标识；`scan`/`verify` 引入双核 LPT 握手复测、TCP 域名去重解析、近期有效节点重试索引、代理/直连客户端复用及热路径分配优化。
- 加固电脑端下发复核与内核池容错：细化 `delay` 探测错误分类、提交前读回核对期望 `mode`/TUN/分组，隔离内核池按物理槽位独立降级，并补齐 TCP+UDP 端口预留与 Windows 私有 Job Object 进程回收。
- 以 `maxminddb` 与 `subtle` 替换自研 MMDB 解析及恒定时间比较；将 Live 验收、样本冻结与规则测试迁移至 Rust（`cnodes-test-support`）并移除 Python 验收依赖；升级工作区依赖 `base64`（`0.23.1`）、`socket2`（`0.6.7`）与 `zip`（`9.10.0`）。

### Fixed

- 修复无效候选源告警、TCP 探测取消响应迟缓与出口探测回退问题。
- 修复 `prune` 在 Windows 重解析点、嵌套旧版运行备份、时钟回拨/溢出场景下的保护漏判，并避免符号链接占用保留名额。
- 适配 Rust 1.101 新增的 `clippy::unnecessary_lazy_evaluations` 与 Windows 平台 `clippy::needless_bool` 告警。
- 修复两轮代码审查发现的 39 项安全、并发中断、跨平台与规范问题（含下发事务 Windows 路径匹配与旧版嵌套事务倒序恢复、Unix 维护锁路径统一、计划任务 `restart-serve` 精确清理子进程树防止假重启等）。

## [1.1.0] - 2026-12-19

### Added

- 补充开源许可证与社区治理文档：`LICENSE`（MIT）、`SECURITY.md`、`CONTRIBUTING.md` 与 `CHANGELOG.md`。
- 订阅源清单 URL 支持动态日期模板占位符：`{YYYY}`、`{MM}`、`{DD}`、`{YYYYMMDD}` 以及前推天数偏移 `{<TOKEN>:-<N>d}`（`0 <= N <= 30`，如 `{YYYYMMDD:-1d}`）。
- 新增纯 Rust 离线 MaxMind DB (`Country.mmdb`) 解析器 `mmdb`，`geo` 阶段默认本地离线查询节点国别，不再默认向明文 `http://ip-api.com` 批量发送服务器 IP（可通过 `geo.online_fallback: true` 显式开启回退）。
- 为 `cnodes serve` 与 `build-phone` 新增 `phone.token` 访问令牌鉴权（支持显式令牌与 `auto` 持久化至 `.cnodes-token`、`/<token>/` 路径前缀恒定时间校验、`--token` CLI 参数、访问日志脱敏、`Cache-Control: no-store` / `X-Content-Type-Options: nosniff` 响应头），并将 `serve` 升级为 8 线程并发处理。
- 新增 `cnodes init` 自动探测与初始化向导（及 `start.cmd` `[I]` 入口）：自动探测 Clash Verge / Mihomo Party 路径、控制器地址与密钥、绑定 `local` profile、生成随机 `phone.token`、准备种子订阅并校验复制 `Country.mmdb`。
- 新增免关全局 TUN 不断网旁路扫描与验证能力（`--bypass auto|interface|process|disable_tun` 与 `network.bypass_mode` / `network.bind_interface` / `network.bind_ip`）：支持自动枚举物理网卡（Windows `GetAdaptersAddresses` / `IP_UNICAST_IF`，Linux `/proc/net/route` / `SO_BINDTODEVICE`）与临时内核 `interface-name` 注入、`cnodes-mihomo` 进程直连规则隔离，`auto` 模式下旁路探测受阻可自动无缝回退至关闭 TUN；`start.cmd` 新增 `[7]` 快捷菜单项。
- `build-phone` 同步发布通用 Clash Meta 订阅文件 `clash.yaml`（聚合 `pc.regions` + `phone.regions` + `phone.extra_regions` 并内建 DNS/规则组），`cnodes serve` / `daemon` 新增 `/clash.yaml` 与 `/clash-meta.yaml` 兼容路径并附加 `profile-update-interval: 24` 与 `Content-Disposition` 响应头，兼容 Clash Verge / Mihomo / FlClash / Stash 等全平台客户端。
- 新增跨平台 `cnodes daemon` 常驻守护模式：单进程内并发运行多线程 HTTP 订阅服务与周期/每日定时维护调度器（`--interval-hours` / `--daily-at` / `--run-on-start` / `--no-initial-run` / `--max-runs`），支持 5 MiB 自动轮转日志 `data/ops/daemon.log`、运行状态快照 `data/ops/daemon-status.json`、按轮次细粒度维护锁及 `Ctrl-C` 优雅停机。

### Changed

- 将 `temp_core.secret` 默认值由固定弱口令 `"x"` 改为空 `""`，未显式配置或设为 `"auto"` 时每次启动主/辅临时内核均动态生成独立的 32 位随机一次性密钥。
- 将 `config/sources.txt` 中硬编码过期日期的链接替换为动态日期模板并消除无关冲突重名。
- 补全 Rust workspace 与子 crate（`cnodes-core`、`cnodes-cli`）的包元数据与 README 徽章、合规免责声明。
- 将 `rust/test-support/live.py` 中对源清单数量的固定 `77` 校验改为可选参数 `--expected-sources` 与 `--sources` 支持，并新增可选 `--baseline-hash` 参数（默认保持原 `BASELINE_HASH`，`rust/check.ps1` 支持 `-BaselineHash` 透传）。
- 优化 YAML 歧义值序列化回填逻辑、节点所有权复用、阶段计数、发布数据复用与地理查询缓存（R18–R21），并在 `docs/benchmarks/20261218-phase5-offline.md` 归档离线复验与性能对照数据。
- 收紧 Release 工作流权限与发布校验：构建作业降为只读、校验标签与提交强绑定并在独立 `publish` 作业中复核标签与校验和后发布，不再覆盖既有 Release 资产（R08）。
- 扩展高召回场景下 `exit` / `verify` 隔离内核并发上限至 `12`（默认仍保持 `6`，`--throughput` 提升为 `10`），并将多辅助临时内核改为并行冷启动、保持连续槽位映射与单核故障降级隔离。

### Fixed

- 修复下发恢复前的事务归属校验缺陷，改为无副作用归属验证；新事务集中保存至统一目录并兼容旧版嵌套运行目录（R01–R02）。
- 修复 Windows 计划任务管理风险：按配置安全重启订阅服务，并在注册或卸载失败时回滚任务与脚本（R03–R04）。
- 修复 Windows 网卡枚举缓冲区对齐与重试安全问题，仅在返回 `NO_ERROR` 时遍历链表（R05）。
- 修复中断取消信号未贯穿握手与复测队列的问题，确保取消后尽快终止剩余工作（R06）。
- 统一域名解析安全策略，解析结果沿用公网地址限制（R07）。
- 修复关闭鉴权时访问日志仍暴露历史令牌路径的问题（R09）。
- 修复并发请求下 `auto` 令牌非原子初始化问题（R10）。
- 修复直连节点重名冲突导致的误合并或统计偏差（R11）。
- 修复交互菜单空回车误触发命令的问题，并新增手机端免下发续跑入口 `[8]`（R12–R13）。
- 统一 `status --check` 退出码语义，并在维护恢复摘要中准确区分 `direct_prepare` 与 `direct_restore` 失败阶段（R14–R15）。
- 修复 Windows TCP 并发预算与实例数指标不一致问题，并支持小数下载超时（R16–R17）。
- 修复守护日志在备份文件已存在时的轮转问题与失败 DNS 缓存重试，完善 2 MiB 并发 GET/HEAD 响应一致性（R22、R24）。
- 修复离线回放脚本失败时清理现场导致证据丢失的问题（R23）。
- 修正 `docs/RUNBOOK.md` 中的高并发参数示例及配套架构、测试与安全文档说明。
- 修复 Release 打包工作流遗漏 `start.cmd`、`rust/start.ps1`、`LICENSE`、`CHANGELOG.md` 与 `docs/SOURCES.md` 的问题。
- 修复 Release 解压目录布局下 `cnodes.cmd` 与 `rust/start.ps1` 无法识别根目录 `cnodes.exe` 的问题。

## [1.0.0] - 2026-12-14

### Added

- 基于 Rust workspace（`cnodes-core` + `cnodes-cli`）构建完整的免费节点抓取、去重清洗、直连扫描、HTTPS 真实流量验证与双端下发流水线。
- Windows `WSAPoll` 非阻塞 TCP 探测、双核交错首轮握手、多临时 `mihomo` 内核并发出口探测与 HTTPS 并行站点检查。
- 扫描/验证共享 TUN 生命周期保护（`tun-recovery.json`）、跨进程维护互斥锁与电脑端三文件原子替换事务回滚（`apply-journal.json`）。
- 手机端双缓冲版本原子发布（`.cnodes-current`）、二维码图集生成及局域网静态订阅 HTTP 服务（`cnodes serve`）。
- `start.cmd` / `rust/start.ps1` UTF-8 交互式控制台、`ops` Windows 计划任务管理、`metrics` / `compare` 脱敏运行指标对比，以及 GitHub Actions CI / Release / Dependabot 自动化配置。
