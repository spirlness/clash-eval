# 测试与开发

在 Windows PowerShell 7 中从仓库根运行。依赖 Rust 1.89 或更新版本、rustfmt、Clippy。
离线验收、样本冻结和 Live 由 [cnodes-test-support](../rust/test-support/Cargo.toml) 提供，所有套件均无需 Python。默认生产构建不包含此工具。
除 Fast 外，各套件的隔离回放还使用 Node.js 22 或更新版本及 Windows .NET Framework 4 的 csc.exe。
所有 Cargo 命令读取仓库中的锁文件。测试脚本临时隔离本机 CNODES_CONFIG、CNODES_ROOT 和编译目录设置，退出时恢复。
避免与维护、扫描、验证或并行测试同时运行。Windows 上检测到已有维护锁时最多等待 20 分钟，超时退出，不关闭现有进程。

## 开发循环

1. 从 bug 或行为变化提炼一个可重放的输入，在对应模块加入单元测试。跨模块的业务契约写在 crates/cnodes-core/tests，命令退出码和文件副作用写在 crates/cnodes-cli/tests。
2. 用最小测试复现问题，再改实现。样本使用合成凭据和保留域名，控制器使用随机回环端口。仓库中不保存真实订阅、控制器密钥和运行目录。
3. 运行 Fast，检查工作区差异和错误路径。改动网络并发、生命周期、发布或恢复时运行 Offline。仅在允许本机真实内核测试时运行 Full。性能改动另跑 Bench。
4. 记录版本、样本大小、配置、各轮原值、输出差异及无法覆盖的情况。更新配置模板和运维手册。提交前检查 git diff --check，禁止提交本机产物。

```powershell
cargo test --locked --manifest-path rust\Cargo.toml -p cnodes-core checkpoint_invalidates
.\rust\check.ps1 -Suite Fast
.\rust\check.ps1 -Suite Offline
```

| 套件 | 范围 |
| --- | --- |
| Fast | 格式、Clippy 全目标零警告、离线验收规则、固定抽样及全部可移植 Rust 单元与集成测试 |
| Offline | Fast、独立 release 构建、模拟控制器（含 `build-phone` + `build-pc --apply` 提交闭环）、故障注入及中断恢复，全程使用本机依赖缓存 |
| CI | Fast、Windows `debug` 构建（发版工作流通过 `-BuildProfile Release` 复用单次 release 构建）及模拟故障回放。Windows GitHub Actions 在代码变更的 push、PR 或手动触发时运行 |
| Full | 包含 CI 全部检查，另执行依赖本机 mihomo 的三个内核测试、一个电脑端预览测试和两个使用模拟工作站的沙箱恢复测试 |
| Bench | Fast、独立 release 构建和指定基线的三轮交替对照 |
| Live | 包含 Full，另用独立的基线程序和已冻结的出口样本执行实网对照，会短暂切换并恢复工作站 TUN |

Fast、Offline、Bench 强制 Cargo 离线，依赖必须事先缓存。CI 允许下载构建依赖，测试仅使用回环服务；Windows CI 拆分为 `windows-build-test` 与三个并行 `windows-replay` 分片（`transactions`、`pool`、`direct-core`），包括文档 PR 在内的所有 PR 均生成 Required checks 汇总结果。本地 `Offline`/`Full`/`Bench`/`Live` 默认使用 `candidate/release`。Full 与 Live 使用默认安装位置的 mihomo 和 coretest/Country.mmdb，后者可以用 CNODES_TEST_COUNTRY_MMDB 指定。
直接执行 `cargo test --locked --workspace --manifest-path rust\Cargo.toml` 可运行全部可移植测试。仅 `Full` / `Live` 会通过 `--ignored` 显式运行上述本机内核测试。脚本每步检查退出码。只有全部通过时才可把构建标为已验证。

## 故障回归与计时

下载调度专项使用 16 个本地 HTTP 源、4 个工作线程，先预热两次，再按 ABBA BAAB 顺序交错对比。每轮检查清单顺序、文件名和全部字节。历史抽样回放只在本地读取指定目录，用上一轮电脑预览近似当时的订阅，上一轮合格记录作为历史，在当日同样的 6144 预算下比较已知合格节点命中数。未实测的新候选不算失败。执行前把下面的样本名替换为本机两次成功维护的目录名。

```powershell
$env:CNODES_BASELINE = (Resolve-Path rust/target/baselines/378c445/cnodes.exe).Path
node rust/test-support/fetch-bench.cjs
$env:CNODES_BUDGET_PREVIOUS = (Resolve-Path "data/runs/$previous").Path
$env:CNODES_BUDGET_CURRENT = (Resolve-Path "data/runs/$current").Path
cargo test --locked --offline --manifest-path rust/Cargo.toml -p cnodes-core --lib -- replay_quality_budget --ignored --nocapture
Remove-Item Env:CNODES_BASELINE, Env:CNODES_BUDGET_PREVIOUS, Env:CNODES_BUDGET_CURRENT
```

直连回放增加已关闭 TUN 的自动模式，检查扫描和验证的控制器写入均为零、关闭时间为零。真实 Live 预检要求关闭下载退避、双路径故障提前停止及共享时间预算。该套件执行受控关闭和恢复流程，不能用于证明物理网卡旁路可用。

