# 架构

## 目标与非目标

目标：把"抓免费节点 → 筛出真能用的 → 双端下发"做成可重复、可检查、可回滚的
流水线；每步落盘证据，失败不破坏正在使用的网络。

非目标：不做节点托管、协议实现或长期存储服务。免费源不稳定，流水线接受
"当天有效"，不承诺节点长期可用。

## 分层

```
CLI（cnodes-cli/src/main.rs：11 个子命令 + 全局 --config）
 │
 ├─ 编排：scan  verify  build_pc  build_phone  pool  geo  maintain  ops  scheduler
 ├─ 领域：parsing  sanitize  select（纯策略，不碰网络与文件）
 └─ 基础：config  state  util  sources  net  core  interrupt  status  server  types
```

依赖只向下；`select` 无副作用，`parsing` 只读本地源文件、不访问网络，便于单测。
下文默认值均为内置默认值，完整键表与默认值以 RUNBOOK 为准。

## 模块职责

| 模块 | 职责 | 不做什么 |
| --- | --- | --- |
| `sources` | 读源清单、并发下载（代理优先，失败回退直连） | 不解析节点 |
| `parsing` | YAML / base64 / URI → 统一 node dict | 不判连通性 |
| `sanitize` | 修正 reality short-id、uuid、ss cipher 等 | 不测延迟 |
| `pool` | 解析当天源，与 `base.json` 对比，产出全量池与新增 | 不测网络 |
| `geo` | DNS 解析 + ip-api 批量国别标注 | 不判可用 |
| `net` | TUN 开关、控制探测、TCP 探测、HTTP 抓取 | 不管策略 |
| `tun` | 记录、核对和恢复 TUN 原状态 | 由扫描和验证共用 |
| `core` | 临时内核配置、`-t` 逐条剔除、启动、delay API | 不选节点 |
| `interrupt` | 进程级 Ctrl-C 分发与清理 guard | — |
| `scan` | 候选组装、TCP → 握手 → 复测 → 出口 | 不做真实流量验证 |
| `verify` | 按 `verify.require` 验证真实 HTTPS 流量 | 不下发 |
| `select` | 底座 / 地区直连 / 手机配额的纯策略 | 不写文件 |
| `build_pc` | 组装订阅、校验、备份、下发、复核、回滚 | 不抓源 |
| `build_phone` | URI、二维码、订阅页、zip | 不改电脑订阅 |
| `phone_output` | 写入版本目录、切换和解析活动版本 | 版本切换前保留现有 HTTP 产物 |
| `server` | 静态 HTTP 服务 | 不生成内容 |
| `status` | 只读汇总、无人值守健康检查 | 不改状态 |
| `ops` | 运行摘要、健康判定（过期/失败/下发/服务） | 不安装任务 |
| `scheduler` | 生成脚本、注册/查询/卸载 Windows 计划任务 | 不改订阅与配置 |
| `config` / `state` / `util` / `types` | 配置深合并、运行目录、日志与 YAML/JSON 落盘、共享类型 | — |

## 数据契约

### 节点

mihomo `proxies` 字段 + 下划线元数据（下发前剥离）：

| 字段 | 含义 |
| --- | --- |
| `_src` | 来源，如 `src:peasoft` |
| `_why` | 进入扫描原因：`new` / `udp` / `reality` / `sub` / `geo` / `pool`（无 new.json 或 `scan --all` 时回退全池） |
| `_srv_cc` | 服务器所在国（`geo` 标注） |
| `_tcp_ms` / `_rounds` / `_best` | TCP 建连耗时、各轮 delay、最小正值 |
| `_ip` | 服务器解析出的 IP |
| `_exit` / `_exit_city` / `_exit_ip` / `_isp` | 经节点访问 Cloudflare trace 的真实出口（ip-api 兜底） |
| `_https_ok` / `_https` | 必需站点是否全部通过 / 本轮实际请求的站点结果 |

### 产物

- `scan.json`：通过 TCP / 握手 / 复测的节点，可能含 `_exit=null`（出口查询失败但
  延迟可用），由 `verify` 再筛。
- `verified.json`：按地区 / UDP / 最快补充抽样的子集，每条带 `_https_ok`；
  `_https_ok=false` 的失败样本也会写入，便于与成功样本对比，下游只取 true。取样地区
  为 `pc.regions`、`phone.regions`、`phone.extra_regions` 的并集；`verify.max_ms`
  只约束地区样本的延迟上限，`verify.top_extra` 控制额外抽样数。`verify.require` 中
  列出的键全部参与判定（默认 gstatic / google / cf），常规模式也只请求这些站点。
  `--diagnostics` 会请求额外站点，判定仍按 `verify.require`。未知键和非法状态码会在
  切换 TUN 前报错。

