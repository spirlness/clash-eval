# 运维手册

## 日常节奏

免费节点寿命通常以天计。建议：

- **每天一次**：`fetch → pool → scan → verify → build-phone`，确认手机端始终有
  可用节点。
- **每 1–3 天**：在 verify 结果满意时 `build-pc --apply`，替换电脑端。
- **每周**：看一眼 `status` 与 `data/runs` 体积，清理过旧运行目录。

## 一次完整维护

```powershell
cd F:\Documents\clash-eval
.\cnodes.cmd fetch
.\cnodes.cmd pool
.\cnodes.cmd scan
.\cnodes.cmd verify
.\cnodes.cmd build-phone
.\cnodes.cmd build-pc              # 先看预览
.\cnodes.cmd build-pc --apply      # 确认后下发
```

每步都会打印运行目录。中断后可从下一步继续，默认使用最近一次运行目录；
需要复现旧结果时加 `--run 20261209-1430`。

`scan` 需要 Clash 控制器可用来关闭 TUN；`verify` 同理。两者结束都会恢复 TUN
的原始状态。`build-pc --apply` 需要 Clash Verge 正在运行（热加载走 9097）。

一次完整扫描的参考耗时：TCP 约 1–3 分钟（取决于候选量），握手+复测 5–15 分钟，
出口查询约每节点 1.4 秒，真实流量验证约每节点 5–8 秒。

## 只更新手机端

```powershell
.\cnodes.cmd verify
.\cnodes.cmd build-phone
```

`build-phone` 直接写 `output/shadowrocket/`，不需要重启服务；手机刷新订阅即可。
生成前会清掉旧的 `NN-*.png` 与 `00-subscription.png`，其他文件不动。

## 下发电脑端与回滚

下发：

```powershell
.\cnodes.cmd build-pc --apply
```

它会依次：备份 → 写订阅与 profile → 热加载 → 全量延迟复核 → 剔除失败 →
再次热加载 → 把 GLOBAL 指向 `⚡ 自动优选`。

备份目录：`C:\Users\Administrator\.claude\backups\clash-verge-maint-<时间戳>\`，
包含订阅、profile、runtime 三个文件。

回滚（任选其一）：

1. 在 Clash Verge 里重新导入/切换配置（最直观）。
2. 手动覆盖三个文件后重启 Clash Verge：

```powershell
$bk = "C:\Users\Administrator\.claude\backups\clash-verge-maint-20261209-160000"
copy "$bk\clash-free-selected-20261207.yaml" "C:\Users\Administrator\ClashSubscriptions\free-selected-20261207\clash-free-selected-20261207.yaml"
copy "$bk\RgXZpmUhRPwd.yaml" "C:\Users\Administrator\AppData\Roaming\io.github.clash-verge-rev.clash-verge-rev\profiles\RgXZpmUhRPwd.yaml"
copy "$bk\clash-verge.yaml" "C:\Users\Administrator\AppData\Roaming\io.github.clash-verge-rev.clash-verge-rev\clash-verge.yaml"
```

## 订阅 HTTP 服务

```powershell
.\cnodes.cmd serve
```

订阅服务已在运行时，先停掉旧进程（任务管理器或原终端 Ctrl-C），否则端口会被占用。
默认服务 `output/shadowrocket/`、监听 `0.0.0.0:59192`，启动后会打印：

- 订阅地址：`http://<局域网IP>:59192/shadowrocket-sub.txt`
- 二维码页：`http://<局域网IP>:59192/index.html`

检查端口：

```powershell
netstat -ano | findstr 59192
```

## 常见故障

### 扫描后网络异常 / 怀疑 TUN 没恢复

先看状态：

```powershell
.\cnodes.cmd status
```

`tun=False` 但你需要 TUN 时，在 Clash Verge 界面打开「TUN 模式」即可。
流水线的 `finally` 会按原状态恢复；只有进程被强杀（任务管理器结束进程、断电）
才可能留下中间状态。