[架构重构离线验证报告](benchmarks/20261219-refactor-offline.md)包含回放结果、三档基准与复验命令。

`Offline` 会编译 `FixtureCore.cs` 并执行 `replay.cjs --smoke`。故障注入仅在临时目录、合成节点和回环控制器中执行，不读取本机订阅。失败时保留现场。需要单独复查时，在成功构建离线候选后运行以下命令。

```powershell
$env:CNODES_PROFILE = 'candidate/release'
node rust/test-support/replay.cjs --faults
Remove-Item Env:CNODES_PROFILE
```

- 下发测试覆盖部分 503、畸形证据、明确单节点失败、全空、模式或 TUN 未生效、跳过复核、剔除后二次下发状态不符和回滚失败。核对原文件字节、控制器快照和事务状态。
- 强制退出覆盖 `-t` 和代理运行期，检查模拟子进程消失、无关旁观进程存活、端口释放和下次持锁恢复。另覆盖外层作业下的嵌套作业启动兼容与 Ctrl-C 路径。
- 内核池覆盖 1、5、9 号槽分别失败、同时失败、12 核正常、跨阶段复用并补齐退役槽位、主核请求异常、集中超时及复测提前执行。400 份样本覆盖双核分片和握手辅助核中途失效。默认 300 ms 与缩短等待的场景独立报告。
- 直连路由（`IN-USER`）专项回放覆盖 `direct-scan`、`direct-exit-retry`（集中失败时复核两轮并核对工作槽位数）、`direct-verify`（含延后重派与 `switches=0`）、`direct-maintain-reuse`（跨阶段复用单个主内核）、`direct-auto-fallback`（老内核拒绝规则时 `auto` 自动回退 `global`、`direct` 强制失败并恢复 TUN）以及 `direct-ctrlc` 中断清理。
- `metrics.json` 的 `attempt_ms` 是本次工作时长，`work_ms` 累加各次工作，`duration_ms` 包括续跑前的空闲。中断或旧版摘要只能从已记录阶段估算。按次查看 `attempt_stages_ms`，`stages_ms` 是各阶段累计值。
- `direct_session.off_ms` 是最近一次直连会话中确认关闭到确认恢复的时间。原本关闭或未切换记为 0，关闭后未确认恢复记为 null。旧 `tun_ms` 只表示操作窗口。`*_thread_ms` 在多实例间累计，不能加到总墙钟耗时。
- `first_failed_nodes`、`final_failed_nodes` 按实际请求的节点计，`first_transport_failures`、`transport_failures` 按站点计，`retry_backoff_ms` 记录实际阻塞退避毫秒数（延后冷却与尾部原地等待均计入 `wait_thread_ms`）。内核拒绝的配置单独报告。

## 运行隔离版本

```powershell
.\rust\target\candidate\release\cnodes.exe doctor
.\rust\target\candidate\release\cnodes.exe status --json --check
```

仓库根的 `.\cnodes-dev.cmd` 是上述候选程序的快捷入口，使用本机配置。它指向最近一次构建，请先确认测试成功。
测试构建使用独立目录，避免 Windows 正在运行的 serve 锁住默认 release 文件。
可以在当前进程临时设置 CNODES_EXE 指向候选程序后使用 cnodes.cmd。若切换程序版本，请为新维护创建新目录。
替换程序前先备份已有可执行文件。已启动的服务继续使用原程序直到重启。

## 回放与性能判断

```powershell
.\rust\check.ps1 -Suite Bench -Baseline .\rust\target\baselines\f180d29\cnodes.exe -Samples 8
```

省略 -Baseline 时使用本机冻结的 rust/target/baselines/f180d29/cnodes.exe。文件缺失时显式指定一份从该提交构建的独立副本。
示例中的 release 程序仅适合与它自身版本比较。为避免程序被覆盖，请勿把 candidate/release 目录下的构建用作基线。
基线应为已有双内核出口及同节点并行站点检查的版本。可用 8、48、160 三档样本。
每轮请求延迟固定 550 ms，序列为 AB、BA、AB。输出位于 rust/target/benchmark.jsonl，
A 是指定基线，B 是候选。peakMiB 每 200 ms 采样 CLI 及已启动模拟内核的合计工作集，可能漏掉短暂尖峰。采样器进程本身不计入。回放日志位于 rust/target/fixture-*。所有断言通过后才清理回放目录。失败时查看 `Replay evidence retained` 对应目录。单个回放子进程及采样器设有两小时超时。
模拟代理故意返回 502，检验请求数量、节点身份与顺序、切换时无在途请求、失败不能通过 HTTPS 门槛、
辅助内核降级、TUN 恢复以及子进程清理。续跑测试还会修改源清单并确认旧检查点被拒绝。

该负载不会评估公网成功率、真实 TCP 长尾或电脑端热加载。禁止把该结果当作完整维护加速比。
真实网络对比应固定候选、预算和缓存状态，交替顺序，统计 TUN 窗口、HTTPS 合格集、地区、最终入选、
CLI 与子进程合计工作集。若出现跨节点串用、恢复失败、未验证节点被发布或结果质量明显退化，停止推广。

