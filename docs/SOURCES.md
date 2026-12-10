# 候选源与 proxypool 类项目

本项目只有一种“源”：**候选源**。任何源（公开订阅、聚合项目、proxypool 输出）
都只负责提供候选节点；能否下发只由本项目的 `scan` → `verify` 结果决定。
proxypool 类项目即使已经做过测活，也只当作**预筛选建议**，不当作可信结果。

## 已接入的 proxypool / 聚合类项目

| 项目 | 入口 | 当前源名 | 说明 |
| --- | --- | --- | --- |
| `snakem982/proxypool` | `source/clash-meta-2.yaml` | `snakem982` | Clash 产物 |
| `snakem982/proxypool` | `source/v2ray-2.txt` | `snakem982_uri` | URI/base64 产物，与 YAML 互补 |
| `yy1588133/proxy-pool` | `clash.yaml` | `yy1588` | Clash 产物 |
| `yy1588133/proxy-pool` | `v2ray.txt` | `yy1588_uri` | URI/base64 产物，与 YAML 互补 |
| `chengaopan/AutoMergePublicNodes` | `list.yml` | `chengaopan` | 自动合并公开节点 |
| `Mahdibland/V2RayAggregator` | `sub/sub_merge_yaml.yml` | `mahdi` | 聚合 YAML |
| `peasoft/NoMoreWalls` | `list.yml` | `peasoft` | 聚合 YAML |
| `anaer/Sub` | `clash.yaml` | `anaer` | 聚合 YAML |
| `ermaozi/get_subscribe` | `subscribe/clash.yml` | `ermaozi` | 聚合 YAML |
| `ripaojiedian/freenode` | `clash` | `ripaojiedian` | 聚合 YAML |
| `Barabama/FreeNodes` | `nodes/*.yaml` | `barabama1/2` | 聚合 YAML |
| `learnLi/free-nodes` | release 资产 | `learnli` / `learnli_us` | 聚合 YAML |
| `Leechuihui/FreeHarbor` | `sub/all.txt` | `freeharbor` | URI 列表 |

同一项目同时提供 YAML 与 URI 时，两份都拉取：不同格式可能丢掉不同字段，`pool`
会按凭据去重，不会重复计数。

## 边界

- 只作为候选：proxypool 的“可用”不等于本项目三站 HTTPS 通过；最终以
  `verified.json` 的 `_https_ok` 为准。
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

在 `config/sources.txt` 追加一行（`名称<TAB>URL`）即可，无需改代码：

```text
my_pool	https://example.com/clash.yaml
```

要求：

1. URL 返回 Clash/mihomo YAML、base64 订阅或 URI 列表之一（解析器自动识别）。
2. 不把需要登录、带个人凭据或一次性 token 的地址写进源清单。
3. 新增后跑一次 `fetch → pool → scan → verify`；不要跳过验证直接下发。
