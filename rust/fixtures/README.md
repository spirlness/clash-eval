# 测试 fixture

- 不得包含真实节点凭据、`config/settings.yaml`、`data/` 或 `output/` 的内容。
- 主机名 / IP 用公开示例或合成值，能被 `is_valid` 接受即可。
- 需要 `mihomo -t` 的测试可从主检出只读复制 `coretest/Country.mmdb` 到临时目录。
- `build-phone/expected.json` 与 `parsing/*.expected.json` 是由 Python 版生成的回归
  黄金文件（生成器已随 Python 版移除），不要手改；确需更新时人工修改并说明理由。