握手与复测各有一个独立中断场景。模拟内核将指定轮次的延迟请求阻塞 4 秒，测试程序在收到首条阻塞事件时发送 Ctrl-C。断言只有一条阻塞事件、退出码为 130、模拟 TUN 恢复、子进程退出且未写入完成指标。离线回放用固定数字地址作为 UDP 节点标识，实际请求只到回环模拟内核。

单元测试用替身模拟 Windows 网卡枚举重试，用内存 DNS 缓存验证地址限制，并同步启动 4 个线程在 12 个空目录分别初始化自动令牌。每组全部返回值都必须与落盘值一致。

守护模式的离线回放使用本地慢速订阅源，在下载期间向隔离测试进程发送 Ctrl-C。检查退出码 130、守护状态 `stopped` 和本轮 `cancelled`，并断言没有 TUN 写入、订阅发布或电脑下发。Rust 回环测试会实际读取自定义目录的订阅页，并访问页面中使用实际监听端口和令牌的两种订阅链接。

## 排障和回退

辅助内核受限时设置 verify.workers 和 scan.exit_workers 为 1。复核异常时将 pc.recheck_workers 设为 1。
fetch.backoff 默认关闭。失败后先看 history、doctor 及运行目录内的 summary.json，恢复约束见 RUNBOOK.md。
测试期间不要使用线上 maintain --apply 代替模拟环境。

当前 Bench 在相同样本上分别计算 scan 与 verify 的三轮耗时中位数。任一阶段比基线慢超过 5% 即退出失败。
查看 rust/target/check-Bench.json 的二进制哈希、中位数和超限阶段。Offline 的汇总及各场景记录为 check-Offline.json 和 smoke.jsonl。
进程异常退出时以当前命令退出码为准，不能用以前的通过记录替代。CI 仅上传汇总和模拟场景数据。

Rust 回环 HTTP 测试覆盖 200、204、403、429 和 500。确定性单元测试模拟先超时再成功、两次成功站点互补、取消、部分出口恢复、大面积失败、`-t` `proxy N:` 0-based 剔除解析以及 `tun::recover_pending` 跨控制器拒绝恢复。
集成测试在临时目录中用 502 响应模拟失败，30 个出口全部失败时最多三轮，验证阶段逐个节点核对切换和请求结束事件；CLI 集成测试覆盖 `control_min_ms` 探测过快自动中止并恢复 TUN、跨进程维护锁拦截与恢复，以及通过模拟控制器完成 `build-phone` + `build-pc --apply` 成功提交闭环。
新增的确定性测试覆盖：`prune` 的保留策略、符号链接/重解析点保护、嵌套旧版备份、活跃 `stage-*.json` 保护与部分删除失败；本地 302 重定向到回环地址的 SSRF 拦截；下载、gzip 解压、握手/验证及稳定期等待的取消；出口探测 16 KiB 响应上限；Unix `PATH` 执行位、旁路内核相对符号链接暂存；`status` 的空 `clash.yaml`、符号链接快照及进程已退出的陈旧快照。
离线结果不能替代下方实网验收。

## 本机回放记录 · 2026-12-13

[12 个样本的原始记录](benchmarks/20261213.jsonl)只含模拟负载统计，均为 Windows release。
每次使用 8 个候选，模拟代理等待 550 ms 后拒绝连接。每组 3 次，表中取中位数。
包含控制探测、模拟内核启动和退出以及采样器退出等待。CLI 与模拟内核合计工作集采用峰值的中位数。

| 命令 | 旧版耗时 | 重构版耗时 | 旧版工作集 | 重构版工作集 |
| --- | ---: | ---: | ---: | ---: |
| scan | 10.37 s | 10.34 s | 57.43 MiB | 57.42 MiB |
| verify | 12.08 s | 9.72 s | 34.02 MiB | 57.42 MiB |

verify 时长降低约 19.5%，内存增加约 23.4 MiB。两版各发出 24 次验证请求。
scan 的差异很小。这批节点走 UDP 协议，不能据此评估 TCP、DNS 缓存或电脑端复核。
基线程序 SHA-256 为 `31B8ED53F690DFB9AA9025048D0F7DB49CAD4542E2739DADDF44A2D376E42ED8`。
重构版程序 SHA-256 为 `E8E51A370156D21B038024A6ADD33D4EE6FA2529D6320636E4ED47506D9C61F7`。
此后调整了 history 和 sources 的文本显示。后续重建的二进制哈希会变化。

### 直连路由专项检查

使用已编译的模拟内核和候选程序，设置 `$env:CNODES_PROFILE='candidate/release'` 后运行 `node rust/test-support/replay.cjs --direct`。其中 `direct-overlap` 模拟慢握手，检查已完成复测的节点能提前探测出口，并确保每个节点只发出一次首轮请求且输出顺序不变。

`retries` 统计进入重试的节点数，`recovered` 统计最终恢复的节点数。单站传输故障额外整组复核的次数和恢复数另记为 `isolated_rechecks` 和 `isolated_recovered`，不应重复加到节点总数中。

## 实网验收

从仓库根运行 [gate](../rust/test-support/src/gate.rs) 可只读复核已有证据。常规 CI 只运行离线测试。退出码 0 表示通过，1 表示报告完整但未达标，2 表示参数、证据或执行有误。退出码非零时不推广。

