# 候选源与 proxypool 类项目

本项目只有一种“源”：**候选源**。任何源（公开订阅、聚合项目、proxypool 输出）
都只负责提供候选节点；能否下发只由本项目的 `scan` → `verify` 结果决定。
proxypool 类项目即使已经做过测活，也只当作**预筛选建议**，不当作可信结果。

## 已接入的 proxypool / 聚合类项目

| 项目 | 入口 | `config/sources.txt` 中的名称 | 说明 |
| --- | --- | --- | --- |
| `snakem982/proxypool` | `source/clash-meta-2.yaml` | `snakem982` | Clash 产物 |
| `snakem982/proxypool` | `source/v2ray-2.txt` | `snakem982_uri` | URI/base64 产物，与 YAML 互补 |
| `yy1588133/proxy-pool` | `clash.yaml` | `yy1588` | Clash 产物 |
| `yy1588133/proxy-pool` | `v2ray.txt` | `yy1588_uri` | URI/base64 产物，与 YAML 互补 |
| `chengaopan/AutoMergePublicNodes` | `list.yml` | `chengaopan` | 自动合并公开节点 |
| `Mahdibland/V2RayAggregator` | `sub/sub_merge_yaml.yml` | `mahdi` | 聚合 YAML |
| `Mahdibland/V2RayAggregator` | `sub/sub_merge.txt` | `mahdi` | 同名 URI 源，下载时分配独立文件名 |
| `peasoft/NoMoreWalls` | `list.yml` | `peasoft` | 聚合 YAML |
| `anaer/Sub` | `clash.yaml` | `anaer` | 聚合 YAML |
| `ermaozi/get_subscribe` | `subscribe/clash.yml` | `ermaozi` | 聚合 YAML |
| `ripaojiedian/freenode` | `clash` | `ripaojiedian` | 聚合 YAML |
| `Barabama/FreeNodes` | `nodes/freeclashnode.yaml`、`nodes/clashnode.yaml` | `barabama1`、`barabama2` | 聚合 YAML |
| `learnLi/free-nodes` | release 资产 `list.meta.yml`、`list.meta.us.yml` | `learnli`、`learnli_us` | 聚合 YAML |
| `Leechuihui/FreeHarbor` | `sub/all.txt` | `freeharbor` | URI 列表 |
| `735754647/Free-Nodes` | GitHub Pages 上的 `clash.yaml` | `free_nodes_735` | Mihomo 测速后的候选 YAML。[上游说明](https://github.com/735754647/Free-Nodes) |
| `TelegaVPN/free-vpn-keys` | `sub/clash/all.yaml` | `telegavpn_all` | 多地区候选 YAML。[上游说明](https://github.com/TelegaVPN/free-vpn-keys) |
| `noahclanman/free-xray-gcp` | `output/all/configs_base64.txt` | `xray_verified` | 每 30 分钟重建；经过真实 HTTP 代理请求的候选。[上游说明](https://github.com/noahclanman/free-xray-gcp) |
| `0xRadikal/Free-v2ray-Configs` | `fast/clash.yaml` | `radikal_fast` | 多轮实测且上游延迟较低的候选。[上游说明](https://github.com/0xRadikal/Free-v2ray-Configs) |
| `0xRadikal/Free-v2ray-Configs` | `google/clash.yaml` | `radikal_google` | 经过上游 Google 服务检查的候选，覆盖较低延迟集合以外的配置。 |
| `iampedii/whitedns-sub` | `base64.txt` | `whitedns` | 上游按连通率和独特节点贡献筛选的 URI 集合。[上游说明](https://github.com/0xRadikal/Free-v2ray-Configs/blob/main/scripts/sources.py) |
| `Danialsamadi/v2go` | `AllConfigsSub.txt` | `v2go` | 上游经过连通率和独特节点贡献评估的 URI 集合。 |
| `mahsanet/MahsaFreeConfig` | `mci/sub_1.txt`、`mtn/sub_1.txt` | `mahsanet_mci`、`mahsanet_mtn` | 两个当前有效的 URI 清单。[上游说明](https://github.com/mahsanet/MahsaFreeConfig) |
| `LalatinaHub/LatinaSub` | `result/sub` | `latina_sub` | 上游经过连通率和独特节点贡献评估的 URI 集合。 |

同一项目同时提供 YAML 与 URI 时，可以拉取两种格式，因为各自保留的字段可能不同。
`pool` 按完整连接身份合并等价配置。同一地址使用不同凭据或协议参数时，各配置可独立送测。

## 边界

- 作为候选来源。是否通过验证由本项目的 `verify.require` 和 `verified.json` 中布尔
  `_https_ok` 的结果判定。
- 不直接下发：`build-pc` / `build-phone` 不读取 proxypool 的结论，只读本项目的
  扫描/验证结果。
- **HTTP 代理 IP 池不是本项目的节点源**：`jhao104/proxy_pool`、`Python3WebSpider/ProxyPool`
  等产出的是 HTTP 代理 `IP:port`，由自己的 Web UI/API 发布，没有订阅文件。Clash/mihomo
  本身支持 `type: http`，但本项目的 `parsing::TYPES`、`sanitize`、`select` 与
  `build-phone::builder_for` 都不含该类型，写进清单只会在 `pool` 被静默过滤；且这类
  代理寿命以分钟计、多为无主明文代理，不适合作为下发节点，不要加入 `config/sources.txt`。
- 只读上游：不在本项目里运行 proxypool 服务，也不依赖其 Web UI/API；只拉取其
  公开产物文件。

## 新增一个候选源

在 `config/sources.txt` 追加一行，名称与 URL 之间使用 Tab。

```text
my_pool	https://example.com/clash.yaml
```

按日期归档发布的公开源可使用动态日期占位符（`{YYYY}`、`{MM}`、`{DD}`、`{YYYYMMDD}`）及前推天数偏移（`{<TOKEN>:-<N>d}`，支持 `0` 到 `30` 天）：

```text
daily_sub	https://example.com/uploads/{YYYY}/{MM}/{YYYYMMDD}.yaml
daily_prev	https://example.com/uploads/{YYYY:-1d}/{MM:-1d}/{YYYYMMDD:-1d}.yaml
```

要求：

1. URL 返回 Clash/mihomo YAML、base64 订阅或 URI 列表之一（解析器自动识别）。
2. 不把需要登录、带个人凭据或一次性 token 的地址写进源清单。
3. 新增后跑一次 `fetch → pool → scan → verify`；不要跳过验证直接下发。

下载结果可查 `<run>/sources.index.json`。同名源按清单顺序取得独立文件名，可以对照
`<run>/sources.txt` 找到对应条目。默认每源响应体上限 8 MiB，解码后内容上限 16 MiB。
配置键和故障处理见 [运维手册](RUNBOOK.md#配置键)。