## 运行目录

`fetch` / `maintain` 每次新建 `data/runs/<YYYYMMDD-HHMM>/`。读取型命令和 `status`
按目录创建时间取最近运行。文件系统未提供创建时间时按修改时间降序排列，同一时间
按目录名倒序排列。分步执行可用 `--run` 固定目录。

```
sources/                        原始源文件
sources.txt                     本次源清单快照
sources.index.json              源名称、独立文件名、下载字节数、产物字节数和失败原因
pool.json / new.json            全量池 / 相对 base 的新连接配置
pool-stats.json                 解析统计
dns-cache.json / ip-geo.json / pool-geo.json   geo 缓存与标注（可选）
core-scan.yaml / core-verify.yaml             临时内核配置
tcp-cache.json                  端点 → TCP 延迟缓存
scan.json / verified.json       扫描 / 验证结果
summary.json                   maintain 的阶段、耗时、计数与最终状态
pc-preview.yaml                 电脑订阅预览
work/check-pc.yaml              build-pc 的 -t 临时配置
backup/                         paths.backup 为空时 --apply 的备份与事务清单
logs/                           各命令日志（scan/verify 共用 temp-core.log；第二个出口内核写 temp-core-exit.log）
```

`data/pools/base.json` 是冻结的历史基线。`new.json` 比较完整连接身份，包括凭据和
协议参数，忽略显示名称和流水线元数据。同一地址和端口下的新配置会进入 `new.json`。
流水线只读历史基线，需要替换时可人工审核 `pool.json` 后更新。

下载响应体和 gzip 解码后的内容分别限长，使用固定大小缓冲区写入源目录旁的暂存文件。
文件完成后才原子放入 `sources/`。重名分配按输入顺序完成，与并发请求的完成顺序无关。
候选池输出按原顺序流式写入 JSON，合并池与新增列表共用节点值。

## 扫描与验证

### TUN 生命周期

```
prev = GET /configs → tun.enable        # 读到什么恢复什么
落盘 tun-recovery.json → PATCH tun.enable=false → GET 核对；sleep 1.5s
control_probe(network.control_target)   # 耗时 < network.control_min_ms → 中止
... TCP / 临时内核 / 出口 / HTTPS ...
恢复：PATCH prev → GET 核对 → 清除记录；失败返回错误并保留记录
```

控制探测按**耗时阈值**判定（默认低于 1500ms 视为仍被拦截），不是可达性检查；
探测自身超时为 2.5s，超时同样满足阈值。它只能区分"快速接管 / 未接管"。

`scan` 与 `verify` 的 Ctrl-C 回调都会先恢复 TUN，再关闭临时内核；中断后
9099/7893 不应残留监听。

Windows CLI 对 `scan`、`verify`、`build-pc` 和 `maintain` 使用同一个跨会话互斥锁。
锁覆盖命令全过程，其他进程拿不到锁时退出。持锁后先检查同一数据目录里的
`tun-recovery.json`，并用记录所属的控制器恢复。进程退出后由操作系统释放互斥锁。

### 临时内核

启动前同时检查 `temp_core.port` / `temp_core.mixed_port`：端口已监听或无法绑定
时直接报错，不启动子进程。启动后每次控制器 API 请求前后都核对本次子进程仍在运行，
避免误用残留实例或端口被其他程序抢占。临时内核进程只按本次 `Child` 句柄终止，
不按端口或进程名扫描、清理其他进程。

独立端口（`temp_core.port` / `temp_core.mixed_port`，默认 9099/7893）与工作目录
`coretest/`（需 `Country.mmdb`），避开线上 9097/7897。`-t` 报 `proxy N:` 时按
0-based 索引删除并重写含 GLOBAL 的配置，扫描上限 300 次、下发校验 60 次。
`delay` 走 `/proxies/<name>/delay`，失败折成 -1。

### 出口探测

`scan` 默认让两个临时内核分担出口探测。第二个内核只加载握手通过的连接配置，
使用独立的回环端口和临时数据目录。每个内核内部串行切换自己的 GLOBAL，任务按空闲
顺序领取，`scan.json` 仍按延迟排序。`scan.exit_workers: 1` 使用单内核；第二个内核
启动失败或拒绝配置时也使用单内核完成该轮。第二个内核切换节点失败时，主内核接手
该节点和剩余待测节点。