```powershell
cargo test --locked --manifest-path rust/Cargo.toml -p cnodes-test-support
if ($LASTEXITCODE -ne 0) { throw "验收工具自测失败" }
$trial = Get-ChildItem -Path 'data/compare/live-*/trial' -Directory |
    Sort-Object FullName -Descending | Select-Object -First 1
if (!$trial) { throw "没有可复核的本地验收记录" }
cargo run --locked --manifest-path rust/Cargo.toml -p cnodes-test-support -- gate $trial.FullName
if ($LASTEXITCODE -ne 0) { throw "实网验收未通过" }
```

Windows 上可用 `live --preflight` 核对当前配置、候选及基线程序摘要、样本、控制器和本机文件。预检调用 `doctor`，不切换 TUN。先用 Full 构建候选，基线文件和预先记录的 SHA-256 在下面的两条命令中保持一致。

```powershell
$candidate = (Get-FileHash rust/target/candidate/release/cnodes.exe).Hash
$baseline = '预先保留的基线副本路径'
$pinned = '基线冻结时记录的 SHA-256'
cargo run --locked --manifest-path rust/Cargo.toml -p cnodes-test-support -- live --preflight --candidate-hash $candidate --baseline $baseline --baseline-hash $pinned
```

需要执行真实验收时运行 `.\rust\check.ps1 -Suite Live -Baseline $baseline -BaselineHash $pinned`。实测会暂时关闭工作站 TUN，电脑热加载和订阅写入仅发往隔离副本。原始证据保存在 `data/compare/live-*/trial`，汇总保存在 `rust/target/live-result.json`。省略基线参数时沿用历史基线和固定摘要。

### 实测口径

- A 为优化之前的双内核版本，B 为待验收版本。记录 SHA-256。B 执行一条完整的 daily 维护并包含正式电脑复核。冻结当前源清单的 SHA-256 和实际条数，保持 6,144 份扫描预算、两轮电脑复核及原必需站点规则。使用全新目录、独立的电脑实例、手机发布目录和文件副本。保留 TUN 的真实切换、读回及恢复检查，严禁将热加载或写入发往线上。不能用预览耗时加复核时间替代整轮实测。
- 进程启动到退出的实测墙钟时间及 summary.json 时长都必须小于 420 秒。两者相差达到 5 秒拒收。包含下载失败和重试、手机发布、电脑热加载、剔除以及事务提交。四次额外质量复测不属于日常任务计时。
- 从日常送验样本去掉 HTTPS 结果字段，使用固定随机种子 20261213 打乱，优先按地区和不同 `server:port` 端点各取一份，再补足未覆盖地区及不同端点，池内唯一端点不足时才补重复端点至 30 份。抽样不看通过与否。按 A、B、B、A 复测，所有输入必须逐字节相同，按不含名称和元数据的连接配置识别节点。每次结果必须与 gstatic 204、google 204、cf 200 同时匹配的判断一致。
- A 两轮都成功的连接必须在 B 至少成功一次。A 两轮都覆盖的已知地区必须至少出现一次，B 的两轮合计成功次数不得低于 A。基线没有稳定连接或地区则拒收。地区取自冻结的扫描结果，衡量的是相应配置是否通过 HTTPS，不能据此证明出口 IP 始终不变。
- 同一试验目录保存 runs/live 下的阶段数据、backups 下的单个 committed 事务、phone 的活动指针、隔离的 profile.yaml 和 subscription.yaml 以及 q1A、q2B、q3B、q4A 四组 scan.json 和 verified.json。父目录中 baseline.json 记录程序哈希，metrics.jsonl 连续记录整轮及四次复测的 slot、side、stage、rc、unchanged、seconds、peakMiB 和验证 passed、fallback。原始证据含凭据，只保存在忽略目录内。

### 连续两轮质量

既有六项验收规则保留。`repeatability` 另列基线稳定分母、候选两轮各自保留数与比例、两轮共同保留率、缺失地区、候选轮间地区变化（`changed_region_between_candidates`，覆盖候选两轮共同出现的所有节点）、相对稳定基线的每轮地区变化（`changed_region_from_baseline`）及同版本连续两轮通过集合对称差（`within_version_flips`，依次为 A 与 B）。报告顶层另附脱敏的 `cohort_diagnostics`，记录 `total_nodes`、`unique_endpoints`、`duplicate_endpoint_nodes`、`passed_unique_endpoints`、`count_diff`、`endpoint_sum_diff`、`within_version_node_flips` 及 `within_version_endpoint_flips`，便于区分节点抖动与重复上游端点放大。分母为零时比例为空，小于 10 标注 `small_sample`，标注仅作提示。出口组按实际扫描返回数计算未知比例，并单列每轮返回数。

Live 在历史组之外，从上次与本次都通过 HTTPS 且出口已知的配置中固定最多 21 份，剥离测量字段后按 ABBA 复测。该组最多额外执行 4 次隔离扫描，仍需真实 TUN 切换。没有合适样本时 `recent_exits` 为空。输入、摘要和逐轮结果存放在私有试验目录中。离线规则测试不触发该流程。

### 出口缺失回归

