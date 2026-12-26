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
| 内核或 MMDB 缺失 | 检查 --mihomo、--clash-dir、--mmdb，实际维护前执行 doctor |
| 端口冲突或控制器不可达 | 核对客户端状态、监听端口和权限，勿公开密钥 |
| 恢复失败 | 停止调度，保留事务目录，按[手册](RUNBOOK.md)恢复 |

安全问题走[私密渠道](../SECURITY.md)。