逐节点 PUT `/proxies/GLOBAL` 切换后，经混合端口请求 Cloudflare trace。**客户端必须
禁用连接复用**（`pool_max_idle_per_host(0)`）：mihomo 的 GLOBAL 只对新建连接生效，
复用隧道会让后续节点沿用第一个节点的出口——这曾导致全部节点被误标为同一地区
（2026-12-09 修复；见 scan.rs 注释与 `verify::build_proxy_client`）。

扫描预算在清洗和按连接身份去重后、TCP 探测前执行。先保留当前订阅候选，再按端点
轮询补充候选。每个端点优先选 48 小时内已通过验证的配置，然后从新源补充。在同一
优先级内按日期轮换。若剩余预算连每个端点一条都放不下，最多留出其中五分之一给已选
端点的其他配置。延后节点保持待测状态。`--all` 扫描全池并跳过预算。

TCP 探测和缓存按端点复用。每份已选连接配置独立参与协议握手、出口探测及 HTTPS
抽样。验证使用唯一的临时节点名，结果回写对应原配置。同一节点的 HTTPS 站点可并发
检查，全部请求结束后才切换到下一个节点。

## 电脑订阅

输入：`verified.json` + 当前线上订阅。

1. 旧底座 / 直连只有原连接配置在 `verified.json` 中通过验证才保留。底座还要求
   ≤ `pc.keep_base_max_ms`（默认 800 ms）。带 `dialer-proxy` 的历史链路参与下发时的
   全量复核，并要求其底座或分组仍可解析。生成新节点名称时跳过已删除的旧节点名称，
   避免旧链路误连到同名的新配置。
2. 底座：从存活节点按 `BASE_RANK`（hysteria2/tuic > vless > trojan > ss > vmess）
   补到 `pc.max_bases`（默认 4），同服务器只取一个，延迟上限 `pc.base_max_ms`（默认 3500）。
3. 直连：对 `pc.regions` 每个地区最多补 `pc.direct_per_region`（默认 3）条
   ≤ `pc.direct_max_ms`（默认 4000）的新节点，命名 `CCnn-<type>-direct-<秒>s`；
   排除线上订阅与底座中已存在的端点（`existing_eps`），避免重复。
4. 分组：主组 `pc.group_main`（含自动组、直连、链路、底座、DIRECT）、`pc.group_auto`
   （url-test 全部）、地区自动组（`pc.group_regions`，**整体替换**，空列表回退
   US/JP/HK；地区无节点时略过）、`pc.group_base`。
5. `--apply`：备份 → 写订阅 / profile / runtime → 热加载 → 全量 delay 复核（剔除失败）→
   再热加载 → GLOBAL 指向自动优选组。runtime 会写入 `mode: global`、
   `find-process-mode: off` 与 `clash.tun`；`clash.test_url` 同时用于分组健康检查
   和复核的延迟测试。备份到 `paths.backup`（空则 `<run>/backup/`）。

事务先保存旧文件和控制器的 mode、TUN、GLOBAL。三份新文件分别在同目录写到临时文件，
刷盘后原子替换。备份目录中的 `apply-journal.json` 保存目标路径、备份路径和控制器
快照。新配置热加载、复核和 GLOBAL 核对全部成功后才标记 `committed`。

任何一步失败时，原子恢复文件、重载旧 runtime，再恢复并核对控制器快照。两个部分都
完成后才写 `restored`。回滚失败或进程被强杀时保留 `pending`，下次
`build-pc`（含 dry-run）或 `maintain` 持锁后重试。恢复会扫描
`paths.backup`（如已配置）和各运行的 `backup/`。旧版清单可继续恢复，它们通过
重新加载旧 runtime 恢复控制器配置。

`skip-cert-verify`：解析阶段拒绝带该选项的新节点；已有节点放行，由真实流量验证兜底。

## 手机端

- 只取 `_https_ok` 为布尔值 `true` 且协议在 `PHONE_TYPES`（vless / vmess / trojan / ss / hysteria2）内的节点。
- 配额：`phone.regions`（默认 HK/US/JP）各 `phone.max_per_region`（默认 2）条；
  `phone.extra_regions` 合并后**同样取 `max_per_region` 条**。默认上限 3×2 + 2 = 8。
  按 `_best` 升序，端点去重。