2026-12-28 的首轮 Live 使用 12 月 26 日样本，四轮扫描均为零，稳定出口门禁失败。近期出口 19/19 仅作补充。历史缺失生成器在最近正式运行中不足 21 个身份。按 12 月 26 日双次验证取交集的方式，下一轮独立试验预先固定两次早于首轮 Live 的正式运行，未使用候选结果。Windows 可用 `cargo run --locked --manifest-path rust/Cargo.toml -p cnodes-test-support -- freeze-verified --previous 20261228-1104 --anchor 20261228-1500` 复核。仅保留两轮 HTTPS 合格且出口已知的身份，按身份摘要排序取前 21 个，剥离测量字段。默认文件 `data/compare/exit-fixtures/20261228/pool.json` 的 SHA-256 为 `207080f9c272f699f010cc4e6158475a3deb6e7bfedcd444eb22edf27b6d12c4`。此样本测量稳定出口保留，不代表历史缺失出口恢复率。历史摘要继续可复核，空交集仍失败，禁止根据候选结果筛选或替换样本。

2026-12-13 的初版 21 份出口缺失样本在 12 月 19 日多次出现基线两轮交集为空。旧报告仍按原摘要复核，新试验使用预先冻结的 12 月 19 日样本。稳定基线为空仍判失败。

本次取 28 份正式扫描（截至本地运行 `20261219-1055`）及 8 份 P0 之前的隔离扫描（UTC 13:00 前）中曾经缺失出口的连接，与上述正式运行的握手成功列表取交集。恰好 21 个不同身份全部入选，包括当次仍缺失出口的 6 个。选取时不读取候选版本本轮的结果。去除测量字段后按连接身份摘要排序，冻结文件 SHA-256 为 `649632d92a91a75715688b98cc6f7f135f1e441d4422cb0ce2f44b200310668e`。

历史扫描齐全时，在仓库根目录用 `cargo run --locked --manifest-path rust/Cargo.toml -p cnodes-test-support -- freeze-exits --anchor 20261219-1055 --before-utc 20261219-130000` 离线复核。原始文件与来源清单保存在 Git 忽略的 `data/compare/exit-fixtures/20261219/`，包含私密连接信息，不上传。新机器缺少历史记录时，可从保留证据的 `missing1A/pool.json` 恢复同摘要的输入。

后续轮换须在新一轮实测前确定正式扫描和历史截止时间。脚本在符合条件的身份不足 21 个时拒绝生成，超过时按摘要顺序取前 21 个。使用 `--write` 仅能创建新目录。将新摘要和默认路径登记到验收脚本，同时保留旧摘要的复核能力。不得根据候选成败调整样本或在同一试验内交换节点。验收启动时将固定摘要写入 `baseline.json`，四轮都核对相同文件字节，不使用热缓存。
按 A、B、B、A 在四个独立目录 missing1A、missing2B、missing3B、missing4A 复查，
将这四条 scan 记录按顺序追加到上述 metrics.jsonl。必须使用相同的基线与候选程序。
验收校验样本文件摘要，要求基线两次均能识别的所有连接在候选版至少一次也能识别出口。
此门槛检查连接身份，不要求运营商分配的出口 IP 或地区恒定。缺少本机私有样本不能宣称此项通过。
既有时间和 HTTPS 门槛继续生效。线上自动维护不运行此测试，验收在推广候选版本前单独执行。

## 第二阶段离线验收 · 2026-12-14

[脱敏实测记录](benchmarks/20261214-offline.json)包含 12 次回放、11 个模拟场景、程序哈希和工作集峰值。基线为 f180d29，候选为 dbb8378。
两侧使用同一组 8 个合成节点、双内核、550 ms 固定响应延迟，不启用额外重试。交替顺序为 AB、BA、AB。

| 命令 | 基线中位数 | 候选中位数 | 耗时变化 | 5% 上限 |
| --- | ---: | ---: | ---: | --- |
| scan | 10.196 s | 10.346 s | +1.48% | 通过 |
| verify | 9.721 s | 9.722 s | +0.02% | 通过 |

Fast、Offline、Bench 的可移植测试各通过 181 项，排除三项依赖本机内核的测试及一项公网测试。
8 项 Python 规则通过。六内核故障模拟中的出口请求 90 次，HTTPS 请求 180 次。模拟中断后两次均恢复模拟控制器的原状态。
重算历史第 3、4、5 轮的稳定出口保留分别为 11/12、13/15、12/13，三轮全部拒收。
本次没有实网维护或发布，历史记录不代表新版本的实网结果，不能由此认定达到 420 秒或稳定出口门槛。

## Phase 1 & Phase 2 实网验收 · 2026-12-14

[脱敏实测记录](benchmarks/20261214-phase2-live.json)记录了 77 源、6,144 扫描预算与隔离 `--apply` 电脑复核下的实网对比，候选程序 SHA-256 为 `1abaf735a71185e1d57ecdeb2aa0fc03969a3b7aff7b32b468be5cf62001e48c`：

- **Phase 1（TCP 失败短路、`fetch` 短连接超时与客户端复用、`verify` LPT 排程、`--throughput` 并发微调）**：墙钟总耗时降至 **318.47 s**（`tcp_ms = 35.49 s`，死端口等待减半），6 项实网门禁首次全通过。
- **Phase 2（首轮握手双核分片、`exit` 800 ms 重试间隔与 LPT 排程）**：墙钟总耗时进一步降至 **304.94 s**（峰值内存 **508.64 MiB**，较改造前 347.1 ~ 381.1 s 下降 42.2 ~ 76.2 s）；扫描通过 **83** 条、HTTPS 通过 **60** 条（覆盖 **9** 个地区）。30 固定样本 ABBA 复测通过数 `A=[27, 26]` vs `B=[29, 29]`（耗时 `A=59.29/60.65 s` vs `B=40.58/35.56 s`），21 节点历史出口稳定保留 **12 / 12**，6 项门禁全部通过。

