# 运维手册

[English](en/RUNBOOK.md)

## 日常节奏

免费节点寿命通常以天计：

- **每天**：`fetch → pool → scan → verify → build-phone`（或 `maintain`），确认手机端可用。
- **每 1–3 天**：verify 结果满意时 `build-pc --apply`（或 `maintain --apply`）替换电脑端。
- **每周**：核对 `status` 与计划任务的运行记录，检查 [运行目录和备份](#文件保留与清理)。

需要免手动执行时，用 `ops install` 把每日维护和订阅服务注册为计划任务（见
[无人值守](#无人值守)）；默认仍只更新手机端，只有安装时显式 `--apply` 才随维护下发电脑端。

## 完整维护

分步时，从 `fetch` 输出记下实际运行目录名称，填入 `$run`。为后续命令显式传入
`--run`，计划任务新建其他目录时，各阶段也会继续读写这批数据。某个阶段报错时，
先检查该运行的 `logs/` 再继续。

```powershell
.\cnodes.cmd fetch
$run = '<fetch 输出中的运行目录名称>'
.\cnodes.cmd pool --run $run
.\cnodes.cmd scan --run $run
.\cnodes.cmd verify --run $run
.\cnodes.cmd build-phone --run $run
.\cnodes.cmd build-pc --run $run
.\cnodes.cmd build-pc --run $run --apply    # 确认预览后下发
```

一键：

```powershell
.\cnodes.cmd maintain              # 手机产物更新；电脑端 dry-run
.\cnodes.cmd maintain --apply      # 连电脑端一起下发
```

`scan` 和 `verify` 需要 Clash 控制器可用。它们会临时关闭 TUN，然后恢复并核对原状态。
`build-pc --apply` 需要 Clash Verge 正在运行，且配置中的 `clash.runtime` 指向可读的现有
配置，以便下发失败时恢复。`scan`、`verify`、`build-pc`（含预览）、`maintain`、`resume` 与 `prune --apply` 共用跨进程维护锁。遇到「另一个 cnodes 进程正在维护 Clash」时，
等待当前命令结束再重试。

按国家扫描：先 `.\cnodes.cmd geo --run $run --country HK`，再
`.\cnodes.cmd scan --run $run --country HK`。

`maintain` 和普通 `scan` 默认采用 6,144 份连接配置的预算，每个端点最多补测 4 份
当前订阅以外的配置。当前订阅的有效候选优先保留。近期通过验证只提供排序参考，
新安排的候选仍完整握手。预算不足以覆盖所有端点时，最多预留剩余名额的五分之一，
用于测试已选端点的其他配置。其余候选按日期轮换，日志会报告本轮延后的数量。
补测某轮全部候选时可用 `scan --run $run --all`，按国家补测可叠加 `--country`。

出口探测默认最多用六个隔离的临时内核分担任务（最高可配 12 个，`--throughput` 使用 10 个），仅一个候选可用时沿用主内核。
需要降低内存占用时，在 `config/settings.yaml` 中设置 `scan.exit_workers: 1`。

常规 `verify` 按 `verify.require` 并发请求当前节点的站点，等全部返回后才切换节点。
用 `verify --run $run --diagnostics` 同时请求其他检查站点，合格门槛仍按 `verify.require`。

`fetch` / `maintain` 总是新建运行目录。默认按创建时间选取最近运行，即使该运行尚未
生成当前命令需要的中间文件。选用另一批数据时，用 `--run` 指定已有目录。

### 查看维护耗时

`maintain` 的 `summary.json` 保存每步的 `duration_ms`，以及扫描、送验和 HTTPS 合格的
节点数。比较两轮耗时时，同时核对候选数、TCP 缓存和通过握手的节点数。若已覆盖
`paths.data`，将示例中的 `data/` 替换为实际目录。

```powershell
$run = '<已有维护运行目录名称>'
$summary = Get-Content -LiteralPath "data/runs/$run/summary.json" -Raw | ConvertFrom-Json
$summary.stages | Select-Object name, status, @{Name='seconds'; Expression={ $_.duration_ms / 1000 }}
$summary.counts | Select-Object pool_union, scanned, verified, https_ok, phone_nodes
```

一键维护的细项计时在 `logs/maintain.log`，分步运行时分别查看 `logs/scan.log` 和
`logs/verify.log`。扫描日志中的解析和建连时间是各 TCP 工作线程的累计值。出口阶段记录
实际使用的内核数，扫描与验证都记录从关闭 TUN 到恢复核对的用时。
固定负载和真实网络的对比结果见 [性能验证](../rust/README.md#性能验证)。

### 候选源（含 proxypool 类项目）

`config/sources.txt` 里的一切都只是候选源：公开订阅、聚合项目、proxypool 的
预筛选产物都一样，最终能否下发只看本项目的 `scan` / `verify`（`_https_ok`）。
proxypool 类项目的入口、YAML/URI 并行拉取的方式、以及为什么 HTTP 代理 IP 池
（如 `jhao104/proxy_pool`）不能作为节点源，见 [SOURCES.md](SOURCES.md)。

下载前会按源清单顺序分配文件名。大小写冲突、名称清洗或截断后重名时，后续条目会
加上 `--2` 等可用后缀。`<run>/sources.index.json` 记录源清单有效条目的序号、原名称、
落盘文件名、字节数和失败原因，可和同一运行中的 `sources.txt` 对照。

每源默认最多下载 8 MiB 的 HTTP 响应体，最多写入 16 MiB 的订阅内容。gzip 流式解压；
超限、响应读取失败或 gzip 损坏时，暂存文件不会进入 `sources/`，其余源继续下载。

## 只更新手机端

```powershell
.\cnodes.cmd verify
.\cnodes.cmd build-phone
```

订阅、二维码、页面及 ZIP 全部生成后才切换活动版本，正在运行的新版 `serve` 会在下次
请求时读取新版本。生成失败时仍可刷新上一版订阅。手工查看文件时，用 `status` 或
`build-phone` 日志找到活动目录。`--out` 指定发布根目录，活动产物位于其
`.cnodes-generations/` 下。

旧版平铺目录会在首次成功发布前继续提供服务。完整的旧版本会保留在本机。如需腾出空间，
优先使用 [cnodes prune](#文件保留与清理) 安全清理过期版本（自动保留 `.cnodes-current` 指向的活动版本）。

### 匿名订阅自动安全升级

使用非回环地址提供局域网服务但未配置 `phone.token` 时，服务会在开始接收请求前完成安全迁移：

1. 先在实际服务目录（优先使用 `--dir`，否则使用 `paths.output`）下创建或复用 `.cnodes-token`；
2. 将原配置文件备份为同目录的 `<配置名>.pre-token.bak`，再把配置中的令牌改为 `auto`；
3. 复用已发布的订阅节点重建订阅页、二维码和 ZIP，原子切换活动版本；
4. 之后的匿名请求返回 `401`，必须携带 `/<token>/` 前缀访问。

重启或重复执行迁移不会更换令牌。仅绑定 `127.0.0.1` 等回环地址时允许保持匿名。如果本机日志未显示令牌（非交互终端默认脱敏），在本机终端交互运行 `.\cnodes.cmd serve` 查看新订阅地址，或在本地页面 `index.html` 中查看。升级期间不要同时运行旧版匿名服务。

## 下发与回滚

```powershell
.\cnodes.cmd build-pc --apply
```

依次：备份 → 写订阅与 profile → 热加载 → 全量延迟复核 → 剔除失败 → 再次热加载 →
GLOBAL 指向自动优选组。

预览写入该运行的 `pc-preview.yaml`。生成预览前也会恢复未完成的下发事务。检查
代码改动时，可以用 [Rust 测试](../rust/README.md#测试) 在临时目录验证预览和恢复。

**备份位置**：`paths.backup` 配置的目录；未配置（默认空）时为
`<paths.data>/backups/clash-verge-maint-<时间戳>/`。以 `--apply` 日志的
「已备份到 …」为准。目录内以 `0-backup`、`1-backup`、`2-backup` 保存订阅、
profile、runtime 的独立备份，`apply-journal.json` 记录每个备份对应的绝对目标；
同名文件不会再互相覆盖。

新建的 pending 清单含备份摘要。出现控制器、路径、摘要或 runtime 校验错误时，先核实原始配置与备份，不要直接改清单或删除 pending。旧版嵌套运行目录会被自动检查。若旧版备份位于运行树以外，请将原配置中的 `paths.backup` 指向包含事务子目录的备份根，再用原控制器恢复。

可选择自动或手动回滚。

1. **自动恢复**：用原配置重跑 `.\cnodes.cmd build-pc`（dry-run 也会触发恢复）或
   `.\cnodes.cmd maintain`。未完成的事务会先恢复三个文件及旧 runtime。新事务还会核对
   下发前控制器的 mode、TUN 和 GLOBAL。控制器恢复失败时清单保留 `pending`，下次继续重试。
2. 在 Clash Verge 里重新导入 / 切换配置（最直观）。
3. 按事务清单手工覆盖。目标路径见 `config/settings.yaml` 的 `clash.subscription` /
   `clash.profile` / `clash.runtime`：

```powershell
$bk = "<备份目录>"
$j = Get-Content (Join-Path $bk "apply-journal.json") -Raw | ConvertFrom-Json
foreach ($f in $j.files) {
  if ($f.existed) { Copy-Item $f.backup $f.target -Force }
  else { Remove-Item $f.target -ErrorAction SilentlyContinue }
}
```

手工恢复后重启 Clash Verge，再用原配置执行一次 `build-pc` 预览以完成清单中的恢复。

## 订阅 HTTP 服务

```powershell
.\cnodes.cmd serve
```

默认服务 `output/shadowrocket/`、监听 `0.0.0.0:phone.port`（默认 59192），启动后打印
Shadowrocket 订阅地址、通用 Clash 订阅地址（`/clash.yaml`，兼容别名 `/clash-meta.yaml`，带 `profile-update-interval: 24` 头）与二维码页。启用 `phone.token`（推荐通过 `cnodes init` 自动生成随机令牌，或设为 `auto` 自动持久化到 `.cnodes-token`）后，所有访问均须携带 `/<token>/` 路径前缀并通过恒定时间校验。

`phone.token` 与 `--token` 使用相同的规则。显式令牌允许 ASCII 字母、数字及 `-`、`_`、`.`、`~`，不能是单独的 `.` 或包含连续两个点。空值关闭鉴权。`auto` 表示在实际服务目录中生成或读取 `.cnodes-token`，请勿使用它作为固定口令。

除匿名令牌迁移外，独立运行 `serve` 不会改写已有二维码。若通过 `--port` 或 `--token` 覆盖配置，请确保已有链接仍与监听参数一致。`status` 仍按配置文件中的路径、端口和令牌检查。

完整订阅链接只在交互式终端显示。重定向输出、守护状态快照和日志不保存完整令牌。若旧版日志曾被共享，请更换令牌、重新生成订阅并重启服务。

如果服务仍是升级前启动的旧进程，升级后重启该服务一次即可使用活动版本机制。

端口被占用时先停旧进程（原终端 Ctrl-C 或任务管理器）。检查端口（以 `phone.port` 为准）：

```powershell
netstat -ano | findstr 59192    # 端口以 phone.port 为准
```

### 旁路检查与回退

- 物理网卡旁路会检查候选域名的 IPv4 解析。检测到默认 Fake-IP 网段 `198.18.0.0/15` 时，`interface` 直接中止，`auto` 记录原状态、临时关闭 TUN 并重新解析。若仍返回 Fake-IP，本轮中止并恢复 TUN。
- 启用 TUN 时，进程旁路要求规则模式。请把 CLI 与 `cnodes-mihomo` 的 `PROCESS-NAME` 或完整 `PROCESS-PATH` 直连规则放在其他可能分流的规则前。无法确认顺序时，`process` 中止，`auto` 可回退到临时关闭 TUN。
- 需要保持 TUN 开启时，请显式使用 `--bypass interface` 或 `--bypass process`。

## 无人值守

### 跨平台守护模式（推荐，Windows / macOS / Linux 通用）

单进程内并发运行 HTTP 订阅服务与定时维护调度器，免手动分别维护进程；按轮次细粒度获取维护互斥锁，空闲等待期间允许手工执行 `cnodes` 命令：

```powershell
.\cnodes.cmd daemon --interval-hours 6 --apply --bypass auto --run-on-start
.\cnodes.cmd daemon --daily-at 03:17 --apply
```

常用参数：`--interval-hours`（默认 `6` 小时，与 `--daily-at` 互斥）、`--daily-at HH:MM`、`--run-on-start`、`--no-initial-run`、`--apply`、`--throughput`、`--bypass`、`--max-runs`。守护日志写入 `data/ops/daemon.log`（超过 5 MiB 自动轮转为 `daemon.log.1`），运行状态快照写入 `data/ops/daemon-status.json`。

守护模式下，`--dir`、`--token` 与实际监听端口同时用于 HTTP 服务和后续维护发布。相对目录按启动时的工作目录解析。`--bind` 只控制监听地址，订阅主机仍由 `phone.host` 决定。覆盖参数不改写配置文件。续跑时仍须使用与原运行一致的有效配置，自动令牌从已有文件读取，变更令牌后旧检查点将无法通过校验。已有二维码需要等下一次成功发布才会更新。使用 `--run-on-start` 可立即启动维护。

收到 `Ctrl-C`、Unix `SIGTERM`/`SIGHUP` 或 Windows 控制台关闭/关机事件后，守护进程停止调度并进入优雅收尾：订阅源下载与解压会在源与数据块间尽快取消（单次在途阻塞读仍受 `fetch.timeout` 约束），程序在切换阶段、旁路探测、发布手机订阅和下发电脑配置前均检查停机信号，已开始的下发事务会完成或回滚。正常处理停机信号时退出码为 130。

### Windows 计划任务

菜单 [4] 调用 `cnodes ops restart-serve`，需要配套版本的程序。维护进行中会拒绝重启。操作会检查当前配置的前缀、工作目录、启动命令及脚本内容，只重启匹配的服务任务。重启后核对 HTTP 内容，缺少已发布订阅时无法确认成功。未安装且没有遗留脚本时改为前台运行，按 Ctrl+C 停止。

安装或卸载前会先检查两项任务并导出已有定义。同名任务归属不符、脚本被手动更改或只剩脚本时会停止操作。请使用安装时相同的配置路径。如需更换前缀，先用原配置卸载。注册或注销失败时尝试恢复本次已修改的任务与脚本，若报告回滚异常，请核对任务计划程序和脚本后再重试。

安装计划任务（会修改当前用户的 Windows 任务计划，不需要管理员权限）：

```powershell
.\cnodes.cmd ops install --daily-at 03:17                        # 每日维护只更新手机端
.\cnodes.cmd ops install --apply --daily-at 03:17                # 同时下发电脑端
.\cnodes.cmd ops install --apply --daily-at 09:00 --every-hours 3 --throughput --bypass auto --min-interval-mins 60 # 高并发 + 自动旁路 + 防抖跳过
.\cnodes.cmd ops status
```

安装后立即启动一次订阅服务；每日维护只在设定时间触发，不会在安装时跑长任务。
任务名由 `ops.task_prefix`（默认 `cnodes`）派生：

| 任务 | 触发 | 行为 |
| --- | --- | --- |
| `<prefix>-maintain` | 每日 `--daily-at`（可叠加 `--every-hours 1–23` 在当天重复） | `cnodes maintain`（安装时带 `--apply` 则加 `--apply`）；错过时间尽快补跑，失败最多重启 3 次 |
| `<prefix>-serve` | 用户登录时 | `cnodes serve`；安装后立即启动，失败最多重启 10 次 |

两个任务都以当前用户身份、交互式登录方式运行：**用户未登录或机器睡眠时不执行**。
维护最长运行 6 小时；服务无执行时限。生成脚本与日志在 `data/ops/`
（`cnodes-silent.vbs`、`maintain-task.log`、`serve-task.log`，每次启动前超过 5 MB 自动截断）。
任务默认通过 `wscript.exe` 调用 `cnodes-silent.vbs` 无窗口静默启动（兼容旧版 `cmd.exe` 任务）。任务固化
仓库根与显式 `--config`；移动仓库后需重新执行 `ops install`。

`maintain` 创建运行目录后会在正常完成或报错退出时更新 `<run>/summary.json`，
阶段报错时记录 `failed_stage`。直连会话准备失败标为 `direct_prepare`，验证结束后的恢复失败标为 `direct_restore`，检查点写入失败标为 `checkpoint`。
`status` 会显示最近维护、失败阶段、电脑下发状态与健康告警；`status --check` 在
以下任一情况返回非零，可直接接到外部监控：

- 没有成功摘要，最近成功摘要完成时间无法解析，或已超过 `ops.max_age_hours`（默认 30）。
- 最近的维护摘要记录失败，或从近期运行向后查找最近成功维护时读到损坏的摘要。
- 最近成功维护之后有一轮写了 `logs/maintain.log`，但缺少完成摘要。该轮可能在执行或已中断。
- 手机端口没有监听，活动订阅缺失、无效或与 HTTP 返回内容不一致。
- 控制器访问失败，或电脑订阅无法读取、解析。

退出码 7 表示维护锁冲突，9 表示下发已失败且回滚完成，10 表示恢复失败或退役检查未通过，11 表示健康异常。一般执行错误为 1。JSON 模式只在标准输出写一个对象，诊断日志走标准错误。

`status --json` 中的 `alerts` 是告警数量，`reasons` 返回故障类别，依次检查维护或端口、手机 HTTP（同时校验 `shadowrocket-sub.txt` 与非空 `clash.yaml`）、控制器、电脑订阅；`daemon` 返回脱敏后的守护状态快照（含 `alive` 存活判定，无快照时为 `null`）。仅端口监听不足以确认发布成功。

卸载（只删除本工具创建的两个任务与生成的 `data/ops/*.cmd`，不动其他任务和进程）：

```powershell
.\cnodes.cmd ops uninstall
```

## 常见故障

### TUN 没有恢复

用 `status` 查看 `tun`。关闭 TUN 前，程序会把原状态记在
`<paths.data>/tun-recovery.json`。收到 Ctrl-C 时会尝试恢复。若控制器暂时拒绝恢复，
或进程被强制终止，记录会保留。让 Clash 控制器恢复可用后，用原配置执行
`build-pc` 预览即可重试。控制器确认恢复原状态后才会清除记录。

`scan` / `verify` 收到 Ctrl-C 时也会关闭该轮启动的临时内核。中断后先用 `status`
核对 TUN，再按 `temp_core.port` / `temp_core.mixed_port` 检查主内核端口。
第二个出口内核使用独立的临时端口，启动日志在该轮的 `logs/temp-core-exit-<序号>.log`。

### 临时内核端口被占用

启动日志出现「临时内核控制器端口 / mixed 端口已被占用」时，本次不会启动内核，也
不会清理任何外部进程。先确认占用者：

```powershell
netstat -ano | findstr "9099 7893"
```

关闭自己遗留的实例，或修改 `settings.yaml` 的 `temp_core.port` / `temp_core.mixed_port`。
如果日志显示「辅助内核初始化失败」或「出口并发内核切换失败」，主内核会继续处理
剩余节点。辅助内核的配置校验错误会随回退原因写入扫描日志，启动后的输出见
`logs/temp-core-exit-<序号>.log`。

### 控制器 401 / 不可达

- 401：`config/settings.yaml` 的 `clash.secret` 与 Clash Verge 的外部控制器密钥不一致。
- 不可达：确认 Clash Verge 已启动，且其外部控制器地址与 `clash.controller` 一致。

### 二维码页打不开 / 手机导入失败

1. `status` 看端口是否监听、订阅 URL 里的 IP 是否为当前局域网 IP。已安装计划任务时，
   `ops status` 的服务状态为 `Ready` 表示任务已注册，需启动后再检查端口。

   ```powershell
   .\cnodes.cmd ops restart-serve
   .\cnodes.cmd status --check
   curl.exe --noproxy "*" --fail --max-time 5 --head http://127.0.0.1:59192/shadowrocket-sub.txt
   ```

   按当前配置替换端口。HEAD 应返回 HTTP 200。任务启动失败时，查看
   `data/ops/serve-task.log` 和 `ops status` 的最近退出结果。
2. 手机与电脑是否同一 Wi-Fi；Windows 防火墙是否放行 `cnodes.exe`。
3. 电脑 IP 是否变化。本项目在路由器上把电脑 MAC 绑定到固定 IP；换路由器 / 网卡后
   需重新绑定，或把 `phone.host` 改成固定 IP。
4. 重新生成产物：`.\cnodes.cmd build-phone`，再扫新二维码。

### 电脑端大量节点失败

1. 用 `status` 看 `mode`、`tun` 和 `GLOBAL` 指向。`--apply` 后，控制器应为
   `mode=global`，配置中的 `clash.runtime` 文件应写有 `find-process-mode: off`。
2. 免费节点集体失效是常态，重跑 `scan → verify → build-pc --apply`。
3. 若只剩底座可用，说明当天直连质量差；手机端仍可用其中的
   vless / vmess / trojan / ss / hysteria2 底座节点（tuic 不进手机端）。

### 内核拒绝某节点

`scan` / `verify` 打印「内核剔除 N 条」，`build-pc` 打印「剔除内核拒绝节点 <名称>」、
「内核校验再剔除 N 条」与「剔除失效」。这是正常兜底；若某类节点被大量拒绝，检查
`sanitize.rs` 是否缺少该协议的字段规则。

## 文件保留与清理

可使用 `cnodes prune` 安全预览和清理过期运行目录、手机端旧版本与已完结（`committed`/`restored`）的电脑备份（默认 dry-run，不删除任何文件）：

```powershell
.\cnodes.cmd prune
.\cnodes.cmd prune --apply --keep-runs 20 --keep-generations 5 --keep-backups 20 --min-age-mins 10
```

清理逻辑全程不跟随符号链接及 Windows 重解析点（含 NTFS Junction），并始终保留：活动手机版本（`.cnodes-current`）、最近一次正式成功维护（忽略 `preview` 运行）、状态为 `running` 或摘要损坏的运行、正在运行或近期更新的手动分步阶段（`stage-*.json` / `logs/maintain.log`）、未过期或损坏的 `checkpoint.json`、`pending`/异常备份事务（含旧版嵌套运行目录中的备份），以及最近 `--min-age-mins` 分钟内修改过的目录。

运行目录主要占用来自下载源与 `pool.json`，规模随成功下载数和候选量变化。也可先按
创建时间列出目录，自定义名称也适用。

```powershell
Get-ChildItem -LiteralPath data\runs -Directory |
    Sort-Object CreationTime -Descending |
    Select-Object Name, CreationTime
```

| 路径 | 处理方式 |
| --- | --- |
| `rust/target/debug/`、`rust/target/release/` 下的 Cargo 构建中间产物 | Cargo 会重建。停止构建后可清理 |
| `rust/target/release/cnodes.exe` | `cnodes.cmd` 优先使用的运行程序 |
| 指定给 `build-phone --out` 的临时验证目录 | 核对结果后可清理，手机当前发布位置由 `paths.output` 指定 |
| `data/runs/` | 保留正在执行的运行、最近一次成功维护及其摘要，还有复盘或回滚所需的目录 |
| `paths.backup`、`<paths.data>/backups/` 或旧版运行目录下的 `backup/` | 保留仍需回滚的备份，所有 `state: pending` 的事务保留到恢复完成 |
| `<paths.data>/tun-recovery.json` | TUN 恢复成功后由程序清除 |
| `config/settings.yaml`、`data/pools/base.json`、`coretest/Country.mmdb`、`data/ops/` | 本机配置、历史基线、内核数据、已注册任务的脚本与日志 |
| `data/compare/`、`docs/reports/` | 基准对比和历史归档。清点其中可重建的构建缓存时，保留输入、结果、源码及复现脚本 |

维护命令的控制台日志可归入对应运行的 `logs/`。与该轮已有日志完全一致的副本可以清理。
服务日志可归入 `data/ops/`，临时验证记录可归入 `data/compare/`。
清理构建产物后，用 `.\cnodes.cmd status --check` 核对命令入口和维护健康状态。

手机端旧发布版本的清理见 [只更新手机端](#只更新手机端)。

## 配置键

`config/settings.yaml` 深合并内置默认值；相对路径相对仓库根。

| 键 | 默认 | 说明 |
| --- | --- | --- |
| `paths.data` / `paths.output` / `paths.coretest` | `data` / `output/shadowrocket` / `coretest` | 运行目录、产物目录、临时内核工作目录 |
| `paths.backup` | 空 | 备份根目录；空时使用 `<paths.data>/backups/` |
| `clash.exe` | `C:\Program Files\Clash Verge\verge-mihomo.exe` | mihomo 可执行文件（`-t` 校验与临时内核都用它） |
| `clash.controller` / `clash.secret` | `http://127.0.0.1:9097` / 空 | 控制器地址与密钥 |
| `clash.subscription` / `clash.profile` / `clash.runtime` | 空 | 线上订阅、profile、runtime 路径 |
| `clash.test_url` | `https://www.gstatic.com/generate_204` | 分组健康检查与 `--apply` 复核 URL |
| `clash.tun` | `true` | `--apply` 时写入 runtime 的 `tun.enable`（会覆盖当前开关） |
| `temp_core.switch_wait_ms` | `300` | GLOBAL 切组后等待 1–300 ms（向后兼容缺省键，默认 300）。低于 300 时先读回同一内核的 GLOBAL，未确认不发送代理请求。短等待仅经过模拟测试，**未完成真实 mihomo 数据面归属验证前请保持默认值 300** |
| `temp_core.port` / `temp_core.mixed_port` / `temp_core.secret` | `9099` / `7893` / 空 | 主临时内核的控制器端口、代理端口和密钥（留空或 `auto` 时每次启动生成 32 位随机一次性密钥） |
| `geo.online_fallback` | `false` | 缺少离线 `Country.mmdb` 时是否允许回退明文 `ip-api.com` 在线查询 |
| `network.proxy` / `network.fetch_proxy_first` | `http://127.0.0.1:7897` / `true` | 下载代理与失败回退直连 |
| `temp_core.routing_mode` | `auto` | 临时内核路由模式：`auto`（默认，优先单核 `IN-USER` 直连路由，不支持时自动回退）/`direct`/`global` |
| `network.control_target` / `network.control_min_ms` | `1.2.3.4:443` / `1500` | 控制探测目标与阈值 |
| `network.bypass_mode` / `network.bind_interface` / `network.bind_ip` | `disable_tun` / 空 / 空 | 免关 TUN 旁路测速策略（`disable_tun`/`auto`/`interface`/`process`）与物理网卡名/绑定 IPv4 |
| `fetch.backoff` | `false` | 连续失败源临时退避 |
| `fetch.outage_guard` | `false` | 两批独立主机均发生代理和直连连接失败时提前结束 |
| `fetch.outage_retries` / `fetch.outage_retry_delay_secs` | `0` / `30` | 全网断连时自动退避重试次数（0–10）与等待秒数（1–600）；可中断休眠，`sources check` 与 `maintain --mode full` 会禁用 |
| `fetch.total_timeout_ms` | `0` | 单源共享的两条网络路径时间预算，0 表示仅使用逐路径超时，上限 86400000 毫秒 |
| `scan.quality_budget` | `false` | 实验性抽样，在预算不足时优先考虑近期有 HTTPS 合格记录的源 |
| `verify.workers` | `6` | `global` 回退模式下的验证内核上限，1 到 12（`--throughput` 使用 10） |
| `verify.concurrency` | `16` | 直连路由模式下的验证并发节点数，1 到 48（`--throughput` 使用 24） |
| `verify.retry_transport` | `true` | 必需站点仅出现传输故障时整组复试，单核路由下可额外复核一次单站传输故障 |
| `pc.recheck_workers` | `4` | 下发复核并发数，1 到 16 |
| `fetch.workers` / `fetch.timeout` | `6` / `15` | 源下载并发与超时（秒，允许正小数） |
| `fetch.max_download_bytes` / `fetch.max_decoded_bytes` | `8388608` / `16777216` | 每源 HTTP 响应体和解码后内容的上限，单位为字节，须为正整数 |
| `scan.max_profiles` / `scan.max_profiles_per_endpoint` | `6144` / `4` | 普通扫描总预算与每端点额外配置预算。有效的当前订阅候选始终保留。各项为 `0` 时对应预算不限，`--all` 同时跳过两项 |
| `scan.tcp_workers` / `scan.tcp_timeout` | `200` / `2.2` | TCP 探测并发与超时 |
| `scan.handshake_workers` / `scan.refine_workers` | `80` / `24` | 握手与复测并发 |
| `scan.retry_exit` | `true` | 复查未知出口，使用新连接，不覆盖已成功的结果 |
| `scan.exit_workers` | `6` | `global` 回退模式下的出口探测并行内核上限，1 到 12（`--throughput` 使用 10），辅助内核失败时退回可用内核 |
| `scan.exit_concurrency` | `24` | 直连路由模式下的出口探测并发数，1 到 64（`--throughput` 使用 32） |
| `scan.delay_timeout` / `scan.refine_rounds` | `6000` / `2` | 单轮延迟超时与复测轮数 |
| `verify.max_ms` / `verify.top_extra` | `4000` / `14` | `max_ms` 是地区样本延迟上限；`top_extra` 额外抽样数（UDP 与最快补充不受 `max_ms` 限制） |
| `verify.require` | `{gstatic: 204, google: 204, cf: 200}` | 常规请求列表和判定门槛。可加入 github。未知站点和非法状态码直接报错 |
| `pc.max_bases` / `pc.base_max_ms` / `pc.keep_base_max_ms` | `4` / `3500` / `800` | 底座数量、新增阈值、旧底座保留阈值 |
| `pc.direct_max_ms` / `pc.direct_per_region` / `pc.regions` | `4000` / `3` / `US,JP,HK,NL,RO,DE` | 新增直连阈值、数量、地区 |
| `pc.group_regions` | `US,JP,HK` | 地区自动组（整体替换；空列表回退默认） |
| `pc.group_main` / `pc.group_auto` / `pc.group_base` | `🚀 精选节点` / `⚡ 自动优选` / `🧱 链路底座` | 分组名 |
| `phone.port` / `phone.host` / `phone.token` / `phone.max_per_region` | `59192` / `auto` / `auto` / `2` | 订阅服务端口、访问令牌（空不鉴权；`auto` 自动生成并持久化 `.cnodes-token`）与配额 |
| `phone.regions` / `phone.extra_regions` | `HK,US,JP` / `SG,NL,DE,GB,CH,CA,FR,SE,FI` | 主地区与补充地区（extra 复用 `max_per_region`） |
| `phone.title` | `Shadowrocket 节点二维码` | 手机页标题 |
| `ops.max_age_hours` / `ops.task_prefix` | `30` / `cnodes` | 成功维护过期阈值（小时）；计划任务名前缀（仅字母、数字、`-`、`_`、`.`） |
| `ops.auto_prune` / `ops.keep_runs` / `ops.keep_generations` / `ops.keep_backups` | `false` / `20` / `5` / `20` | 正式维护全部成功后是否自动执行安全 `prune` 及三类保留上限（清理失败不改变维护成功状态） |

改完跑一次 `.\cnodes.cmd build-pc`（dry-run）确认配置仍能通过 `-t`。

## 从零重建

1. 安装 Rust 1.89+ 与 Clash Verge，按 [README](../README.md#快速开始) 构建。
2. 运行 `.\cnodes.cmd init` 自动探测本机 Clash 目录、控制器密钥、复制 `coretest/Country.mmdb`、生成随机 `phone.token` 与种子订阅（也可手动复制 `config/settings.example.yaml` 为 `config/settings.yaml` 并按需修改）。
3. `.\cnodes.cmd status` 应能看到订阅、控制器、手机端三块信息。
4. `.\cnodes.cmd fetch` 开始第一次抓取。

## 维护检查清单

- [ ] `status` 三块都正常（订阅可读、控制器可达、端口监听）
- [ ] `status --check` 退出码为 0（无人值守场景）
- [ ] 最新一次已结束的 `maintain` 有 `summary.json`，结果与 `logs/maintain.log` 一致
- [ ] 若已安装计划任务，订阅服务在运行，每日维护任务有下一次触发时间，最近结果符合预期
- [ ] `verify` 通过数 ≥ 本次 `build-phone` 实际生成条数（默认配置上限 8）
- [ ] `build-phone` 输出的节点均来自 `verified.json` 的 `_https_ok`
- [ ] `build-pc` 预览的节点数与分组符合预期
- [ ] `--apply` 后 `status` 显示 `GLOBAL` 指向自动优选组、`mode=global`，
      线上 runtime 配置含 `find-process-mode: off`
- [ ] 日志「已备份到」的目录存在且包含三个文件

## 维护模式和续跑

| 操作 | 影响 |
| --- | --- |
| `maintain --mode daily` | 默认。使用配置中的扫描预算，发布手机订阅，电脑只生成预览 |
| `maintain --mode quick` | 设置 1024 的预算上限，保留订阅优先规则。仅适合临时补测 |
| `maintain --mode full` | 不退避下载源，全池扫描，仍按原规则抽样验证 |
| `maintain --mode custom --config <文件>` | 使用指定配置，扫描选择规则与 daily 一致 |
| `maintain --preview` | 手机版本写入运行目录下的 phone-preview，电脑生成预览。与 --apply 互斥 |
| `resume --run <目录名>` | 复用最近一小时内的候选池或扫描结果。原命令含 --apply 时须重复指定 |
| `sources status` / `sources report` | 显示近期失败源或所有有历史的源，按源文件名汇总最近 20 个运行目录 |
| `sources check` | 忽略退避，重新下载所有默认源，创建新的运行目录。后续分步命令请留意 --run |

所有维护和续跑会先尝试恢复 TUN 和历史下发事务，预览也一样。执行扫描或验证时仍会短暂改变 TUN。
维护过程中 summary.json 原子更新。预览记录不会刷新日常健康状态。
手动命令在原目录独立写入 stage-命令名.json，同一命令再次执行会替换上次记录。
成功扫描和验证的子阶段计时分别保存在 scan-metrics.json 和 verify-metrics.json。

在候选池、扫描结束后写入 checkpoint.json。续跑需要同一程序、配置、源清单、候选文件和本机依赖。
菜单空回车仅刷新。[5] 续跑原本带 `--apply` 的任务，[8] 续跑手机更新或预览。两者均选择最近运行，若需指定旧运行，请使用 `resume --run <名称>` 并与原任务保持相同的下发选项。

本地指纹用于检测意外变动，只应使用可信运行目录。续跑总会重新验证 HTTPS，手机版本可能再次发布。
超过一小时、输入已变化、无检查点或已进入电脑正式下发时重新执行 maintain。
旧运行目录只支持原有的分步操作。请勿在同一运行目录内并行手动改写数据。

fetch.backoff 默认关闭。启用时，连续 3 次失败的源退避 1 小时，继续失败按倍数增长至最多 16 小时。
若所有源都会被跳过，则改为全量尝试。历史 HTTPS 贡献按 _src 计数，去重后只归属于留下的来源。
历史统计不改变验证门槛。

### 下载与节点质量诊断

下载按最近一次有成功结果的索引排程（最多回查 20 个目录）。历史耗时按整秒分档，慢源先下载，同档内大文件优先，结果仍按清单原序落盘。至少 3 行全部报代理与直连连接失败时，这批记录不会增加单源退避次数。失败摘要中的 `fetched_fail` 只统计实际失败，`fetch_skipped` 包含退避和提前停止未尝试的数量。旧摘要保持原样，可用 `metrics` 的 `fetch_attempted`、`fetch_errors` 核对原始索引。

启用 `fetch.outage_guard` 后，至少需要 6 个有成功历史且主机名不同的源，以及超过 max(并发数, 3) + 3 个待下载源。首批全部双路径连接失败时等待 150 毫秒，再检查另外 3 个主机。两批都符合才停止，任一成功、HTTP 响应、超时或内容错误都继续。多主机仍可能共享上游，疑似故障有误判风险。首批结束前的等待还可能增加正常下载耗时。`sources check` 和 `maintain --mode full` 会关闭退避、提前停止和共享时间预算。

TCP 首次连接仍使用 `scan.tcp_timeout`。第二次只用来改善最佳时间，其上限取原超时和 max(500 毫秒, 首次耗时 + 100 毫秒) 中的较小值。近期合格且曾有较慢 TCP 记录的端点优先排队。缓存范围、失败复试和 HTTPS 判定保持原规则。

开启 `scan.quality_budget` 时，保留当前订阅与近期成功优先级，在端点数量超过剩余预算时，最多用剩余名额的五分之一按来源权重平滑加权抽样（仅纳入近期 16 个目录 48 小时内至少 2 次 HTTPS 合格且通过率 ≥ 50% 的来源，排除偶发 1 次成功的弱源；权重为 `passed × (passed / tested)`，小源抽空后名额自动回流）。新源仍参与原有轮换。`--all` 不受此策略影响。用相同输入比较后再决定是否启用。

`scan.retention` 以最近 16 个目录中最近一次有验证记录的成功非预览维护为参照。计数按完整连接身份匹配，只记录聚合值。候选中缺失包含源变化、筛选、清洗等因素。使用 `compare` 比较对应两轮时，`quality.before_verify` 会细分预算、TCP、内核和握手损失。旧记录只提供可从扫描与验证文件确认的汇总。缺失结果不计为 HTTPS 失败。

独立 `build-phone` 也获取维护锁，不触发 TUN 恢复。手机产物在 `staging-*` 下构建，提交后改名为 `generation-*` 再原子更新活动指针。`prune --apply` 忽略暂存目录，在删除旧版本前重新核对活动目录。

`status --check`、`status --json --check` 和 `status --verbose --check` 使用相同判定。每次命令只进行一轮健康探测。
doctor 只读检查配置路径、端口、控制器、恢复事务及手机订阅。详细历史用 history --last 5。

## 高并发维护

`maintain --throughput` 仅在本次维护调整下列高并发调度项。默认仍使用本机配置。原运行的检查点会保存此选项，续跑时自动恢复。

| 配置 | 高并发模式 |
| --- | ---: |
| fetch.workers | 24 |
| scan.tcp_workers | 384 |
| scan.handshake_workers | 128 |
| scan.refine_workers | 48 |
| scan.exit_workers | 10 |
| scan.exit_concurrency | 32 |
| verify.workers | 10 |
| verify.concurrency | 32 |
| pc.recheck_workers | 16 |

使用 `maintain --throughput --preview` 可预览。正常维护会发布手机订阅，另加 `--apply` 才会正式下发电脑。
Windows 的 TCP 在途上限取配置和 384 中的较小值，低并发配置同样生效。握手并发按两个实例的合计值控制。样本不少于 400 且并发允许时，双实例平分预算，单实例最多分到 96 个名额。辅助实例启动失败时回到单实例配置。扫描指标的 `*_workers_configured` 表示配置值，`tcp_workers` 和 `handshake_workers` 表示有效额度，`handshake_peak` 是实测最忙时同时进行的首轮握手任务数。

以上并发数覆盖对应本机值，不改变扫描预算、站点规则、探测超时或复核轮数。已有自定义并发限制的机器应先评估内存与带宽。
多个辅助内核会并行冷启动。单个槽位失败只退役该实例，其余槽位按各自的原始编号接单。下个阶段按存活状态和连接配置检查复用条件，再补齐缺口。
首轮握手和复测共用同一批线程。空闲线程可以提前复测，复测还受 `scan.refine_workers` 的单独上限约束。扫描指标中的 `refine_ms` 表示首轮全部结束后剩余的时间，`overlapped_refinements` 统计提前启动的复测数。

## 完整维护验收

常规日常模式保留 6144 份扫描预算。默认 `temp_core.routing_mode: auto` 下，`scan/exit` 与 `verify` 走单核 `IN-USER` 直连路由（并发数分别由 `scan.exit_concurrency` 默认 24 / `--throughput` 32 与 `verify.concurrency` 默认 16 / `--throughput` 32 控制），`maintain` 中 `verify` 直接复用 `scan` 的主核及缓存客户端。需要回退传统多核切 `GLOBAL` 模式时设置 `temp_core.routing_mode: global`，由 `scan.exit_workers` 和 `verify.workers` 分别限制并行内核数，范围为 1 到 12（默认 6，`--throughput` 使用 10）。
在 `global` 模式下，单节点只启动一个内核。其余按每五份配置一个内核向上取整，至少两个，再受配置上限约束。
每个内核独立切换 GLOBAL，同一轮的全部站点请求完成后才能切换。重试有 600 ms 退避。直连路由下只要队列中仍有未测节点（`min_fresh = 1`），重试即异步延后调度；多核（`lanes > 1`）仍要求队列中至少有一批新任务才延后，届时重新切换 GLOBAL 并新建代理连接；单核与尾部任务在原实例上等待。
只有必需站点的失败全部属于传输错误时才整组重试。单核路由下，若重试后恰好一个必需站点仍有传输错误，且另有至少两个必需站点状态码正确，等待 600 ms 后再做最后一次整组检查。每次都以最后一轮的完整结果为准。非预期 HTTP 状态码不会触发重试。设置 `verify.retry_transport: false` 会关闭两种重试。
最近 48 小时验证通过的优先配置在首轮握手失败时有一次重试。出口探测首轮结束后，仅对尚未确认出口的连接复核一次：直连路由最多 16 路并发（集中失败时 8 路），多核 `global` 模式最多 4 个内核并发（集中失败时 2 个）。若首次至少 3 个出口缺失且占该批次三分之一或更多，等待 2 秒并降到集中失败并发，仍失败的连接再等待 2 秒复查一次，随后停止。每项都必须实测，历史结果不会代替验证。
新增内核会增加内存消耗，内存受限时可把两个上限调回 2。

发布候选版本之前运行[实网验收](TESTING.md#实网验收)。日常实际维护不足七分钟和固定输入质量一致性必须同时通过。

## 指标和检查点版本

metrics 按创建时间倒序返回数组，指定 --run 时只返回一条。compare 需要两个运行都有 verified.json。
维护结束会原子写出 metrics.json，失败时也会尝试记录。旧目录只读兼容，缺失指标不参与统计。
比较以完整连接配置为身份，去除显示名和元数据，统一主机名大小写、端口、UUID 和默认 TCP。
retention_on_common 只统计两侧都送验的基线合格配置，retention_total 以基线所有合格配置为分母。
not_retested 是未送验数，不会与共同送验集的失败混淆。分母为零时保留率返回 null。

延迟分位数采用最近秩法，单位为毫秒。fetch 统计下载，scan.latency_ms 统计实际 TCP 端点总探测，
handshake_latency_ms 统计通过握手配置的最佳延迟，verify.latency_ms 包含重试和失败的站点请求。
tun_ms 为两阶段各自的操作窗口。Windows 的 cli_peak_bytes 为 CLI 自身峰值，模拟测试的 peakMiB 包含临时内核。
HTTP 非成功响应保留实际状态码。旧记录中的 HTTPError 也不会触发传输重试。
新检查点为版本 2，采用分块 SHA-256 检查程序、模式、配置及文件内容。旧版仍可查询，恢复需要重新执行维护。
