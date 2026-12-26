# 升级与回退

[English](en/UPGRADE.md) · [首页](../README.md)

1. 记录旧程序版本、散列、工作目录及启动参数。停用调度，待维护结束后停止 daemon 和 serve。检查 status 与未完成事务，必要时先用原版本按[运维手册](RUNBOOK.md)恢复。不要同时启动新旧实例。
2. 私下备份整个旧目录、外部配置、令牌、活动订阅、事务状态及客户端本地配置。按[安装指南](QUICKSTART.md)校验并解压到独立目录，在 init 前停止。复制配置和所需数据，检查 CNODES_ROOT、CNODES_CONFIG 和绝对路径，测试副本不得指向生产输出。
3. 从 v1.3 升级时，先预览下方迁移，确认再应用。核对 settings.yaml.v1.bak 与原文件散列。预览已脱敏，不能当配置使用。v2.0.1 同 schema 只做校验与计划。遇到未知版本或备份冲突立即停止，不要删除原件或运行 init --force。
4. 对比预算、目标和令牌是否符合预期。确认后才切换启动入口、恢复服务与调度，并检查 status --check。

安装目录中运行，Windows 把 ./cnodes 换为 .\cnodes.cmd。前两行仅限 v1。

```sh
./cnodes config migrate --config config/settings.yaml
./cnodes config migrate --apply --config config/settings.yaml
./cnodes config validate --config config/settings.yaml
./cnodes maintain --plan --json --publish none
```

**回退** 若校验失败、计划异常或服务不可用，停新调度和进程。使用创建事务的版本处理未完成事务。程序降级不会撤销电脑下发，必要时按[下发与回滚](RUNBOOK.md#下发与回滚)单独恢复。切回旧目录和原启动参数，恢复匹配的配置（v1 可从核验的 .v1.bak 复制），核对散列、原令牌和服务，最后恢复调度。