## Phase 3 实网验收 · 2026-12-14

[脱敏实测记录](benchmarks/20261214-phase3-live.json)记录了 77 源、6,144 扫描预算与隔离 `--apply` 电脑复核下的 Phase 3 定版实网对比，候选程序 SHA-256 为 `5c6960d6f973d887afbec9c10e1777713788ccfd7867ea36787f90f898f497d5`：

- **主要架构与稳定性改进**：Windows `WSAPoll` 非阻塞 TCP 探测（`max_inflight` 限制为 `256` 以兼顾高并发与完整召回率）、首轮握手双核交错均衡切分、扫描/验证共享 TUN 窗口与 6 核临时内核池零耗时复用（`0.00 s`），以及 `verify` 阶段 600 ms 传输重试退避与按 `server` 分波错峰排程。
- **实测结果**：墙钟总耗时降至 **252.94 s**（峰值内存 **465.90 MiB**，较 Phase 2 的 304.94 s 再降 **52.01 s / 17.1%**，较改造前 347.1 ~ 381.1 s 累计下降 **94.2 ~ 128.1 s**）。其中 TCP 开放 **1,358 / 4,835**（`tcp_ms = 45.67 s`），扫描耗时 **157.88 s**（通过 **73** 条、`handshake_ms = 36.24 s`、`exit_ms = 55.50 s`），验证耗时 **48.71 s**（HTTPS 通过 **52 / 57** 条，覆盖 **8** 个地区，传输重试 8 次恢复 3 次）。30 固定样本 ABBA 复测通过数 `A=[27, 27]` vs `B=[28, 29]`（耗时 `A=57.32/56.41 s` vs `B=39.86/32.70 s`），稳定节点保留 **26 / 26**；21 节点历史出口稳定保留 **11 / 11**，6 项实网门禁全部通过。

## 单内核路由 P1 实网验收 · 2026-12-19

[脱敏复测数据](benchmarks/20261219-direct-p1.json)保留各阶段耗时、程序哈希、复测分母及判定。P0 为优化前的单内核工作区版本。首次尝试中的旧基线 `f180d29` 在第四轮出现 UDP 绑定错误，该组排除。以下三轮以同一份正式版 1.1.0 副本作为各自 ABBA 的 A 端。每轮完整维护只运行 B 端，使用 77 源、6,144 配置预算、隔离发布及电脑复核。

| 指标 | P0 | P1 第一版 | P1 最终候选 |
| --- | ---: | ---: | ---: |
| 完整维护（秒） | 295.189 | 305.469 | 288.585 |
| 扫描（秒） | 170.370 | 168.082 | 151.735 |
| 验证（秒） | 76.333 | 83.955 | 89.901 |
| HTTPS 成功 / 入选 | 231/236 | 240/242 | 242/244 |
| 上次成功节点再次通过 | 158/238 | 164/238 | 159/238 |
| 各轮 ABBA 稳定节点保留 | 28/28 | 25/26 | 26/26 |
| 近期稳定出口两次均保留 | 15/18 | 14/15 | 16/17 |
| 未通过项 | 历史稳定出口分母为零 | 稳定节点少 1 个 | 历史稳定出口分母为零 |

源清单、初始基础池和历史验证文件一致，实时下载结果与网络状况不同。P0 与最终候选共同选中的 213 份配置各有 212 份通过，其中 211 份两版都通过。每版完整维护仅测一次，耗时差不能作为稳定加速承诺。每组 ABBA 只在组内冻结 30 个样本。

最终候选通过 5/6 项。固定历史 21 节点中，A 两轮各识别出一个不同的节点，无共同稳定样本。保留原门槛，近期出口组仅用于诊断。所有控制器状态检查已恢复，未推广候选。

## v1.1.0 实网验收 · 2026-12-19

[脱敏实测记录](benchmarks/20261219-v1.1.0-live.json)记录了 77 源、6,144 扫描预算与隔离 `--apply` 电脑复核下的 `v1.1.0` 定版实网对比（不含私有证据路径与节点信息）：

- **程序与依赖哈希（SHA-256）**：
  - 基线 A（冻结 `f180d29`）：`7db09bc29412cfad1a3ad73526ae0bb1810208215fd5110ab6a21536f0ac93fd`
  - 候选 B（`v1.1.0`）：`e90fa261a07818e51388652b79a858eb5810dd61787b945180e37788e0de2437`
  - Mihomo 内核：`ab30f18dbe4daa7923ce119287e6493c190a63eb18ca12ecbc00ab2549ae7a89`
  - `Country.mmdb`：`f604d54eb3d5a6fdab9747c0c62f0b489134b6d94df9e9eb20f1c5e2a537dbfa`
  - 固定历史出口样本：`926df984d8f140e27da12491979ecdd866306395fbea2c35b59355ba2c84592f`
