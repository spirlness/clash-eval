# 脱敏排障

[English](en/TROUBLESHOOTING.md) · [首页](../README.md)

在安装目录运行以下命令。Windows 将 ./cnodes 替换为 .\cnodes.cmd。即使没有配置也能生成报告。

```sh
./cnodes diagnose
./cnodes diagnose --json --output report.json
```

报告仅本地生成。schema_version 1 只包含版本、平台、配置状态、依赖存在性和近期运行摘要。退出 0 表示报告已生成，健康检查另用 status --check。输出文件须为新文件，放在个人私有目录。提交前人工复核，禁止附带日志、配置、路径、节点、二维码、令牌和订阅地址。

| 现象 | 下一步 |
| --- | --- |
| missing 或 invalid_schema | 检查当前目录和 --config，旧版见[迁移](UPGRADE.md) |
| invalid_yaml 或 invalid_config | 本地执行 config validate，勿粘贴原始错误 |
| blocked、unsupported 或 unavailable | 检查链接、权限和文件大小，输入上限 1 MiB，首次运行可能没有摘要 |
| 内核或 MMDB 缺失/损坏 | 检查 `--mihomo`、`--clash-dir`、`--mmdb` 及自定义 `paths.coretest`；Unix 缺执行权限请执行 `chmod +x`；文件为空或损坏请替换为合法资源，维护前执行 `doctor` |
| 端口冲突或控制器 HTTP 401/不可达 | `401`/`403` 先核对 `clash.secret` 与客户端是否一致；连接失败核对客户端是否启动、`clash.controller` 是否指向外部控制端口及监听端口占用，勿公开密钥 |
| 待恢复事务或恢复失败 | 先停止调度/守护，保留 `tun-recovery.json` 与备份目录勿手动删除，优先执行 `cnodes recover`；跨控制器请用 `--config <原配置> recover`；清单损坏按[下发与回滚](RUNBOOK.md#下发与回滚)人工核查 |

安全问题走[私密渠道](../SECURITY.md)。
