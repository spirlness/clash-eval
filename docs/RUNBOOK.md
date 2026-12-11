# 运维手册

## 日常节奏

免费节点寿命通常以天计：

- **每天**：`fetch → pool → scan → verify → build-phone`（或 `maintain`），确认手机端可用。
- **每 1–3 天**：verify 结果满意时 `build-pc --apply`（或 `maintain --apply`）替换电脑端。
- **每周**：核对 `status` 与计划任务的运行记录，检查 [运行目录和备份](#文件保留与清理)。

需要免手动执行时，用 `ops install` 把每日维护和订阅服务注册为计划任务（见
[无人值守](#无人值守)）；默认仍只更新手机端，只有安装时显式 `--apply` 才随维护下发电脑端。

## 完整维护

分步时，从 `fetch` 输出记下实际运行目录名称，填入 `$run`。计划任务创建新目录时，
显式传入 `--run` 可以确保各阶段读写同一批数据。某个阶段报错时，先检查该运行的
`logs/` 再继续。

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
配置，以便下发失败时恢复。四个命令 `scan`、`verify`、`build-pc`（含预览）和
`maintain` 共用 Windows 跨进程锁。遇到「另一个 cnodes 进程正在维护 Clash」时，
等待当前命令结束再重试。

参考耗时（随配置与网络变化）：TCP 1–3 分钟；握手 + 复测 5–15 分钟；出口查询
约 1–2 秒/节点；真实流量验证 5–8 秒/节点。

按国家扫描：先 `.\cnodes.cmd geo --run $run --country HK`，再
`.\cnodes.cmd scan --run $run --country HK`。

`maintain` 和普通 `scan` 默认采用 6,144 份连接配置的预算，每个端点最多补测 4 份
当前订阅以外的配置。当前订阅的有效候选优先保留。近期通过验证只提供排序参考，
新安排的候选仍完整握手。预算不足以覆盖所有端点时，最多预留剩余名额的五分之一，
用于测试已选端点的其他配置。其余候选按日期轮换，日志会报告本轮延后的数量。
补测某轮全部候选时可用 `scan --run $run --all`，按国家补测可叠加 `--country`。

常规 `verify` 只请求合并后的 `verify.require` 所列站点。需要额外诊断时使用
`verify --run $run --diagnostics`。诊断请求只记录结果，合格门槛由 `verify.require` 决定。

`fetch` / `maintain` 总是新建运行目录。默认按创建时间选取最近运行，即使该运行尚未
生成当前命令需要的中间文件。选用另一批数据时，用 `--run` 指定已有目录。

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
在没有构建和服务请求时，按 `.cnodes-current` 的内容识别并保留活动目录，再清理较旧版本。

## 下发与回滚

```powershell
.\cnodes.cmd build-pc --apply
```

依次：备份 → 写订阅与 profile → 热加载 → 全量延迟复核 → 剔除失败 → 再次热加载 →
GLOBAL 指向自动优选组。

预览写入该运行的 `pc-preview.yaml`。生成预览前也会恢复未完成的下发事务。检查
代码改动时，可以用 [Rust 测试](../rust/README.md#测试) 在临时目录验证预览和恢复。

**备份位置**：`paths.backup` 配置的目录；未配置（默认空）时为
`data/runs/<run>/backup/clash-verge-maint-<时间戳>/`。以 `--apply` 日志的
「已备份到 …」为准。目录内以 `0-backup`、`1-backup`、`2-backup` 保存订阅、
profile、runtime 的独立备份，`apply-journal.json` 记录每个备份对应的绝对目标；
同名文件不会再互相覆盖。

回滚（任选其一）：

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
订阅地址与二维码页。注意：`--port` / `--bind` **只改变监听地址**；订阅 URL 与二维码
始终由 `phone.port` / `phone.host` 决定，`status` 也只探测 `phone.port`。`--port`
与 `phone.port` 不一致时，监听端口与扫码地址对不上，手机无法订阅。

如果服务仍是升级前启动的旧进程，升级后重启该服务一次即可使用活动版本机制。

端口被占用时先停旧进程（原终端 Ctrl-C 或任务管理器）。检查端口（以 `phone.port` 为准）：

```powershell
netstat -ano | findstr 59192    # 端口以 phone.port 为准
```

## 无人值守

安装计划任务（会修改当前用户的 Windows 任务计划，不需要管理员权限）：

```powershell
.\cnodes.cmd ops install --daily-at 03:17              # 每日维护只更新手机端
.\cnodes.cmd ops install --apply --daily-at 03:17      # 同时下发电脑端
.\cnodes.cmd ops status
```

安装后立即启动一次订阅服务；每日维护只在设定时间触发，不会在安装时跑长任务。
任务名由 `ops.task_prefix`（默认 `cnodes`）派生：

| 任务 | 触发 | 行为 |
| --- | --- | --- |
| `<prefix>-maintain` | 每日 `--daily-at` | `cnodes maintain`（安装时带 `--apply` 则加 `--apply`）；错过时间尽快补跑，失败最多重启 3 次 |
| `<prefix>-serve` | 用户登录时 | `cnodes serve`；安装后立即启动，失败最多重启 10 次 |

两个任务都以当前用户身份、交互式登录方式运行：**用户未登录或机器睡眠时不执行**。
维护最长运行 6 小时；服务无执行时限。生成脚本与日志在 `data/ops/`
（`maintain-task.log`、`serve-task.log`，每次启动前超过 5 MB 自动截断）。任务固化
仓库根与显式 `--config`；移动仓库后需重新执行 `ops install`。

正常完成或报错退出的 `maintain` 写入 `<run>/summary.json`，失败时记录 `failed_stage`。
`status` 会显示最近维护、失败阶段、电脑下发状态与健康告警；`status --check` 在
以下任一情况返回非零，可直接接到外部监控：

- 没有成功摘要，最近成功摘要完成时间无法解析，或已超过 `ops.max_age_hours`（默认 30）。
- 最近的维护摘要记录失败，或检查到损坏的摘要。
- 检查到带 `logs/maintain.log` 的运行没有完成摘要，可能仍在执行或已经中断。
- `phone.port` 没有监听。

电脑订阅读取情况、Clash 控制器响应和电脑下发状态需查看 `status` 的对应输出。
手机端退出码只按端口监听判断，可另发 HTTP HEAD 确认实际订阅文件可读。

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

`scan` / `verify` 收到 Ctrl-C 时也会关闭已启动的临时内核。中断后可用
`netstat -ano | findstr 9099` 复核端口。

### 临时内核端口被占用

启动日志出现「临时内核控制器端口 / mixed 端口已被占用」时，本次不会启动内核，也
不会清理任何外部进程。先确认占用者：

```powershell
netstat -ano | findstr "9099 7893"
```

关闭自己遗留的实例，或修改 `settings.yaml` 的 `temp_core.port` / `mixed_port`。
端口预检在启动前完成，避免误用残留内核。

### 控制器 401 / 不可达

- 401：`config/settings.yaml` 的 `clash.secret` 与 Clash Verge 的外部控制器密钥不一致。
- 不可达：Clash Verge 没启动，或 `clash.controller` 端口不是 9097。

### 二维码页打不开 / 手机导入失败

1. `status` 看端口是否监听、订阅 URL 里的 IP 是否为当前局域网 IP。已安装计划任务时，
   `ops status` 的服务状态为 `Ready` 表示任务已注册，需启动后再检查端口。

   ```powershell
   Start-ScheduledTask -TaskName 'cnodes-serve'    # 自定义前缀时替换任务名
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

运行目录主要占用来自下载源与 `pool.json`，规模随成功下载数和候选量变化。可先按
创建时间列出目录，自定义名称也适用。

```powershell
Get-ChildItem -LiteralPath data\runs -Directory |
    Sort-Object CreationTime -Descending |
    Select-Object Name, CreationTime
```

| 路径 | 处理方式 |
| --- | --- |
| `rust/target/debug/incremental/` | Cargo 会重建。没有构建在执行时可清理 |
| `rust/target/release/cnodes.exe` | `cnodes.cmd` 优先使用的运行程序 |
| 指定给 `build-phone --out` 的临时验证目录 | 核对结果后可清理，手机当前发布位置由 `paths.output` 指定 |
| `data/runs/` | 保留正在执行的运行、最近一次成功维护及其摘要，还有复盘或回滚所需的目录 |
| `paths.backup` 或各运行目录下的 `backup/` | 保留仍需回滚的备份，所有 `state: pending` 的事务保留到恢复完成 |
| `<paths.data>/tun-recovery.json` | TUN 恢复成功后由程序清除 |
| `config/settings.yaml`、`data/pools/base.json`、`coretest/Country.mmdb`、`data/ops/` | 本机配置、历史基线、内核数据、已注册任务的脚本与日志 |
| `data/compare/`、`docs/reports/`、`legacy/` | 基准对比和历史归档。清点其中可重建的构建缓存时，保留输入、结果、源码及复现脚本 |

手机端旧发布版本的清理见 [只更新手机端](#只更新手机端)。

## 配置键

`config/settings.yaml` 深合并内置默认值；相对路径相对仓库根。

| 键 | 默认 | 说明 |
| --- | --- | --- |
| `paths.data` / `paths.output` / `paths.coretest` | `data` / `output/shadowrocket` / `coretest` | 运行目录、产物目录、临时内核工作目录 |
| `paths.backup` | 空 | 备份根目录；空时随 run 落到 `<run>/backup/` |
| `clash.exe` | `C:\Program Files\Clash Verge\verge-mihomo.exe` | mihomo 可执行文件（`-t` 校验与临时内核都用它） |
| `clash.controller` / `clash.secret` | `http://127.0.0.1:9097` / 空 | 控制器地址与密钥 |
| `clash.subscription` / `clash.profile` / `clash.runtime` | 空 | 线上订阅、profile、runtime 路径 |
| `clash.test_url` | `https://www.gstatic.com/generate_204` | 分组健康检查与 `--apply` 复核 URL |
| `clash.tun` | `true` | `--apply` 时写入 runtime 的 `tun.enable`（会覆盖当前开关） |
| `temp_core.port` / `temp_core.mixed_port` / `temp_core.secret` | `9099` / `7893` / `x` | 临时内核端口（须与线上隔离） |
| `network.proxy` / `network.fetch_proxy_first` | `http://127.0.0.1:7897` / `true` | 下载代理与失败回退直连 |
| `network.control_target` / `network.control_min_ms` | `1.2.3.4:443` / `1500` | 控制探测目标与阈值 |
| `fetch.workers` / `fetch.timeout` | `6` / `30` | 源下载并发与超时 |
| `fetch.max_download_bytes` / `fetch.max_decoded_bytes` | `8388608` / `16777216` | 每源 HTTP 响应体和解码后内容的上限，单位为字节，须为正整数 |
| `scan.max_profiles` / `scan.max_profiles_per_endpoint` | `6144` / `4` | 普通扫描总预算与每端点额外配置预算。有效的当前订阅候选始终保留。各项为 `0` 时对应预算不限，`--all` 同时跳过两项 |
| `scan.tcp_workers` / `scan.tcp_timeout` | `200` / `2.2` | TCP 探测并发与超时 |
| `scan.handshake_workers` / `scan.refine_workers` | `80` / `24` | 握手与复测并发 |
| `scan.exit_workers` | `2` | 出口探测的临时内核数。设为 `1` 可串行探测，第二个内核启动失败时自动退回单内核 |
| `scan.delay_timeout` / `scan.refine_rounds` | `6000` / `2` | 单轮延迟超时与复测轮数 |
| `verify.max_ms` / `verify.top_extra` | `4000` / `14` | `max_ms` 是地区样本延迟上限；`top_extra` 额外抽样数（UDP 与最快补充不受 `max_ms` 限制） |
| `verify.require` | `{gstatic: 204, google: 204, cf: 200}` | 常规请求列表和判定门槛。可加入 github。未知站点和非法状态码直接报错 |
| `pc.max_bases` / `pc.base_max_ms` / `pc.keep_base_max_ms` | `4` / `3500` / `800` | 底座数量、新增阈值、旧底座保留阈值 |
| `pc.direct_max_ms` / `pc.direct_per_region` / `pc.regions` | `4000` / `3` / `US,JP,HK,NL,RO,DE` | 新增直连阈值、数量、地区 |
| `pc.group_regions` | `US,JP,HK` | 地区自动组（整体替换；空列表回退默认） |
| `pc.group_main` / `pc.group_auto` / `pc.group_base` | `🚀 精选节点` / `⚡ 自动优选` / `🧱 链路底座` | 分组名 |
| `phone.port` / `phone.host` / `phone.max_per_region` | `59192` / `auto` / `2` | 订阅服务端口与配额 |
| `phone.regions` / `phone.extra_regions` | `HK,US,JP` / `SG,NL,DE,GB,CH,CA,FR,SE,FI` | 主地区与补充地区（extra 复用 `max_per_region`） |
| `phone.title` | `Shadowrocket 节点二维码` | 手机页标题 |
| `ops.max_age_hours` / `ops.task_prefix` | `30` / `cnodes` | 成功维护过期阈值（小时）；计划任务名前缀（仅字母、数字、`-`、`_`、`.`） |

改完跑一次 `.\cnodes.cmd build-pc`（dry-run）确认配置仍能通过 `-t`。

## 从零重建

1. 安装 Rust 1.88+ 与 Clash Verge，按 [README](../README.md#快速开始) 构建。
2. 把 `coretest/Country.mmdb` 放好（可从 Clash Verge 安装目录复制）。
3. 复制 `config/settings.example.yaml` 为 `config/settings.yaml`，填写 `clash.*` 与
   `paths.*`（`paths.backup` 可选）。
4. `.\cnodes.cmd status` 应能看到订阅、控制器、手机端三块信息。
5. `.\cnodes.cmd fetch` 开始第一次抓取。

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
