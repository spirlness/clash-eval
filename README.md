# clash-eval

个人免费节点流水线：从公开订阅源抓取节点，经过直连扫描和**真实流量验证**，
分别下发到电脑端 Clash Verge 和手机端 Shadowrocket。

当前线上状态（2026-12-09 维护后）：

- 电脑订阅：30 个节点，6 个分组（精选 / 自动优选 / 美 / 日 / 港 / 链路底座）
- 手机订阅：6 条真实流量验证通过的直连节点（HK×2、US、JP、SG、NL）
- 手机订阅地址：`http://192.168.0.100:59192/shadowrocket-sub.txt`

免费节点变化极快，这套流水线的价值不在"一次抓到多少"，而在**每天可重复地**
筛掉假节点、保留能用的，并且出错时可回滚。

## 目录结构

```
clash-eval/
├── cnodes/                 # 流水线 Python 包（唯一代码来源）
│   ├── cli.py              # 命令行入口
│   ├── config.py           # 配置加载
│   ├── sources.py          # 源下载
│   ├── parsing.py          # YAML/base64/URI 统一解析
│   ├── sanitize.py         # 节点字段清洗（reality/uuid/ss…）
│   ├── pool.py             # 候选池合并
│   ├── geo.py              # 服务器国别标注（按国家筛节点用）
│   ├── net.py              # TUN / 控制探测 / TCP 探测 / HTTP
│   ├── core.py             # 临时 mihomo 内核（-t 校验、延迟测试）
│   ├── scan.py             # 直连扫描
│   ├── verify.py           # 真实流量验证
│   ├── select.py           # 选点策略（电脑/手机）
│   ├── build_pc.py         # 电脑订阅构建与下发
│   ├── build_phone.py      # 手机二维码/订阅生成
│   ├── server.py           # 订阅 HTTP 服务
│   ├── status.py           # 一屏状态
│   └── _vendor/segno/      # 内置二维码库（BSD-3-Clause）
├── config/
│   ├── settings.yaml       # 本机配置（含密钥，勿外发）
│   ├── settings.example.yaml
│   └── sources.txt         # 源清单：名称<TAB>URL
├── data/
│   ├── runs/<时间戳>/      # 每次运行的源、池、扫描、验证、预览
│   └── pools/base.json     # 历史基础池（增量对比用）
├── output/shadowrocket/    # 手机端产物（HTTP 服务根目录）
├── coretest/               # 临时内核工作目录（Country.mmdb）
├── docs/                   # 架构与运维文档
└── legacy/                 # 旧脚本与旧数据归档（只读参考）
```

`data/`、`output/`、`legacy/`、`coretest/` 都是运行数据，不进入版本管理。

## 快速开始

依赖：Python 3.11+、PyYAML。二维码库已内置，无需安装。

```powershell
# 1. 配置（仅首次部署；已有 settings.yaml 时不要覆盖）
copy config\settings.example.yaml config\settings.yaml
# 填写 clash.secret、订阅/profile/runtime 路径、备份目录

# 2. 自检
.\cnodes.cmd status

# 3. 分步维护（推荐先跑前四步，确认结果再下发）
.\cnodes.cmd fetch
.\cnodes.cmd pool
.\cnodes.cmd scan
.\cnodes.cmd verify
.\cnodes.cmd build-phone
.\cnodes.cmd build-pc            # dry-run，只写 data/runs/<run>/pc-preview.yaml
.\cnodes.cmd build-pc --apply    # 确认后写线上并热加载

# 或者一次跑完（耗时长，末尾 build-pc 默认仍为 dry-run）
.\cnodes.cmd maintain
.\cnodes.cmd maintain --apply
```

也可以直接 `F:\conda\python.exe -m cnodes <命令>`。

## 命令一览

