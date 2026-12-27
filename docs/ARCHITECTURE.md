# 架构

[English](en/ARCHITECTURE.md)

## 目标与非目标

目标：把"抓免费节点 → 筛出真能用的 → 双端下发"做成可重复、可检查、可回滚的
流水线；每步落盘证据，失败不破坏正在使用的网络。

非目标：不做节点托管、协议实现或长期存储服务。免费源不稳定，流水线接受
"当天有效"，不承诺节点长期可用。

## 分层

```
cnodes-cli（子命令组装、JSON 契约）
 │
 ▼
cnodes-core（应用流程与业务编排）
 │  pipeline  sources  pool  geo  scan  verify  build_pc  build_phone  retire
 │  phone_output  server  daemon  init  metrics  ops  status
 │
 ├──► cnodes-domain（独立包，纯模型与规则，无网络/子进程）
 │      types  node  quality  select  util  parsing  sanitize  protocols  schema  result
 │
 └──► cnodes-runtime（独立包，运行时原语）
        core  tun  bypass  net  state  scheduler  delay  interrupt  mmdb  progress  transaction  maintenance_lock
```

`select` 只消费输入节点与配置，`parsing` 读取本地源文件。本文所列默认值来自内置配置，
完整列表见 [配置键](RUNBOOK.md#配置键)。

默认配置由 `Settings::default()` 生成。生产入口、计划和迁移使用同一校验过程。模式和吞吐选项应用到强类型参数，再生成单份运行配置快照。现有点号访问器只访问该快照。网络验证以 Candidate 接收原始节点，验证成功才返回 VerifiedNode。两端构建均接收 VerifiedBatch。读取旧版 verified.json 时仍兼容只有布尔标记的记录；有站点明细的记录还须通过当前必检规则。

## 模块职责

| 模块 | 职责 | 不做什么 |
| --- | --- | --- |
| `init` | 自动探测本机 Clash 客户端路径、控制器密钥、`Country.mmdb`，生成初始配置与种子订阅 | 未加 `--force` 不覆盖现有配置 |
| `sources` | 读源清单、并发下载（代理优先，失败回退直连） | 不解析节点 |
| `parsing` | YAML / base64 / URI → 统一 node dict | 不判连通性 |
| `sanitize` | 修正 reality short-id、uuid、ss cipher 等 | 不测延迟 |
| `pool` | 解析当天源，与 `base.json` 对比，产出全量池与新增 | 不测网络 |
| `mmdb` | 读取本地 `Country.mmdb`（MaxMind GeoLite2）查询 IP 所属国家码 | 不发起网络请求 |
| `geo` | DNS 解析 + 本地 `Country.mmdb` 离线国别标注（可选回退 `ip-api`） | 不判可用 |
| `net` | TUN 开关、控制探测、TCP 探测、HTTP 抓取 | 不管策略 |
| `tun` | 记录、核对和恢复 TUN 原状态（仅接收显式直连路径，不反查 `bypass`） | 由扫描和验证共用，不推断旁路策略 |
| `bypass` | 免关 TUN 物理网卡探测/Socket 绑定（`IP_UNICAST_IF`/`SO_BINDTODEVICE`）与进程规则直连隔离 | 不修改线上规则或订阅 |
| `core` | 临时内核配置、`-t` 剔除、独立实例启动和控制器 API | 不选节点 |
| `interrupt` | 进程级 Ctrl-C 分发（支持阶段与守护持久钩子）与清理 guard | — |
| `pipeline` | 维护模式、阶段状态、检查点和续跑 | 不绕过 CLI 维护锁 |
| `workers` | 直连会话、旁路选择、TUN 和中断恢复 | 不定义通过标准 |
| `workers/pool` | 临时内核的物理槽位、进程生命周期、跨阶段复用判定、派发与退役统计 | 不将队列下标当作内核编号 |
| `delay` | 区分已测延迟、明确的节点失败及结构化错误（`Indeterminate` / `ControllerFault` / `Cancelled`） | 不决定剔除或回滚 |
| `scan` | 候选组装、TCP → 握手 → 复测 → 并发出口探测 | 不做 HTTPS 合格判定 |
| `verify` | 对同一节点并发请求检查站点，按 `verify.require` 判定 | 不下发 |
| `select` | 底座 / 地区直连 / 手机配额的纯策略 | 不写文件 |
| `build_pc` | 组装订阅、校验、备份、下发、复核、回滚 | 不抓源 |
| `build_phone` | URI、二维码、订阅页、zip 与通用 `clash.yaml` | 不改电脑订阅 |
| `phone_output` | 写入版本目录、切换和解析活动版本 | 版本切换前保留现有 HTTP 产物 |
| `server` | 多线程静态 HTTP 服务（`/shadowrocket-sub.txt`、`/clash.yaml`、`/clash-meta.yaml` 别名与可选令牌鉴权） | 不生成内容 |
| `daemon` | 跨平台单进程守护循环（并发 HTTP 服务 + 周期/每日定时维护 + 日志轮转） | 不长期占用维护互斥锁 |
| `metrics` | 只读汇总单轮或近期运行的阶段耗时、采样计数与两轮差异对比（脱敏输出 JSON） | 不访问控制器或网络 |
| `progress` | 交互终端阶段进度条与并发吞吐实时展示 | 非 TTY 环境自动静默 |
| `status` | 只读汇总、无人值守健康检查（含脱敏 `daemon` 状态快照与进程存活检测） | 不改状态 |
| `ops` | 运行摘要、维护健康判定、手机服务端口检查与安全磁盘清理（`ops/prune`） | 不安装任务 |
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
| `_exit` / `_exit_city` / `_exit_ip` / `_isp` | 经节点查询的真实出口。Cloudflare trace 响应缺少 `loc` 时再查 ip-api |
| `_https_ok` / `_https` | 必需站点是否全部通过 / 本轮实际请求的站点结果 |

### 产物

- `scan.json`：握手或复测取得正延迟的节点。TCP 传输先过端点连通检查，UDP 协议直接
  进入握手。出口查询失败的节点带 `_exit=null`，仍可进入后续抽样。
- `verified.json`：按地区 / UDP / 最快补充抽样的子集，每条带 `_https_ok`；
  `_https_ok=false` 的失败样本也会写入，便于与成功样本对比，下游只取 true。取样地区
  为 `pc.regions`、`phone.regions`、`phone.extra_regions` 的并集；`verify.max_ms`
  只约束地区样本的延迟上限，`verify.top_extra` 控制额外抽样数。`verify.require` 中
  列出的键全部参与判定（默认 gstatic / google / cf），常规模式也只请求这些站点。
  `--diagnostics` 会请求额外站点，判定仍按 `verify.require`。未知键和非法状态码会在
  切换 TUN 前报错。每项 `_https` 记录 `[状态码, 毫秒]` 或 `[0, 错误名]`。临时内核拒绝
  配置时，样本写为 `_https_ok=false` 和 `_https.error="core-rejected"`。

## 运行目录

`fetch` / `maintain` 每次新建 `<paths.data>/runs/<YYYYMMDD-HHMM>/`。读取型命令和 `status`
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
backup/                         旧版运行的备份与事务清单
logs/maintain.log               一键维护的各阶段日志
logs/scan.log / logs/verify.log 分步扫描及验证日志
logs/temp-core.log              主临时内核日志（同一运行先扫描后验证时会覆盖）
logs/temp-core-exit.log         第二个出口内核的运行日志
```

`data/pools/base.json` 是冻结的历史基线。`new.json` 比较完整连接身份，包括凭据和
协议参数，忽略显示名称和流水线元数据。同一地址和端口下的新配置会进入 `new.json`。
流水线只读历史基线，需要替换时可人工审核 `pool.json` 后更新。

下载响应体和 gzip 解码后的内容分别限长，使用固定大小缓冲区写入源目录旁的暂存文件。
文件完成后才原子放入 `sources/`。重名分配按输入顺序完成，与并发请求的完成顺序无关。
构建候选池时，先按文件路径忽略大小写排序，每批最多并行解析 4 个文件，按原顺序校验和去重。
同一连接保留第一条有效记录及其来源。全部源处理完后再加载历史池，复用去重时的连接标识判断新增。
类型统计包含本轮所有唯一配置。候选池输出按原顺序流式写入 JSON，合并池与新增列表共用节点值。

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

正常退出时先关闭本次启动的临时内核，再核对 TUN 恢复结果。`scan` 与 `verify` 的
Ctrl-C 回调先标记取消，再恢复 TUN 并关闭本次启动的临时内核。握手与复测只持有请求客户端，调度新节点、重试和每轮测量前检查取消标志。关闭进程无需等待整批任务释放槽位锁。已发送的请求仍可能短暂在途。
各槽位可并行执行 `-t` 校验和启动轮询。中断回调在退出前等待这些启动任务完成进程回收或将句柄交给槽位，随后关闭槽位中的内核。

扫描与验证共享一次会话内的 DNS 缓存。批量 TCP 探测和受维护锁保护的临时内核都会复核目标地址。域名采用本次解析的首个 IPv4 地址，解析失败或地址不符合公网规则时跳过该节点。数字地址沿用解析模块的公网判定，同时拒绝组播。物理网卡模式先检查原始 Fake-IP 结果，自动回退时清空缓存重新解析。

直连 HTTP 客户端（订阅下载、出口探测、验证）不再先检查后连接：自定义 DNS 解析器在一次查询中完成公网判定并固定结果，解析失败或命中非公网地址即拒绝，从而避免 DNS Rebinding。重定向在每一跳重新校验，被拦截的重定向直接终止；出口探测与验证代理客户端完全禁用自动重定向。

Windows 上，DNS 工作线程将通过地址检查的端点连同原始下标发给 TCP 事件循环。只要有连接在途，循环就以非阻塞方式读取新目标，并使用同一份 WSAPoll 数组等待连接完成。所有目标共用原来的在途上限，按原始下标回填。

握手、出口及验证使用的临时配置将域名固定为本轮核准的地址。显式 TLS 名称和 WebSocket Host 保持原值，缺省时按协议补入原始域名。候选记录和订阅保留域名，用户客户端稍后重新解析的结果不在此次检查范围内。

Windows CLI 对 `scan`、`verify`、`build-pc` 和 `maintain` 使用同一个跨会话互斥锁。
Unix CLI 在同一文件系统命名空间内按有效 UID 锁定 `/tmp/clash-eval-cnodes-<uid>.lock`，锁的位置不随 `XDG_RUNTIME_DIR` 或 `TMPDIR` 改变。
锁覆盖命令全过程，其他进程拿不到锁时退出。持锁后先检查同一数据目录里的
`tun-recovery.json`，并用记录所属的控制器恢复。进程退出后由操作系统释放互斥锁。

### 临时内核

每个临时内核在启动前都预检其控制器端口和代理端口（`direct` 直连路由模式仅监听 TCP HTTP 入站，不占用 UDP 端口）。启动后，每次控制器 API 请求前后
都核对本次子进程仍在运行。关闭时按本次启动取得的进程句柄清理。Windows 上通过进程创建属性将每个临时内核及 `-t` 进程分别放进私有作业对象。只有标准输入和日志句柄在继承清单内。CLI 退出时作业句柄关闭，操作系统回收对应进程。若外层作业不允许嵌套则拒绝启动。TUN 和下发事务仍依靠各自日志恢复。

主临时内核使用 `temp_core.port` / `temp_core.mixed_port`（默认 9099/7893）和
`paths.coretest`（默认 `coretest/`，放置 `Country.mmdb`）。配置需与线上控制器及
代理端口隔离。`scan` 和 `verify` 默认按 `temp_core.routing_mode: auto` 生成 `mode: rule` + `listeners`（`type: http`）+ `IN-USER,uXXXX,<node_name>` + 末尾 `MATCH,REJECT` 兜底的配置（防止未匹配流量直连泄露本机 IP），并使用一次性随机 `secret` 作为入站认证密码；若老内核 `-t` 报非 `proxy N:` 错误或节点名含逗号/换行，则自动回退到传统 `global` 多进程模式。`-t` 报 `proxy N:` 时按
0-based 索引删除并重写配置并重建 `route_users` 映射表，扫描上限 300 次、下发校验 60 次。
`delay` 走 `/proxies/<name>/delay`，只有内核确认的延迟测试失败或超时计为 -1。控制器响应异常或进程退出时，主核停止派发，握手辅助核退回主核。

### 出口探测与验证调度

默认的 `auto` 模式优先使用 `IN-USER` 路由。出口探测和 HTTPS 验证共用一个主内核，无需逐节点切换 `GLOBAL` 或等待 `switch_wait_ms`。在 `maintain` 中，验证阶段会先检查主内核状态和节点身份，符合条件时复用扫描主内核。

- 出口探测的并发上限由 `scan.exit_concurrency` 控制，默认 24，最大 64，`--throughput` 下为 32。
- 验证的并发上限由 `verify.concurrency` 控制，默认 16，最大 48，`--throughput` 下为 24。

`DirectWorkerClient` 在 `CorePool` 内跨出口与验证阶段按 `(mixed_port, secret)` 复用，每次归还与取出都会重置为无凭据 `base`。每个工作线程通过 `reqwest::Proxy::custom` 设置当前节点凭据，未选择节点时本地代理返回 407。出口复核沿用首轮客户端，每次请求仍新建连接。`working_lanes` 按阶段内实际处理过请求的工作槽位去重，复核不会重复计数。

在 `global` 回退模式下，扫描和验证各自按负载启动默认最多 6 个隔离临时内核（最高可配 12 个，`--throughput` 使用 10 个），多个辅助内核并行冷启动。辅助内核只装载主内核接受的待测配置，使用独立临时目录和回环端口。
所有内核共享阶段队列，节点结果写回原下标。启动失败时使用已就绪的内核，辅助内核切换失败时将该节点退回队列。
主内核在所有辅助线程退出后再次排空队列，避免遗漏最后一项。退出和取消时释放全部内核并核对原始 TUN 状态。内核池销毁时逐个确认子进程退出，仅在无法确认退出时额外等待 400 ms。

逐节点 PUT `/proxies/GLOBAL` 切换后，经对应内核的代理端口发请求。mihomo 在新建连接时
应用 GLOBAL，出口探测和 HTTPS 验证都通过 `pool_max_idle_per_host(0)` 禁用连接复用，
使每个节点的请求使用自己的连接。

扫描预算在清洗和按连接身份去重后、TCP 探测前执行。先保留当前订阅候选，再按端点
轮询补充候选。读取最近 16 个目录中 48 小时内的验证结果。每个端点优先选最近一次通过或成功率超过一半的配置，然后从新源补充。在同一
优先级内按日期轮换。若剩余预算连每个端点一条都放不下，最多留出其中五分之一给已选
端点的其他配置。延后节点保持待测状态。`--all` 扫描全池并跳过预算。

TCP 探测和缓存按端点复用。若某个端点首轮连接失败且有近期验证成功的配置，最多额外探测一次。每轮限 64 个端点，并发取 32 与原 TCP 上限中的较小值。沿用本轮 DNS 缓存和公网地址检查。只有重新连接成功才进入握手。`tcp_retries` 和 `tcp_recovered` 记录重测端点数和恢复数，`tcp_ms` 含重测，延迟分位数仅统计首轮。

使用 `IN-USER` 路由、启用复测且握手样本至少 64 个时，完成全部复测的节点可提前探测出口。并发 `width` 取握手、出口并发配置较小值的一半（向下取整），有界队列容量为 `width * 4`；`width` 为零时不开启提前探测，待握手全部完成后顺序进入常规出口探测阶段。队列已满的节点留给常规阶段。按唯一节点名回填首轮结果，失败项统一参加出口复核。排序仍按最快握手时间和原始下标。`overlapped_exits` 统计握手阶段结束前完成的出口请求，`exit_ms` 包括等待在途探测的 `exit_drain_ms`、剩余探测和复核，与握手计时不重叠。

每份已选连接配置独立参与协议握手、出口探测及 HTTPS
抽样。验证使用唯一的临时节点名，结果回写对应原配置。同一节点的 HTTPS 站点可并发
检查，全部请求结束后才切换到下一个节点。在 `global` 模式下，验证内核各自切换 GLOBAL，各自拥有独立端口及代理客户端。辅助内核启动失败时降级，切换失败时将未测节点退回队列。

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
   和复核的延迟测试。备份到 `paths.backup`（空则 `<paths.data>/backups/`）。

事务先保存旧文件和控制器的 mode、TUN、GLOBAL。三份新文件分别在同目录写到临时文件，
刷盘后原子替换。备份目录中的 `apply-journal.json` 保存目标路径、备份路径和控制器
快照。新配置完成热加载和复核后，核对控制器的 `mode=global`、目标 TUN 和 GLOBAL 分组。读回不一致时在 2 秒窗口内重查，未达目标或无法读取则回滚。仅三项都一致才标记 `committed`。复核只接受有效正延迟或已知的节点失败响应。未识别的错误不能作为剔除依据。

任何一步失败时，原子恢复文件、重载旧 runtime，再恢复并核对控制器快照。两个部分都
完成后才写 `restored`。回滚失败或进程被强杀时保留 `pending`，下次
`build-pc`（含 dry-run）或 `maintain` 持锁后重试。恢复会扫描
`<paths.data>/backups/`、`paths.backup`（如已配置）和运行树中的旧版 `backup/`，兼容嵌套运行名。新事务的默认位置与运行目录无关。
同一备份根下若有多笔未完成事务，按目录时间戳从新到旧回滚。同秒创建的事务按数字后缀从大到小恢复，无后缀的最早一笔最后恢复。
恢复前核对控制器、完整目标集合、备份序号与目录、可读性及旧 runtime 格式。新 pending 清单还会核对文件 SHA-256。旧版无摘要或无控制器快照的清单仍必须匹配当前配置的文件集合。任何预检失败都保留 pending，拒绝写盘。

`skip-cert-verify`：解析阶段拒绝带该选项的新节点；已有节点放行，由真实流量验证兜底。

## 手机端

- 只取 `_https_ok` 为布尔值 `true` 且协议在 `PHONE_TYPES`（vless / vmess / trojan / ss / hysteria2）内的节点。
- 配额：`phone.regions`（默认 HK/US/JP）各 `phone.max_per_region`（默认 2）条；
  `phone.extra_regions` 合并后**同样取 `max_per_region` 条**。默认上限 3×2 + 2 = 8。
  按 `_best` 升序，端点去重。
- 产物：固定 6 个核心文件 `index.html`、`shadowrocket-nodes.txt`（明文 URI）、
  `shadowrocket-sub.txt`（base64 订阅内容）、`clash.yaml`（通用 Clash Meta 订阅）、
  `00-subscription.png`、`shadowrocket-qr.zip`，另为每个选中节点写一张 `NN-<type>.png`。
  `server` 同时将 `/clash-meta.yaml` 自动映射到 `clash.yaml`，并附加
  `profile-update-interval: 24` 与 `Content-Disposition` 响应头。
- 每轮先写入独立版本目录并刷盘，再原子替换 `.cnodes-current` 指针。`serve` 每个请求
  只解析一次活动版本。`.cnodes-current`、`.cnodes-generations` 与 `.cnodes-token` 仅供本机使用，
  禁止 HTTP 访问；启用 `phone.token`（含 `auto` 模式）时订阅、二维码与页面路径前缀为 `/<token>/`。
- 订阅 URL 的主机与端口来自 `phone.host`（`auto` 时按 192.168 / 10 / 172 网段探测，
  优先 192.168，兜底 127.0.0.1）与 `phone.port`；`serve --port` 只改监听地址，
  与 `phone.port` 不一致时已有二维码可能不可用。
  `daemon` 将本轮启动确定的发布目录、令牌和实际监听端口传给每次维护，
  因此新发布的二维码与 HTTP 服务使用相同的访问参数。

## 无人值守

`maintain` 创建运行目录后将 `status`、`apply`、`pc_applied`、起止时间、各阶段状态及
耗时、错误、节点计数写到 `<run>/summary.json`。`recover` 阶段先恢复遗留的 TUN 状态，
再恢复中断的下发事务。阶段报错时也写摘要，并通过 `failed_stage` 记录失败位置。

`status` 按运行目录由新到旧检查摘要，到最近一次成功维护为止。健康告警包括：

- 没有成功摘要，最近成功摘要的完成时间无法解析，或已超过 `ops.max_age_hours`。
- 最近一份摘要为 `failed`，或检查到损坏的摘要。
- 在最近成功维护之后，检查到带 `logs/maintain.log` 的运行没有完成摘要。
- 存在待恢复的 TUN 状态或电脑事务，或最新维护仍标记为运行中。
- `phone.port` 无监听、活动订阅缺失或本机 HTTP 返回与活动文件不一致。
- 控制器无法访问或电脑订阅读取失败。

维护过程直接复用验证结果完成两端构建，并从各阶段统计生成摘要。单独执行构建命令时从运行目录读取验证文件。HTTP 服务保持自己的日志目标，维护切换日志时不会改变访问日志的去向。

预览维护不刷新健康检查。手动阶段记录与维护摘要分开保存。检查点续跑的输入约束见 [运维手册](RUNBOOK.md#维护模式和续跑)。

`status --check` 在上述无人值守检查中有告警时返回非零。

`pc_applied` 记录本次维护的电脑下发状态；`ops install` 默认只更新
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
| 主临时内核起不来 | 中止该轮、关闭本次启动的进程、恢复 TUN |
| 辅助出口内核启动或切换失败 | 保留其他健康实例，退回未完成任务，记录回退原因 |
| 订阅为空或分组全部失效 | 取消写入，不触碰线上文件 |
| 订阅写入后热加载失败 | 回滚三个文件并重新加载旧配置 |
| `--apply` 进程被强杀/断电 | 留下 pending 事务；下次 build-pc/maintain 自动恢复文件与旧 runtime |
| 复核发现死节点 | 从订阅与所有分组剔除后二次下发 |
| 手机端无合格节点 | 报错退出，不覆盖旧产物 |

不变量：下发新配置前必须备份并显式传入 `--apply` 或 `maintain --publish both`；未完成事务允许在预览前自动
恢复旧配置。终端节点必须有 `_https_ok`（电脑历史链路节点参与全量复核）。
未启用令牌时订阅 path 固定为 `/shadowrocket-sub.txt` 与 `/clash.yaml`，启用 `phone.token` 后为 `/<token>/shadowrocket-sub.txt` 与 `/<token>/clash.yaml`。

## 扩展点

- 新协议：`parsing::TYPES`、URI 解析、`parsing::is_valid` 必填字段、`sanitize::clean_node`、
  `build_phone::builder_for`、`select::PHONE_TYPES` 与 `select::BASE_RANK` 全部同步。
- 新源：追加到 `config/sources.txt`，无需改代码。所有源（含 proxypool / 聚合项目）
  只提供候选，必须重新 `pool → scan → verify`；入口清单与边界见 [SOURCES.md](SOURCES.md)。
- 地区 / 配额 / 阈值：改 `config/settings.yaml`（键表见 RUNBOOK）。
- 验证站点：先改 `verify.rs` 的 CHECKS，再改 `verify.require`。

## 阶段边界和可观测性

维护在关闭 TUN 之前执行 `candidates` 阶段。握手与复测共享有界线程池，空闲线程可提前复测，最终按延迟和原始下标排序。
出口与验证使用有物理编号的内核列表。每个实例独立检查进程存活和配置身份。辅助核失败仅退回未完成任务，失败后的实例不再接单。
scan 分离预算、端点缓存、握手与复测、出口调度。辅助内核切换失败后，本阶段余下各轮不再派发给它。
verify 分离抽样、站点检查和节点调度，整组重试仅保留最后一次结果。控制器直连客户端与节点代理客户端保持分离。
pipeline/checkpoint 管理续跑指纹和版本，ops/health 汇总恢复风险，metrics 只输出已知统计字段。
对应连接的原始身份键只在内存中比较。SHA-256 用于检测意外变动，不提供签名认证。
