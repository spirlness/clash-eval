# 架构

## 目标与非目标

目标：把"抓免费节点 → 筛出真能用的 → 双端下发"做成可重复、可检查、可回滚的
流水线；每步落盘证据，失败不破坏正在使用的网络。

非目标：不做节点托管、协议实现或长期存储服务。免费源不稳定，流水线接受
"当天有效"，不承诺节点长期可用。

## 分层

```
CLI（cnodes-cli/src/main.rs：12 个子命令 + 全局 --config）
 │
 ├─ 编排：scan  verify  build_pc  build_phone  pool  geo  subscheck  maintain  ops  scheduler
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
| `subscheck` | 可选：运行外部 subs-check，把存活候选写回 `sources/` | 不验证、不下发、不改线上 |
| `geo` | DNS 解析 + ip-api 批量国别标注 | 不判可用 |
| `net` | TUN 开关、控制探测、TCP 探测、HTTP 抓取 | 不管策略 |
| `core` | 临时内核配置、`-t` 逐条剔除、启动、delay API | 不选节点 |
| `interrupt` | 进程级 Ctrl-C 分发与清理 guard | — |
| `scan` | 候选组装、TCP → 握手 → 复测 → 出口 | 不做真实流量验证 |
| `verify` | 真实 HTTPS 三站验证 | 不下发 |
| `select` | 底座 / 地区直连 / 手机配额的纯策略 | 不写文件 |
| `build_pc` | 组装订阅、校验、备份、下发、复核、回滚 | 不抓源 |
| `build_phone` | URI、二维码、订阅页、zip | 不改电脑订阅 |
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
| `_https_ok` / `_https` | 三站真实流量是否全过 / 各站结果 |

### 产物

- `scan.json`：通过 TCP / 握手 / 复测的节点，可能含 `_exit=null`（出口查询失败但
  延迟可用），由 `verify` 再筛。
- `verified.json`：按地区 / UDP / 最快补充抽样的子集，每条带 `_https_ok`；
  `_https_ok=false` 的失败样本也会写入，便于与成功样本对比，下游只取 true。取样地区
  为 `pc.regions`、`phone.regions`、`phone.extra_regions` 的并集；`verify.max_ms`
  只约束地区样本的延迟上限，`verify.top_extra` 控制额外抽样数。`verify.require` 中
  列出的键全部参与判定（默认 gstatic / google / cf）；可写 github，写入即参与判定；
  未知键直接报错（fail-closed）。新增站点必须先改 `verify.rs` 的 CHECKS。

## 运行目录

`fetch` / `maintain` 每次新建 `data/runs/<YYYYMMDD-HHMM>/`；读取型命令默认取最近一次。

```
sources/                        原始源文件
sources.txt                     本次源清单快照
subs-check/config.yaml          本轮生成的 subs-check 配置
subs-check/output/all.yaml      subs-check 存活节点（随后复制到 sources/）
sources/subs-check.yaml         导入候选池的存活节点
pool.json / new.json            全量池 / 相对 base 的新端点
pool-stats.json                 解析统计
dns-cache.json / ip-geo.json / pool-geo.json   geo 缓存与标注（可选）
core-scan.yaml / core-verify.yaml             临时内核配置
tcp-cache.json                  端点 → TCP 延迟缓存
scan.json / verified.json       扫描 / 验证结果
summary.json                   maintain 的阶段、耗时、计数与最终状态
pc-preview.yaml                 电脑订阅预览
work/check-pc.yaml              build-pc 的 -t 临时配置
backup/                         paths.backup 为空时 --apply 的备份与事务清单
logs/                           各命令日志（scan/verify 共用 temp-core.log，后写覆盖）
```

`data/pools/base.json` 是冻结的历史基线：`pool` 只读它、不写回，`new.json` 是相对该
基线的新端点。流水线没有更新基线的命令；需要时人工确认后用 `pool.json` 覆盖。

## 扫描与验证

### TUN 生命周期

```
prev = GET /configs → tun.enable        # 读到什么恢复什么
PATCH tun.enable=false；sleep 1.5s
control_probe(network.control_target)   # 耗时 < network.control_min_ms → 中止
... TCP / 临时内核 / 出口 / HTTPS ...
恢复：RAII guard 写回 prev；Ctrl-C 由 interrupt 兜底恢复一次
```

控制探测按**耗时阈值**判定（默认低于 1500ms 视为仍被拦截），不是可达性检查；
探测自身超时为 2.5s，超时同样满足阈值。它只能区分"快速接管 / 未接管"。

`scan` 与 `verify` 的 Ctrl-C 回调都会先恢复 TUN，再关闭临时内核；中断后
9099/7893 不应残留监听。

`subscheck` 复用同一套 TUN 约定：先读原状态，关闭后做控制探测，子进程结束/报错/
Ctrl-C 时先终止 subs-check 再恢复；它不启动临时内核，也不碰线上 9097。子进程输出
只写本轮 `sources/`，失败不阻断后续阶段。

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

逐节点 PUT `/proxies/GLOBAL` 切换后，经混合端口请求 Cloudflare trace。**客户端必须
禁用连接复用**（`pool_max_idle_per_host(0)`）：mihomo 的 GLOBAL 只对新建连接生效，
复用隧道会让后续节点沿用第一个节点的出口——这曾导致全部节点被误标为同一地区
（2026-12-09 修复；见 scan.rs 注释与 `verify::build_proxy_client`）。

## 电脑订阅

输入：`verified.json` + 当前线上订阅。

1. 旧节点：带 `dialer-proxy` 的链路节点不要求 `_https_ok`，但只在 `dialer-proxy`
   指向的底座同时被保留时才保留（底座不在保留集合中时一并丢弃）；旧底座 / 直连
   只要端点仍出现在存活集合中即保留（底座还要求 ≤ `pc.keep_base_max_ms`，默认
   800ms），节点自身不必带 `_https_ok`。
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

写失败或热加载失败：从事务备份恢复三个文件，并重新加载旧 runtime。三份新文件先在
同目录临时文件中完整生成，再逐个原子替换；备份目录中的 `apply-journal.json` 记录
每个目标的绝对路径、独立备份名和原本是否存在。正常成功后清单标记 `committed`。
进程被强杀或断电时清单停在 `pending`，下一次 `build-pc`（含 dry-run）或 `maintain`
开始时先恢复三份文件并重新加载旧 runtime；只有控制器重载成功后才把清单标记
`restored`，失败则保留清单供下次重试。`paths.backup` 为空时还会扫描
`data/runs/*/backup/`，因此旧 run 的残留事务也会被发现。

`skip-cert-verify`：解析阶段拒绝带该选项的新节点；已有节点放行，由真实流量验证兜底。

## 手机端

- 只取 `_https_ok` 且协议在 `PHONE_TYPES`（vless / vmess / trojan / ss / hysteria2）内的节点。
- 配额：`phone.regions`（默认 HK/US/JP）各 `phone.max_per_region`（默认 2）条；
  `phone.extra_regions` 合并后**同样取 `max_per_region` 条**。默认上限 3×2 + 2 = 8。
  按 `_best` 升序，端点去重。
- 产物：固定 5 个文件 `index.html`、`shadowrocket-nodes.txt`（明文 URI）、
  `shadowrocket-sub.txt`（base64 订阅内容）、`00-subscription.png`、`shadowrocket-qr.zip`，
  另为每个选中节点写一张 `NN-<type>.png`。
- 订阅 URL 的主机与端口来自 `phone.host`（`auto` 时按 192.168 / 10 / 172 网段探测，
  优先 192.168，兜底 127.0.0.1）与 `phone.port`；`serve --port` 只改监听地址，
  与 `phone.port` 不一致时扫码/订阅地址不可用。

## 无人值守

`maintain` 每次运行写 `<run>/summary.json`：`status`、`apply`、`pc_applied`、起止时间、
各阶段状态/耗时/错误，以及源、池、扫描、验证、手机与线上节点计数。阶段从
`recover`（恢复上次中断的下发事务）开始；失败时也写摘要，`failed_stage` 指明停在
哪个阶段。

`status` 基于最近一份摘要与最近一份成功摘要判定健康：

- 从无成功摘要，或成功摘要早于 `ops.max_age_hours` 未更新；
- 最近一份摘要为 `failed`（含被中断、未写摘要的最新运行）；
- 存在 `maintain.log` 但对应运行没有摘要（被强杀）；
- `phone.port` 无监听；
- `status --check` 有告警时返回非零。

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

不变量：`build-pc` 不带 `--apply` 绝不写线上路径；改线上前必须备份；终端节点必须
`_https_ok`（电脑历史链路节点例外，但参与全量复核）；`output/` 的订阅路径固定为
`/shadowrocket-sub.txt`，换目录不换 URL。

## 扩展点

- 新协议：`parsing::TYPES`、URI 解析、`parsing::is_valid` 必填字段、`sanitize::clean_node`、
  `build_phone::builder_for`、`select::PHONE_TYPES` 与 `select::BASE_RANK` 全部同步。
- 新源：追加到 `config/sources.txt`，无需改代码。所有源（含 proxypool / 聚合项目）
  只提供候选，必须重新 `pool → scan → verify`；入口清单与边界见 [SOURCES.md](SOURCES.md)。
- 宽口径候选：`subs_check.enabled` 打开后，`maintain` 在 fetch 与 pool 之间运行
  `subscheck::run`；它按项目不变量关闭/恢复 TUN，输出只进本轮目录。新增其它外部
  发现器时沿用这个边界：只产出候选文件，不参与 verify/apply。
- 地区 / 配额 / 阈值：改 `config/settings.yaml`（键表见 RUNBOOK）。
- 验证站点：先改 `verify.rs` 的 CHECKS，再改 `verify.require`。
