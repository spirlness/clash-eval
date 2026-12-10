# 运维手册

## 日常节奏

免费节点寿命通常以天计：

- **每天**：`fetch → pool → scan → verify → build-phone`（或 `maintain`），确认手机端可用。
  启用 `subs_check` 后，`maintain` 会在 fetch 之后多跑一步宽口径候选发现。
- **每 1–3 天**：verify 结果满意时 `build-pc --apply`（或 `maintain --apply`）替换电脑端。
- **每周**：看一眼 `status` 与 `data/runs` 体积，清理过旧运行目录。

需要免手动执行时，用 `ops install` 把每日维护和订阅服务注册为计划任务（见
[无人值守](#无人值守)）；默认仍只更新手机端，只有安装时显式 `--apply` 才随维护下发电脑端。

## 完整维护

分步（推荐：先看结果再下发）：

```powershell
.\cnodes.cmd fetch
.\cnodes.cmd pool
.\cnodes.cmd scan
.\cnodes.cmd verify
.\cnodes.cmd build-phone
.\cnodes.cmd build-pc              # dry-run 预览
.\cnodes.cmd build-pc --apply      # 确认后下发
```

一键：

```powershell
.\cnodes.cmd maintain              # 手机产物更新；电脑端 dry-run
.\cnodes.cmd maintain --apply      # 连电脑端一起下发
```

`scan` 需要 Clash 控制器可用（关闭 TUN），`verify` 同理，结束都会按**原状态**恢复。
`build-pc --apply` 需要 Clash Verge 正在运行（热加载走控制器）。

参考耗时（随配置与网络变化）：TCP 1–3 分钟；握手 + 复测 5–15 分钟；出口查询
约 1–2 秒/节点；真实流量验证 5–8 秒/节点。启用 subs-check 时额外 2–8 分钟
（`success_limit` 达到后提前停止，最长受 `timeout_seconds` 约束）。

按国家扫描：先 `.\cnodes.cmd geo --country HK`，再 `.\cnodes.cmd scan --country HK`。

复现旧结果：读取型命令加 `--run <名称>`；`fetch` / `maintain` 总是新建运行目录。

### 宽口径候选（可选 subs-check）

`subs-check` 是第三方候选发现器：它按同一批源做一遍全量测活，把存活节点写回
本轮 `<run>/sources/subs-check.yaml`。本项目仍会用 `scan` / `verify` 重新验证，
所以它的结果只增加候选，不直接影响下发。

```powershell
# config/settings.yaml: subs_check.enabled: true, subs_check.exe: data/external/subs-check/subs-check.exe
.\cnodes.cmd subs-check --run <run>   # 只补候选；之后照常 pool/scan/verify
.\cnodes.cmd maintain                # 自动：fetch → subs-check → pool → ...
```

运行前会读取 TUN 原状态并关闭，控制探测通过后才启动；结束、报错或 Ctrl-C 都会
按原状态恢复。订阅下载复用 `network.proxy`，节点测活由 subs-check 自建直连客户端。
输出与缓存只写 `<run>/subs-check/`，不接触线上订阅。该阶段失败只记 `warning`，维护
继续使用已下载的原始源。

注意：

- subs-check 必须单独下载到 `data/external/subs-check/`（不入库）；升级时替换 exe 即可。
- 它默认监听 `127.0.0.1:18199`；若端口被另一个 subs-check 占用，本阶段会失败但不影响维护。
- 它自己的测活标准比本项目宽松（单站 HTTPS 2xx），只作为候选预筛。

### 候选源（含 proxypool 类项目）

`config/sources.txt` 里的一切都只是候选源：公开订阅、聚合项目、proxypool 的
预筛选产物都一样，最终能否下发只看本项目的 `scan` / `verify`（`_https_ok`）。
proxypool 类项目的入口、YAML/URI 并行拉取的方式、以及为什么 HTTP 代理 IP 池
（如 `jhao104/proxy_pool`）不能作为节点源，见 [SOURCES.md](SOURCES.md)。

## 只更新手机端

```powershell
.\cnodes.cmd verify
.\cnodes.cmd build-phone
```

直接写 `output/shadowrocket/`，无需重启服务；手机刷新订阅即可。生成前会清掉旧的
二维码 PNG，其他文件不动。

## 下发与回滚

```powershell
.\cnodes.cmd build-pc --apply
```

依次：备份 → 写订阅与 profile → 热加载 → 全量延迟复核 → 剔除失败 → 再次热加载 →
GLOBAL 指向自动优选组。

**备份位置**：`paths.backup` 配置的目录；未配置（默认空）时为
`data/runs/<run>/backup/clash-verge-maint-<时间戳>/`。以 `--apply` 日志的
「已备份到 …」为准。目录内以 `0-backup`、`1-backup`、`2-backup` 保存订阅、
profile、runtime 的独立备份，`apply-journal.json` 记录每个备份对应的绝对目标；
同名文件不会再互相覆盖。

回滚（任选其一）：

1. **自动恢复**：直接重跑 `.\cnodes.cmd build-pc`（dry-run 也会触发恢复）或
   `.\cnodes.cmd maintain`。若上次在下发途中被强杀/断电，会先恢复三份文件并重新
   加载旧 runtime；控制器不可达时恢复不会标记完成，下次继续重试。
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

手工恢复后重启 Clash Verge，确保控制器不再持有新 runtime。

## 订阅 HTTP 服务

```powershell
.\cnodes.cmd serve
```

默认服务 `output/shadowrocket/`、监听 `0.0.0.0:phone.port`（默认 59192），启动后打印
订阅地址与二维码页。注意：`--port` / `--bind` **只改变监听地址**；订阅 URL 与二维码
始终由 `phone.port` / `phone.host` 决定，`status` 也只探测 `phone.port`。`--port`
与 `phone.port` 不一致时，监听端口与扫码地址对不上，手机无法订阅。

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

每次 `maintain` 都写 `<run>/summary.json`，失败也会写并记录 `failed_stage`。
`status` 会显示最近维护、失败阶段、电脑下发状态与健康告警；`status --check` 在
以下任一情况返回非零，可直接接到外部监控：

- 没有成功摘要，或最近成功摘要超过 `ops.max_age_hours`（默认 30）；
- 最近一次维护失败；
- 有 `maintain.log` 但该运行没有摘要（进程被强杀或断电）；
- `phone.port` 没有监听。

手机端健康是硬性条件；电脑端是否随维护下发只作为 `status` 的展示信息，不参与
健康判定（默认安装就是只更新手机端，需要电脑端时安装加 `--apply`）。

卸载（只删除本工具创建的两个任务与生成的 `data/ops/*.cmd`，不动其他任务和进程）：

```powershell
.\cnodes.cmd ops uninstall
```

## 常见故障

### TUN 没有恢复

`status` 查看 `tun`。`tun=False` 但需要 TUN 时，在 Clash Verge 界面打开即可。
流水线的 RAII guard 与 Ctrl-C 兜底会按原状态恢复；只有进程被强杀（任务管理器、
断电）才可能留下中间状态。`scan` / `verify` 被中断时会同时关闭临时内核，之后可
用 `status` 或 `netstat -ano | findstr 9099` 复核端口。

### 临时内核端口被占用

启动日志出现「临时内核控制器端口 / mixed 端口已被占用」时，本次不会启动内核，也
不会清理任何外部进程。先确认占用者：

```powershell
netstat -ano | findstr "9099 7893"
```

关闭自己遗留的实例，或修改 `settings.yaml` 的 `temp_core.port` / `mixed_port`。
端口预检在启动前完成，避免误用残留内核。

### subs-check 阶段失败

`summary.json` 里 `subs_check` 为 `warning` 时维护本身仍会继续，查看：

- `<run>/logs/subs-check.log`：配置、源数量、检测结果与报错；
- `<run>/subs-check/config.yaml`：本轮生成的配置（含 `sub-urls` 与 `output-dir`）；
- 端口 18199 是否已被另一个 subs-check 占用：`netstat -ano | findstr 18199`；
- `subs_check.exe` 路径是否仍存在，以及 `subs_check.timeout_seconds` 是否过短。

该阶段失败不会阻断 pool/scan/verify；修复后单独跑 `.\cnodes.cmd subs-check --run <run>`
即可补齐候选。

### 控制器 401 / 不可达

- 401：`config/settings.yaml` 的 `clash.secret` 与 Clash Verge 的外部控制器密钥不一致。
- 不可达：Clash Verge 没启动，或 `clash.controller` 端口不是 9097。

### 二维码页打不开 / 手机导入失败

1. `status` 看端口是否监听、订阅 URL 里的 IP 是否为当前局域网 IP。
2. 手机与电脑是否同一 Wi-Fi；Windows 防火墙是否放行 `cnodes.exe`。
3. 电脑 IP 是否变化。本项目在路由器上把电脑 MAC 绑定到固定 IP；换路由器 / 网卡后
   需重新绑定，或把 `phone.host` 改成固定 IP。
4. 重新生成产物：`.\cnodes.cmd build-phone`，再扫新二维码。

### 电脑端大量节点失败

1. `status` 看 `mode`、`find-process-mode`、`tun`、`GLOBAL` 指向。`--apply` 之后
   `mode=global`、`find-process-mode=off` 是正常状态。
2. 免费节点集体失效是常态，重跑 `scan → verify → build-pc --apply`。
3. 若只剩底座可用，说明当天直连质量差；手机端仍可用其中的
   vless / vmess / trojan / ss / hysteria2 底座节点（tuic 不进手机端）。

### 内核拒绝某节点

`scan` / `verify` 打印「内核剔除 N 条」，`build-pc` 打印「剔除内核拒绝节点 <名称>」、
「内核校验再剔除 N 条」与「剔除失效」。这是正常兜底；若某类节点被大量拒绝，检查
`sanitize.rs` 是否缺少该协议的字段规则。

### 磁盘占用

`data/runs` 每次约 20–40MB（源文件为主）。旧目录可删（把 `20261201` 换成要保留的
起始日期）：

```powershell
Get-ChildItem data\runs | Where-Object { $_.Name -lt "20261201" } | Remove-Item -Recurse
```

`legacy/` 只用于追溯，确认后即可整体删除。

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
| `subs_check.enabled` | `false` | 是否在 `maintain` 中运行 subs-check 宽口径候选 |
| `subs_check.exe` / `subs_check.workdir` | 空 | subs-check 可执行文件；`workdir` 为空时用 exe 所在目录 |
| `subs_check.timeout_seconds` / `concurrent` | `900` / `50` | 子进程总超时与测活并发 |
| `subs_check.success_limit` | `300` | 找到多少存活节点后停止（0 为不限制；控制单轮时长与候选量） |
| `subs_check.node_types` | `ss,vmess,vless,trojan,hysteria2,tuic` | 只让 subs-check 测这些协议；`http`/`anytls`/`wireguard` 本项目不支持，直接排除 |
| `subs_check.sub_urls_concurrent` / `sub_urls_retry` | `20` / `1` | 订阅下载并发与重试次数 |
| `subs_check.check_timeout_ms` / `alive_test_url` | `5000` / `https://www.gstatic.com/generate_204` | 单节点测活超时与测活 URL |
| `subs_check.listen_port` | `18199` | subs-check 本地 HTTP 端口（仅绑定 127.0.0.1） |
| `scan.tcp_workers` / `scan.tcp_timeout` | `200` / `2.2` | TCP 探测并发与超时 |
| `scan.handshake_workers` / `scan.refine_workers` | `80` / `24` | 握手与复测并发 |
| `scan.delay_timeout` / `scan.refine_rounds` | `6000` / `2` | 单轮延迟超时与复测轮数 |
| `verify.max_ms` / `verify.top_extra` | `4000` / `14` | `max_ms` 是地区样本延迟上限；`top_extra` 额外抽样数（UDP 与最快补充不受 `max_ms` 限制） |
| `verify.require` | `{gstatic: 204, google: 204, cf: 200}` | 门槛；可写 github，写入即参与判定；未知键直接报错 |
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

1. 安装 Rust 1.85+ 与 Clash Verge；构建（见 README）。
2. 把 `coretest/Country.mmdb` 放好（可从 Clash Verge 安装目录复制）。
3. 复制 `config/settings.example.yaml` 为 `config/settings.yaml`，填写 `clash.*` 与
   `paths.*`（`paths.backup` 可选）。
4. `.\cnodes.cmd status` 应能看到订阅、控制器、手机端三块信息。
5. 可选：把 `subs-check.exe` 放到 `data/external/subs-check/`，在 `settings.yaml`
   打开 `subs_check.enabled`；不启用不影响主流程。
6. `.\cnodes.cmd fetch` 开始第一次抓取。

## 维护检查清单

- [ ] `status` 三块都正常（订阅可读、控制器可达、端口监听）
- [ ] `status --check` 退出码为 0（无人值守场景）
- [ ] 最新运行存在 `summary.json`，`status`、`failed_stage` 与日志一致
- [ ] 启用 subs-check 时，`summary.json` 的 `subs_check` 阶段为 `success`（`warning` 不阻断维护，但应查明原因）
- [ ] `ops status` 中两个任务均为 `Ready`（安装过计划任务时）
- [ ] `verify` 通过数 ≥ 本次 `build-phone` 实际生成条数（默认配置上限 8）
- [ ] `build-phone` 输出的节点均来自 `verified.json` 的 `_https_ok`
- [ ] `build-pc` 预览的节点数与分组符合预期
- [ ] `--apply` 后 `status` 的 `GLOBAL` 指向自动优选组、`mode=global`、
      `find-process-mode=off`（以配置值为准）
- [ ] 日志「已备份到」的目录存在且包含三个文件