- **并发扩展与冷启动优化**：辅助隔离核上限 `MAX_LANES` 由 6 扩展至 12（默认配置保持 6 不变），`--throughput` 启用 `scan.exit_workers=10`、`verify.workers=10` 并改为 `std::thread::scope` 并行冷启动辅助核（离线 `six-verify` `17.56 s → 13.78 s`、`six-scan` `39.56 s → 35.63 s`）。
- **实测指标**：墙钟总耗时 **388.913 s**（低于 420 s 门槛，余量 **31.09 s**），峰值内存 **657.08 MiB**；`fetch` **6.16 s**（成功 **61 / 77**、失败 **16**、**29,503,791 B**），`pool` **2.04 s**（新增 **22,978**、合并 **44,239**），`scan` **243.52 s**（原始候选 **25,065**、预算 **6,144**、TCP 开放 **1,296 / 4,850**、`tcp_ms = 48.62 s`、`core_ms = 2.35 s`、`handshake_ms = 66.91 s`、`refine_ms = 42.82 s`、`exit_ms = 81.97 s`，扫描通过 **284** 条、未知出口 **1** 条、`switch_failures = 0`、`init_failures = 0`），`verify` **111.48 s**（HTTPS 通过 **263 / 267** 条，覆盖 **8** 个已知地区 `CA/CH/DE/GB/NL/SE/SG/US`，传输重试 12 次恢复 8 次，`http_failures = 0`），`phone` **0.06 s**（**4** 条），`pc` **19.10 s**（**30** 条）。对比 12-14 Phase 3，本轮有效节点规模达 **3.9× ~ 4.7×**（扫描 `284` vs `73`、验证 `267` vs `57`），单节点 `exit` 耗时降至 `0.289 s`、`verify` 耗时降至 `0.417 s`。
- **ABBA 质量与历史出口复测**：30 份固定样本按 ABBA 复测通过数 `A=[24, 29]` vs `B=[29, 29]`（耗时 `A=34.08/30.28 s` vs `B=27.98/26.34 s`），稳定节点保留 **23 / 23**（`fixed_regions` 前两轮含 `CA/CH/DE/GB/HK/NL/SE/SG/US` 共 9 个地区、后两轮为 8 个地区，稳定地区无丢失）；21 节点历史出口样本检出 `[2, 2, 2, 2]`，稳定出口保留 **2 / 2**。
- **6 项门禁与恢复状态**：`baseline_nonempty=true`、`no_count_loss=true`、`stable_nodes_retained=true`、`stable_regions_retained=true`、`stable_exits_retained=true`、`under_420_seconds=true`、`accepted=true`、`controller_restored=true`。

## 并发与调度性能优化实网验收 · 2026-12-20

[脱敏实测记录](benchmarks/20261220-perf-live.json)记录了 77 源、6,144 扫描预算与隔离 `--apply` 电脑复核下的 `9cf31ca` 实网对比（不含私有证据路径与节点信息）：

- **程序与依赖哈希（SHA-256）**：
  - 基线 A（正式版 `v1.1.0` 副本）：`ead10ee53400050edf8e0f327bf2b02325c7bdd44c6beadfc2d07424fe29b14f`
  - 候选 B（`9cf31ca`）：`83bccf5ae25b7a58a464667904ca31b38be80ed243000511b2a96225b1cf0b00`
  - Mihomo 内核：`ab30f18dbe4daa7923ce119287e6493c190a63eb18ca12ecbc00ab2549ae7a89`
  - `Country.mmdb`：`f604d54eb3d5a6fdab9747c0c62f0b489134b6d94df9e9eb20f1c5e2a537dbfa`
  - 21 节点固定历史出口样本：`649632d92a91a75715688b98cc6f7f135f1e441d4422cb0ce2f44b200310668e`
  - 21 节点近期出口样本：`cdaa986b5c7767f4ab0437f4df3eec3e78965e6c4302e9f7ebc134b81104b6d3`
- **主要优化改动**：`verify` 将每节点多站点并发从 Rayon 改为 `std::thread::scope` 消除阻塞 I/O 调度退化并跨阶段复用 `DirectWorkerClient`；握手复测引入双核协同、LPT 最大堆与 `Condvar` 维持满额并发；TCP 探活改为纯 IPv4 零等待优先直发并按唯一域名去重解析。
- **实测指标**：墙钟总耗时 **193.057 s**（低于 420 s 门槛，余量 **226.94 s**），峰值内存 **303.65 MiB**；`fetch` **6.74 s**（成功 **59 / 77**、失败 **18**、**32,099,185 B**），`pool` **2.15 s**（新增 **24,796**、合并 **46,057**），`candidates` **0.81 s**，`scan` **125.63 s**（原始候选 **26,878**、预算 **6,144**、TCP 开放 **1,347 / 4,854**、`tcp_ms = 36.36 s`、`core_ms = 3.63 s`、`handshake_ms = 33.49 s`、`refine_ms = 36.56 s`、`overlapped_exits = 342`、`exit_drain_ms = 2.22 s`、`exit_ms = 15.53 s`，扫描通过 **348** 条、未知出口 **6** 条、`switch_failures = 0`、`init_failures = 0`），`verify` **36.24 s**（`https_ms = 36.22 s`、`request_thread_ms = 796.57 s`、单站点 p50/p90/p95/p99 `1324 / 2860 / 3883 / 5507 ms`，HTTPS 通过 **329 / 333** 条，覆盖 **10** 个已知地区 `CA/CH/DE/FI/FR/GB/NL/SE/SG/US`，首轮失败 8 条、重试 8 次恢复 4 条、`http_failures = 0`），`phone` **0.06 s**（**4** 条），`pc` **16.25 s**（**27** 条）。单次实网测试受实时网络状况波动影响，耗时对比不能直接视为稳定加速承诺。
- **ABBA 质量与出口复测**：30 份固定样本通过数 `A=[28, 28]` vs `B=[28, 27]`（耗时 `A=29.94/39.78 s` vs `B=25.32/24.84 s`），稳定节点保留 **28 / 28**（两轮共同 27/28，地区无变化，`q3B` 单轮少 1 条并缺席 `FI`）；21 节点历史出口样本检出 `[13, 13, 13, 14]`，稳定出口保留 **13 / 13**（两轮共同 13/13，未知率均 **0%**）；21 节点近期出口样本检出 `[20, 21, 21, 21]`，稳定出口保留 **20 / 20**（两轮共同 20/20，未知率均 **0%**）。
- **门禁与恢复状态**：6 项门禁通过 **5 / 6**（`baseline_nonempty=true`、`stable_nodes_retained=true`、`stable_regions_retained=true`、`stable_exits_retained=true`、`under_420_seconds=true`、`no_count_loss=false`，两轮合计 `55 vs 56`，`accepted=false`），`controller_restored=true`，本次归档留存，尚未推广候选。

