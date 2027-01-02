# Five-minute setup

[中文](../QUICKSTART.md) · [Home](../../README.en.md)

The five-minute target runs from having the files ready to a validated local plan. Independent timing is pending. As a regular user, place one full archive and SHA256SUMS.txt from the [same release](https://github.com/spirlness/clash-eval/releases) in an empty writable directory. Prepare a trusted mihomo executable, client directory and Country.mmdb. Missing dependencies can be skipped for setup only. Existing installation? [Upgrade instead](UPGRADE.md).

**v2.1.0** ships archives for both Windows x64 and Linux x64 GNU, including the optional `init --interactive` wizard (which can replace plain `init` in a terminal) and redacted `diagnose`. For source builds, see the [README](../../README.en.md).

Read first, then run one command at a time. Stop on any error. In the optional wizard, Enter accepts detection or skips a missing path. Only y confirms writes. Stop if you cancel or do not see completion.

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

After the Bash subshell exits, enter cnodes-local. To set paths explicitly, pass --mihomo, --clash-dir and --mmdb paths. Initialization writes a private configuration, creates a missing seed and may copy the database. Keep backups private.

Validation should exit with 0. Check the mode, scan budget and stages in the offline plan. Both data.writes_pc and data.publishes_phone should be false. Read the [CLI guide](CLI.md) before live use. See [troubleshooting](TROUBLESHOOTING.md) for warnings.
