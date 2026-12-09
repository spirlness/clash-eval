# 架构

## 目标与非目标

目标：把"抓免费节点 → 筛出真能用的 → 双端下发"做成一条可重复、可检查、
可回滚的流水线；每一步都有落盘证据，失败不会破坏正在使用的网络。

非目标：不做节点托管、不做协议实现、不做长期节点存储服务。免费源本身不稳定，
流水线接受"当天有效"，不承诺节点长期可用。

## 分层

```
┌─────────────────────────────────────────────┐
│ CLI (cnodes/cli.py)                          │
│ fetch / pool / geo / scan / verify /         │
│ build-pc / build-phone / serve / status      │
└───────────────┬─────────────────────────────┘
                │
┌───────────────▼─────────────────────────────┐
│ 编排层                                       │
│ scan.py  verify.py  build_pc.py  build_phone │
│ pool.py  geo.py     maintain(cli)            │
└───────────────┬─────────────────────────────┘
                │
┌───────────────▼─────────────────────────────┐
│ 领域层                                       │
│ parsing.py  sanitize.py  select.py           │
└───────────────┬─────────────────────────────┘
                │
┌───────────────▼─────────────────────────────┐
│ 基础设施                                     │
│ net.py（TUN/探测/HTTP） core.py（临时内核）   │
│ sources.py（下载） state.py（运行目录）       │
│ config.py  util.py                           │
└─────────────────────────────────────────────┘
```

依赖方向只能向下：编排层可以调用领域层和基础设施，基础设施不反向依赖编排层。
`select.py` 不碰网络，`parsing.py` 不碰文件系统以外的状态，便于单测。

## 模块职责

| 模块 | 职责 | 不做什么 |
| --- | --- | --- |
| `sources.py` | 读源清单、并发下载、gzip 解压 | 不解析节点 |
| `parsing.py` | 识别 YAML/base64/URI，统一成 node dict | 不做连通性判断 |
| `sanitize.py` | 修正 reality short-id、uuid、ss cipher 等 | 不测延迟 |
| `pool.py` | 解析当天源，与 `base.json` 对比，产出全量池与新增 | 不测网络 |
| `geo.py` | 域名解析 + ip-api 批量国别 | 不判断节点可用 |
| `net.py` | TUN 开关、控制探测、TCP 探测、HTTP 抓取 | 不管业务策略 |
| `core.py` | 临时内核配置、`-t` 逐条剔除、启动、delay API | 不选节点 |
| `scan.py` | 候选组装、TCP→握手→复测→出口 | 不做真实流量验证 |
| `verify.py` | 真实 HTTPS 三站验证 | 不下发 |
| `select.py` | 底座/地区直连/手机配额策略 | 不写文件 |
| `build_pc.py` | 组装订阅、校验、备份、下发、复核、回滚 | 不抓源 |
| `build_phone.py` | URI 编码、二维码、订阅页、zip | 不改电脑订阅 |
| `server.py` | 静态 HTTP 服务 | 不生成内容 |
| `status.py` | 只读汇总 | 不修改任何状态 |

## 数据契约

### 节点（node）

与 mihomo `proxies` 项一致，另加下划线开头的流水线元数据（下发前剥离）：

| 字段 | 含义 |
| --- | --- |
| `type/server/port/uuid/password/...` | 协议字段 |
| `_src` | 来源文件，如 `src:peasoftNMW` |
| `_why` | 进入扫描的原因：`new` / `udp` / `reality` / `sub` / `geo` |
| `_srv_cc` | 服务器所在国（`geo` 命令标注） |
| `_tcp_ms` | TCP 建连耗时 |
| `_rounds` | 各轮 delay 结果 |
| `_best` | 多轮最小延迟（ms） |
| `_ip` | 服务器解析出的 IP |
| `_exit/_exit_city/_exit_ip/_isp` | 通过节点访问 Cloudflare trace 得到的真实出口（失败时用 ip-api 兜底） |
| `_https_ok` | 三站真实流量是否全过 |
| `_https` | 各站 `[status, ms]` 或错误名 |

### `scan.json`

`build_candidates` 的并集去重后，经 TCP/握手/复测/出口四道筛选的节点列表。
可能包含 `_exit=None`（出口查询失败但延迟可用），由 `verify` 再筛。

### `verified.json`

`scan.json` 中按地区/UDP/最快补充抽样的子集，每条都带 `_https_ok`。
`build-pc` 和 `build-phone` 只信任 `_https_ok=true`；失败样本保留在文件里，
便于对比"为什么没选它"。

## 运行目录

每次 `fetch` / `maintain` 创建 `data/runs/<YYYYMMDD-HHMM>/`：

```
sources/            原始源文件
sources.txt         本次使用的源清单快照
pool.json           全量池（base + 当天新增）
new.json            当天新增端点
pool-stats.json     解析统计
tcp-cache.json      端点→TCP 延迟缓存
scan.json           扫描结果
verified.json       验证结果
pc-preview.yaml     电脑订阅预览（永远可生成）
work/               临时内核配置与 -t 检查文件
logs/               各命令日志
```