| 命令 | 作用 | 主要产物 |
| --- | --- | --- |
| `fetch` | 下载 `config/sources.txt` 全部源 | `data/runs/<run>/sources/` |
| `pool` | 解析源，合并历史池，算出当天新增 | `pool.json`、`new.json` |
| `geo --country HK` | 标注服务器国别，为按国家扫描做准备 | `pool-geo.json` |
| `scan` | TCP 探测 → 临时内核握手 → 复测 → 出口 | `scan.json` |
| `verify` | gstatic/google/cloudflare 真实请求 | `verified.json` |
| `build-pc` | 组电脑订阅；默认 dry-run | `pc-preview.yaml` |
| `build-pc --apply` | 备份、写订阅、热加载、复核、剔除 | 线上订阅 + 备份 |
| `build-phone` | 生成 URI、二维码、订阅页、zip | `output/shadowrocket/` |
| `serve` | 启动局域网订阅服务 | `http://<LAN>:59192/` |
| `status` | 运行目录、订阅、控制器、服务状态 | 屏幕输出 |
| `maintain` | 串起完整流程 | 同各步骤 |

通用参数：`--run <名称>` 指定运行目录，默认最近一次。`build-pc --apply` 之外的
命令都不会修改线上 Clash 订阅。

## 数据流

```
config/sources.txt
      │ fetch
      ▼
data/runs/<run>/sources/        原始 yaml / base64 / URI 列表
      │ pool（解析、去重、与 base 对比）
      ▼
pool.json（全量）  new.json（当天新增）
      │ scan
      │   ├─ TUN 关闭 + 控制探测（确认真的直连）
      │   ├─ TCP 端口探测（200 并发）
      │   ├─ 临时 mihomo 内核（9099/7893）握手 + 两轮复测
      │   └─ 逐节点 Cloudflare trace 查真实出口（ip-api 兜底）
      ▼
scan.json                       可用节点 + 延迟 + 出口国
      │ verify（TUN 关闭，逐节点真实 HTTPS）
      ▼
verified.json                   只有 _https_ok=true 才允许下发
      │
      ├─ build-pc ──► 线上订阅 / Clash Verge profile / 运行时
      └─ build-phone ──► output/shadowrocket/（二维码 + base64 订阅）
```

## 关键设计

**为什么要关 TUN。** Clash 的 TUN 会接管本机所有流量，节点"直连"测出来其实是
走了代理，数据全假。扫描/验证前先 `PATCH /configs {"tun":{"enable":false}}`，
再用 `1.2.3.4:443` 控制探测确认耗时 ≥1.5s；结束后按**原始状态**恢复。

**为什么要临时内核。** 候选节点不能塞进正在使用的 Clash（会打断用户网络，且
一个坏节点会让整份配置加载失败）。临时内核用独立端口 9099/7893，`-t` 校验时
逐条剔除内核拒绝的节点，测完即销毁。

**为什么必须真实流量验证。** 免费节点大量"握手 200ms、一用就断"。只有
`gstatic 204 + google 204 + cloudflare 200` 全过才标记 `_https_ok`；
GitHub 只做参考（可能限流 403）。手机端只取 `_https_ok`。

**电脑订阅的两层结构。** 4 个健康底座（`hysteria2/tuic` 优先）组成
`🧱 链路底座`，其余节点通过 `dialer-proxy` 挂在底座上；地区直连节点单独保留。
重建时只保留"端点仍存活"的旧节点，再补每地区最多 3 条新直连。

**安全默认值。** `build-pc` 默认 dry-run；`--apply` 前自动备份订阅、profile、
runtime 到 `paths.backup`；写入失败自动回滚。扫描/验证无论成功失败都会恢复 TUN。

## 产物说明

- `data/runs/<run>/`：一次运行的完整证据链（源、池、扫描、验证、日志、预览）。
- `output/shadowrocket/index.html`：二维码页面，顶部是整包订阅码。
- `output/shadowrocket/shadowrocket-sub.txt`：base64 节点列表，Shadowrocket
  通过 URL 导入的就是它。
- `legacy/`：历史脚本与旧数据，只用于追溯，不会被新代码引用。

## 文档

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)：模块边界、数据契约、选点策略
- [docs/RUNBOOK.md](docs/RUNBOOK.md)：日常运维、故障处理、回滚

## 注意

- `config/settings.yaml` 含 Clash 控制器密钥；`data/` 与 `output/` 含节点凭据。
  不要把这三处内容发到公开仓库或聊天工具。
- 本项目只处理公开订阅源里的节点，不提供、不托管任何代理服务。