## 发布前核对

手动运行 Release，留空标签以生成候选。下载同一批次的 cnodes.exe 和 build-manifest.json，在对应提交上执行已授权的 Live 验收。生成正式收据时须显式提供 `-Candidate`、`-CandidateHash`、`-BuildManifest` 和 `-LiveReceipt`。Live 会改变工作站 TUN，离线回归请使用 Offline。

收据使用实际输入的摘要和六项门禁结果，recent_replayed 标明是否进行了附加近期样本复测。将验收通过的收据按 `live-<commit>.json` 存入 release-receipts 分支。标签发布复用该收据指定的工作流产物，核对提交、运行编号、独立及压缩包内二进制哈希。Required checks 和发布均依赖安全与覆盖率检查。仅测试收据格式可运行 `pwsh -File rust/test-support/receipt.tests.ps1`。

## 产品化交付验收

1. 在仓库根运行 `cargo test --locked --workspace --manifest-path rust/Cargo.toml`、`python .github/check_product.py` 和 `./rust/test-support/receipt.tests.ps1`。Windows 另执行 `./rust/check.ps1 -Suite CI`。不要用有真实数据的目录演练。
2. 在目标提交手动触发 Release，tag 留空。记录同次运行的两个 build-manifest.json、SHA256SUMS.txt 和原始包。Windows 继续使用原始 EXE、对应清单和 Live 套件生成 live-<commit>.json。新清单及收据须含 archive_sha256。历史收据仅保留审计用途，历史标签可沿用当时流程，不可拿旧收据推广新包。
3. 在 Ubuntu 22.04 和 24.04 的普通账户分别下载并验证 Linux 归档，检查 glibc 符号、执行位、帮助与双语安装命令。两个平台都要独立计时，记录从资源就绪至只读计划的时间。用副本演练 v1 迁移、备份冲突和 v2 降级，核对配置、令牌与服务。检查 daemon 收到终止信号能正常清理。
4. 经授权后，在隔离 Linux 主机使用真实内核验证声明的功能和退出恢复。审核人用 Linux 清单中的 schema_version、commit、workflow_run_id、platform、candidate_sha256、archive_sha256 生成 linux-<commit>.json。附 gates 对象，四个布尔项 ubuntu_2204、ubuntu_2404、live_core、state_restored 必须各有实测依据，全部通过才将 accepted 置为 true。将两份脱敏收据放入受控 release-receipts 分支，严禁提交原始日志、配置或凭据。
5. 确认相同提交的必需 CI、候选和安全任务全部成功，再按发布权限审批标签。工作流只推广同一运行中的已测文件。若草稿回读失败，保留草稿供核查，不得手动绕过校验公开。修复后重新生成候选和收据。

## README 与演示回归

从仓库根目录执行。Windows 版本的构建产物以 `.exe` 结尾。

```sh
python -B .github/check_product.py
python -B .github/check_readmes.py --binary rust/target/debug/cnodes
python -B .github/check_readmes.py --render
```

前两项离线运行。第一项检查本地文档链接和两种归档，第二项对比中英文示例、日常命令与图结构，用临时配置核对 CLI 参数和只读计划。测试只运行脚本内的固定命令，不执行 Markdown 内容。

第三项需要 Chrome 和 Python Playwright（CI 使用 1.55.0）。从 npm 获取固定版本的 Mermaid，校验 SHA-512 后在禁止外部请求的页面渲染。检查 1366、614、390 像素宽度下的节点数量、边界和重叠。GitHub 的嵌入框与缩放工具栏需要在推送后另行目视检查。

在安装 Pillow 的 Windows 上，从仓库根执行 `python .github/render_demo.py rust/target/debug/cnodes.exe` 重新生成演示。脚本使用临时配置和合成的历史摘要。提交前逐帧检查，确保没有本机路径、凭据或真实运行数据。