- 产物：固定 5 个文件 `index.html`、`shadowrocket-nodes.txt`（明文 URI）、
  `shadowrocket-sub.txt`（base64 订阅内容）、`00-subscription.png`、`shadowrocket-qr.zip`，
  另为每个选中节点写一张 `NN-<type>.png`。
- 每轮先写入独立版本目录并刷盘，再原子替换 `.cnodes-current` 指针。`serve` 每个请求
  只解析一次活动版本。`.cnodes-current` 和各版本目录仅供本机使用，HTTP 保留固定的
  订阅、二维码和页面路径。
- 订阅 URL 的主机与端口来自 `phone.host`（`auto` 时按 192.168 / 10 / 172 网段探测，
  优先 192.168，兜底 127.0.0.1）与 `phone.port`；`serve --port` 只改监听地址，
  与 `phone.port` 不一致时扫码/订阅地址不可用。

## 无人值守

`maintain` 每次运行写 `<run>/summary.json`：`status`、`apply`、`pc_applied`、起止时间、
各阶段状态/耗时/错误，以及源、池、扫描、验证、手机与线上节点计数。阶段从
`recover`（恢复上次中断的下发事务）开始；失败时也写摘要，`failed_stage` 指明停在
哪个阶段。

`status` 基于最近一份摘要与最近一份成功摘要判定健康：

- 没有成功摘要，最近成功摘要的完成时间无法解析，或已超过 `ops.max_age_hours`。
- 最近一份摘要为 `failed`，或检查到损坏的摘要。
- 检查到带 `logs/maintain.log` 的运行没有完成摘要。
- `phone.port` 无监听。

`status --check` 在上述无人值守检查中有告警时返回非零。

`pc_applied` 只用于展示本次成功维护是否下发了电脑订阅；`ops install` 默认只更新
手机端，这属于预期状态，不触发健康告警。需要电脑端随维护更新时安装时显式
`--apply`。

`ops install` 只生成并注册两个任务，任务名由 `ops.task_prefix` 派生：

- `<prefix>-maintain`：每日 `--daily-at`（HH:MM）运行 `cnodes maintain`；安装时
  `--apply` 决定是否随维护下发电脑订阅；错过触发时间时尽快补跑，最多重启 3 次。
- `<prefix>-serve`：用户登录时启动 `cnodes serve`，立即启动一次，失败最多重启 10 次。

两个任务都以当前用户、交互式登录方式运行，只在该用户登录且机器唤醒时执行。生成的
`<data>/ops/*.cmd` 固化仓库根、`--config`（如显式指定）与命令，日志写入
`<data>/ops/*.log`（启动时超过 5 MB 截断）。卸载只删除这两个任务与本工具生成的脚本，
不触碰其他任务或进程。

## 失败模式与不变量

| 失败 | 行为 |
| --- | --- |
| 源 404 / 超时 | 记录并跳过，其余源继续 |
| 节点字段非法 | `parse` 阶段拒绝；`-t` 阶段再兜底剔除 |
| TUN 关不掉 / 仍拦截 | 立即中止并恢复原状态 |
| 临时内核起不来 | 关闭进程、恢复 TUN、保留日志 |
| 订阅为空或分组全部失效 | 取消写入，不触碰线上文件 |
| 订阅写入后热加载失败 | 回滚三个文件并重新加载旧配置 |
| `--apply` 进程被强杀/断电 | 留下 pending 事务；下次 build-pc/maintain 自动恢复文件与旧 runtime |
| 复核发现死节点 | 从订阅与所有分组剔除后二次下发 |
| 手机端无合格节点 | 报错退出，不覆盖旧产物 |

不变量：下发新配置前必须备份并显式传入 `--apply`；未完成事务允许在预览前自动
恢复旧配置。终端节点必须有 `_https_ok`（电脑历史链路节点参与全量复核）。
手机订阅 path 固定为 `/shadowrocket-sub.txt`。

## 扩展点

- 新协议：`parsing::TYPES`、URI 解析、`parsing::is_valid` 必填字段、`sanitize::clean_node`、
  `build_phone::builder_for`、`select::PHONE_TYPES` 与 `select::BASE_RANK` 全部同步。
- 新源：追加到 `config/sources.txt`，无需改代码。所有源（含 proxypool / 聚合项目）
  只提供候选，必须重新 `pool → scan → verify`；入口清单与边界见 [SOURCES.md](SOURCES.md)。
- 地区 / 配额 / 阈值：改 `config/settings.yaml`（键表见 RUNBOOK）。
- 验证站点：先改 `verify.rs` 的 CHECKS，再改 `verify.require`。