命令默认取最新的运行目录；`--run <名称>` 可复现旧结果。`pool` 可重复执行，
产物覆盖同名文件，不修改 `base.json`。

## 扫描与验证的 TUN 生命周期

```
prev = GET /configs → tun.enable
PATCH tun.enable=false
sleep 1.5s
control_probe(1.2.3.4:443) < 1500ms ? 中止
... TCP / 临时内核 / 出口 ...
finally:
    core.close()
    PATCH tun.enable=prev
```

关键点：

1. `prev` 是**读取**的，不是硬编码 `true`；用户主动关 TUN 时不会被强行打开。
2. 控制探测是"真的直连了吗"的唯一证据；探测失败立即恢复并退出。
3. `finally` 覆盖异常与 Ctrl-C；若进程被强杀，`status` 会显示 TUN 状态，
   按 RUNBOOK 手动恢复。

## 临时内核

- 独立工作目录 `coretest/`（需 `Country.mmdb`）。
- 控制端口 9099、混合端口 7893，避开线上的 9097/7897。
- `-t` 校验循环：内核报 `proxy N:` 时按索引删除并重写配置，直到通过；
  扫描阶段最多 300 次，正常几十次内收敛。
- 启动后轮询 `/version`（最长 60s），失败时把内核日志尾部抛给调用方。
- `delay` 走 `/proxies/<name>/delay`；失败表现为 HTTP 408，统一折成 -1。

## 电脑订阅组装策略

输入：`verified.json`（`_https_ok`）+ 当前线上订阅。

1. 旧节点：链路节点保留；底座/直连仅当端点仍存活时保留（底座还要求 ≤800ms）。
2. 底座：从存活节点中按 `hysteria2/tuic > vless > trojan` 排序，补到 4 个，
   同服务器只取一个，延迟上限 3500ms。
3. 直连：对 `pc.regions` 每个地区，最多补 3 条 ≤4000ms 的新节点，
   排除已存在端点/底座端点，命名 `CCnn-<type>-direct-<秒>s`。
4. 分组：`精选节点`（select，含各自动组、直连、链路、DIRECT）、
   `自动优选`（url-test 全部）、`US/JP/HK 自动`（`pc.group_regions`）、
   `链路底座`（url-test 底座）。
5. `-t` 校验通过后写预览；`--apply` 时备份 → 写订阅/profile → 热加载 →
   全量 delay 复核 → 剔除失败 → 再热加载 → GLOBAL 指向 `⚡ 自动优选`。

失败回滚：写文件或热加载抛异常时，从备份恢复三个文件，并尝试把旧 runtime
重新 PUT 回控制器。

**关于 skip-cert-verify。** 池解析阶段拒绝带 `skip-cert-verify` 的新节点（免费源
里常见的降级配置）；已有订阅里的这类节点仍允许参与扫描（当前香港底座就是），
最终由真实流量验证兜底。这样既不扩大不安全面，也不会因为严格过滤自断链路。

## 手机端策略

- 只取 `_https_ok` 且协议在 vless/vmess/trojan/ss/hysteria2 内。
- 配额：`phone.regions`（默认 HK/US/JP）各 2 条，`extra_regions` 合并 2 条；
  按 `_best` 升序，端点去重。
- 输出 `shadowrocket-nodes.txt`（明文 URI）与 `shadowrocket-sub.txt`
  （base64），后者就是订阅 URL 的内容。
- 订阅 URL 的主机在 `phone.host=auto` 时动态探测局域网 IP，优先 `192.168.*`。

## 失败模式与不变量

| 失败 | 行为 |
| --- | --- |
| 某源 404/超时 | 记录并跳过，其余源继续 |
| 节点字段非法 | `parse` 阶段拒绝；`-t` 阶段再兜底剔除 |
| TUN 关不掉/仍拦截 | 立即中止并恢复原状态 |
| 临时内核起不来 | 关闭进程、恢复 TUN、保留日志 |
| 订阅写入后热加载失败 | 回滚三个文件并重新加载旧配置 |
| 复核发现死节点 | 从订阅与所有分组中剔除后二次下发 |
| 手机端没有合格节点 | 报错退出，不覆盖旧产物 |

不变量：

- `build-pc` 不带 `--apply` 绝不写线上路径。
- 任何会改线上配置的路径都先备份。
- 下发给终端的节点必须 `_https_ok=true`（电脑端链路节点除外，它们是历史保留项，
  但会参与全量复核）。
- `output/` 的订阅 URL 路径固定为 `/shadowrocket-sub.txt`，换目录不换 URL。

## 扩展点

- 新协议：在 `parsing.PARSERS` 加 URI 解析，在 `sanitize.clean_node` 加字段清洗，
  在 `build_phone.BUILDERS` 加 URI 输出。
- 新源：追加到 `config/sources.txt`，无需改代码。
- 新地区：改 `pc.regions` / `phone.regions`；需要独立自动分组时加
  `pc.group_regions`。
- 新筛选条件：`verify.CHECKS` 与 `verify.require` 配置。
