# 五分钟安装

[English](en/QUICKSTART.md) · [首页](../README.md)

计时从下载和外部资源就绪开始，到本地校验和只读计划完成为止。五分钟是目标，尚待独立计时。使用普通用户，在可写空目录放入同一[发布版本](https://github.com/spirlness/clash-eval/releases)的一个完整包和 SHA256SUMS.txt。请准备可信来源的 mihomo、客户端目录及 Country.mmdb。可跳过缺失项完成配置预览，实际维护前须检查依赖。已有配置请走[升级](UPGRADE.md)。

**v2.0.1** 提供 Windows 完整包，按下方示例使用普通 `init`。仅当 `init --help` 列出 `--interactive` 时才可用 `init --interactive` 替换普通 `init`。Linux 源码安装见[首页](../README.md)。

先读完再逐行执行，任一错误立即停止。若使用向导，回车采用探测值或跳过，输入 y 才写入。若取消或未出现完成提示，不要继续。

## Windows x64 · PowerShell

```powershell
$ErrorActionPreference = 'Stop'
$packages = @(Get-ChildItem -File cnodes-*-windows-x86_64.zip)
if ($packages.Count -ne 1 -or (Test-Path cnodes-local)) { throw 'Use a clean directory' }
$file = $packages[0]
$expected = (Get-FileHash $file.FullName -Algorithm SHA256).Hash + '  ' + $file.Name
if ((Get-Content SHA256SUMS.txt) -notcontains $expected) { throw 'Checksum mismatch' }
Expand-Archive -LiteralPath $file.FullName -DestinationPath cnodes-local
Set-Location cnodes-local
.\cnodes.cmd init --dry-run
.\cnodes.cmd init
.\cnodes.cmd config validate --config config/settings.yaml
.\cnodes.cmd maintain --plan --json --publish none
```

## Linux x64 GNU · Bash

```bash
(
  set -eu
  files=(cnodes-*-linux-x86_64.tar.gz)
  test "${#files[@]}" -eq 1
  file="${files[0]}"
  test -f "$file"
  sha256sum "$file" | grep -Fxi -f - SHA256SUMS.txt
  mkdir cnodes-local
  tar -xzf "$file" -C cnodes-local
  cd cnodes-local
  ./cnodes init --dry-run
  ./cnodes init
  ./cnodes config validate --config config/settings.yaml
  ./cnodes maintain --plan --json --publish none
)
```

Bash 子 shell 退出后先进入 cnodes-local。可在 init 后按需追加 --mihomo、--clash-dir、--mmdb 和对应路径。初始化会写本地配置、缺失的种子文件，并可能复制数据库。请保护配置与备份。

校验退出码应为 0。计划显示模式、扫描预算和阶段，data.writes_pc 与 data.publishes_phone 均应为 false。计划不会联网。接下来先读[命令说明](CLI.md)，若有警告见[排障](TROUBLESHOOTING.md)。
