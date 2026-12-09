# 测试 fixture

- 每个单元在 `fixtures/<unit>/` 下自建小样本，不要修改其他单元的目录。
- 不得包含真实节点凭据、`config/settings.yaml`、`data/` 或 `output/` 的内容。
- fixture 里的主机名/IP 用公开示例或合成值，能被 `is_valid` 接受即可。
- 需要 `mihomo -t` 的测试可从主检出只读复制 `coretest/Country.mmdb` 到临时目录。
