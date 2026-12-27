# 安全策略 (Security Policy)

[English](docs/en/SECURITY.md)

## 受支持版本

当前以下版本序列持续接收安全修复与可靠性更新：

| 版本 | 支持状态 |
| --- | --- |
| `1.x` | 支持 |
| `2.x` | 支持 |

## 报告安全漏洞

如发现潜在安全漏洞（例如路径遍历、命令注入、凭据泄露、配置恢复失效或未校验节点绕过隔离等），请**勿**在公开 Issue、Discussion 或 Pull Request 中直接披露细节。

请通过 GitHub Security Advisories 私密提交报告：

- https://github.com/spirlness/clash-eval/security/advisories/new

提交 Issue、PR 或漏洞报告时，**切勿**粘贴以下包含敏感信息的本机文件或日志片段：

- `config/settings.yaml`（包含 Clash 控制器 `secret` 及本机路径）
- `data/`、`output/`、`docs/reports/` 目录下的任何文件
- 原始订阅抓取内容、节点凭据（UUID、密码、私钥/short-id）或未脱敏日志

## 安全模型与使用边界

1. **敏感凭据隔离**
   `config/settings.yaml`、`data/`、`output/`、`coretest/` 与 `docs/reports/` 均已加入 `.gitignore`，仅供本机运行使用，严禁提交到版本控制或外发。
2. **不可信外部输入防护**
   所有公开订阅源与 `proxypool` 聚合结果均被视为不可信外部输入：
   - 下载与 gzip 解压均受 `fetch.max_download_bytes`（默认 8 MiB）和 `fetch.max_decoded_bytes`（默认 16 MiB）大小上限保护，先写入暂存文件并校验后才原子替换；
   - 解析阶段默认拒绝携带 `skip-cert-verify: true` 的新增节点；
   - 上游提供的“可用性/测速结论”不直接参与下发，所有新节点必须在隔离的临时 `mihomo` 内核中通过真实 HTTPS 连通性校验（`_https_ok == true`）才允许进入构建阶段；
   - 直连下载的 DNS 解析、公网地址判定与连接共用同一次查询结果（防 DNS Rebinding / SSRF），每次重定向重新校验，命中内网、回环、链路本地、`0.0.0.0/8` 或 IPv6 特殊地址即拒绝；出口探测响应体上限 16 KiB 且不跟随重定向。
3. **临时内核一次性随机密钥与离线 GeoIP**
   - 临时 `mihomo` 内核默认密钥 `temp_core.secret` 为空（支持 `"auto"`），每次启动主/辅临时内核时均通过操作系统 CSPRNG（`ring::rand::SystemRandom`）生成独立的 32 位十六进制随机密钥，防止本机恶意进程或网页预测弱口令操控临时控制器；
   - `geo` 阶段默认使用纯本地 `coretest/Country.mmdb` 内存离线查询节点服务器国别（`geo.online_fallback` 默认 `false`），避免向外部明文 HTTP 服务批量泄漏节点 IP 清单。
4. **局域网 HTTP 订阅服务（`cnodes serve`）安全提示**
   - 建议始终通过 `cnodes init` 生成随机 `phone.token` 或配置 `phone.token: auto`（先完整写入同目录临时文件，再以不覆盖方式发布到 `.cnodes-token`，首次并发初始化以先成功写入的值为准），启用后所有 HTTP 请求必须携带 `/<token>/` 路径前缀并通过恒定时间校验，日志自动对令牌脱敏，响应默认附加 `Cache-Control: no-store` 与 `X-Content-Type-Options: nosniff`；
   - 若未配置 `phone.token` 且监听非回环地址，服务在接收请求前会自动持久化令牌（保存在实际服务目录的 `.cnodes-token`，含 `--dir` 覆盖），备份原配置为 `settings.yaml.pre-token.bak` 并写入 `token: auto`。已有订阅内容会保留并生成带新令牌的页面与二维码，旧匿名 URL 返回 `401`。重复启动沿用同一令牌。HTTP 路径令牌只提供访问控制，传输内容不加密。仅本机访问请使用 `--bind 127.0.0.1`。