### 控制器 401 / 不可达

- 401：`config/settings.yaml` 的 `clash.secret` 与 Clash Verge 的
  「外部控制器」密钥不一致。
- 不可达：Clash Verge 没启动，或 `clash.controller` 端口不是 9097。

```powershell
.\cnodes.cmd status
```

### 二维码页打不开 / 手机导入失败

按顺序排查：

1. `status` 看端口是否监听、订阅 URL 里的 IP 是否是当前局域网 IP。
2. 手机与电脑是否同一 Wi-Fi；Windows 防火墙是否放行 `cnodes.exe`。
3. 电脑 IP 是否变化。本项目已在路由器上把电脑 MAC 绑定到 `192.168.0.100`；
   若换了路由器/网卡，需要重新绑定，或把 `phone.host` 改成固定 IP。
4. 重新生成产物：`.\cnodes.cmd build-phone`，再扫新二维码。

### 电脑端大量节点失败

1. `status` 看 `mode` 是否 global、TUN 是否符合预期、GLOBAL 指向哪个组。
2. 免费节点集体失效是常态，重新跑 `scan → verify → build-pc --apply`。
3. 若只剩底座可用，说明当天直连质量差；手机端仍可用底座节点。

### 内核拒绝某节点

`scan`/`verify` 会打印 `剔除 #N ...`，`build-pc` 会打印
`剔除内核拒绝节点 <名称>`。这是正常的兜底，不需要手工修；若某类节点被大量
拒绝，检查 `sanitize.rs` 是否缺少该协议的字段规则。

### 磁盘占用

`data/runs` 每次约 20–40MB（源文件为主），`legacy/newscan` 约 137MB。
确认不再需要后可整体删除旧运行目录：

```powershell
Get-ChildItem data\runs | Where-Object { $_.Name -lt "20261201" } | Remove-Item -Recurse
```

`legacy/` 只用于追溯，确认无误后可整体移走或删除。

## 改配置

编辑 `config/settings.yaml` 后直接生效，无需重启：

- 地区与配额：`pc.regions`、`pc.direct_per_region`、`phone.regions`、
  `phone.max_per_region`
- 底座数量与阈值：`pc.max_bases`、`pc.base_max_ms`
- 真实验证门槛：`verify.require`（默认三站全过）
- 并发与超时：`scan.*`、`fetch.*`
- 订阅端口/固定 IP：`phone.port`、`phone.host`

改完跑一次 `.\cnodes.cmd build-pc`（dry-run）确认配置仍能通过 `-t`。

## 从零重建

1. 安装 Rust 1.85+ 工具链与 Clash Verge（自带 mihomo 内核），然后构建：
   `cargo build --release --manifest-path rust\Cargo.toml`。
2. 把 `coretest/Country.mmdb` 放好（可从 Clash Verge 安装目录复制）。
3. 复制 `config/settings.example.yaml` 为 `config/settings.yaml`，填：
   - `clash.exe`、`clash.controller`、`clash.secret`
   - `clash.subscription`（线上订阅文件）
   - `clash.profile`、`clash.runtime`（Clash Verge 的 profile 与运行时配置）
   - `paths.backup`
4. `.\cnodes.cmd status` 应能看到订阅、控制器、手机端三块信息。
5. `.\cnodes.cmd fetch` 开始第一次抓取。

## 维护检查清单

- [ ] `status` 三块都正常（订阅可读、控制器可达、端口监听）
- [ ] `verify` 通过数 ≥ 手机配额总和（默认 6）
- [ ] `build-phone` 输出的节点均来自 `verified.json` 的 `_https_ok`
- [ ] `build-pc` 预览的节点数、分组数与预期一致
- [ ] `--apply` 后 `status` 的 `GLOBAL` 指向 `⚡ 自动优选`
- [ ] 备份目录存在且包含三个文件
