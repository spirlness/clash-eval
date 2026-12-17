param(
    [string]$Action = ''
)

$ErrorActionPreference = 'Stop'
$utf8 = [System.Text.UTF8Encoding]::new($false)
[Console]::InputEncoding = $utf8
[Console]::OutputEncoding = $utf8
$OutputEncoding = $utf8
try { $Host.UI.RawUI.WindowTitle = 'clash-eval 快捷控制台' } catch {}

$root = Split-Path -Path $PSScriptRoot -Parent
$cnodesCmd = Join-Path $root 'cnodes.cmd'
Set-Location -LiteralPath $root

function Test-CnodesBinary {
    if ($env:CNODES_EXE -and (Test-Path -LiteralPath $env:CNODES_EXE -PathType Leaf)) {
        return $true
    }
    foreach ($rel in @('rust\target\release\cnodes.exe', 'cnodes.exe', 'rust\target\debug\cnodes.exe')) {
        if (Test-Path -LiteralPath (Join-Path $root $rel) -PathType Leaf) {
            return $true
        }
    }
    return $false
}

function Test-CnodesConfig {
    return (Test-Path -LiteralPath (Join-Path $root 'config\settings.yaml') -PathType Leaf)
}

function Invoke-MenuAction {
    param([string]$Choice)
    switch ($Choice.Trim().ToLowerInvariant()) {
        '1' {
            Write-Host ''
            Write-Host '>> 执行: cnodes maintain --throughput --apply'
            & $cnodesCmd maintain --throughput --apply | Out-Host
            return $LASTEXITCODE
        }
        '2' {
            Write-Host ''
            Write-Host '>> 执行: cnodes maintain --throughput'
            & $cnodesCmd maintain --throughput | Out-Host
            return $LASTEXITCODE
        }
        '3' {
            Write-Host ''
            Write-Host '>> 执行: cnodes status & ops status'
            & $cnodesCmd status | Out-Host
            $rc = $LASTEXITCODE
            Write-Host ''
            & $cnodesCmd ops status | Out-Host
            if ($LASTEXITCODE -ne 0 -and $rc -eq 0) { $rc = $LASTEXITCODE }
            return $rc
        }
        '4' {
            Write-Host ''
            Write-Host '>> 检查并重启手机订阅服务...'
            $task = Get-ScheduledTask -TaskName 'cnodes-serve' -ErrorAction SilentlyContinue
            if ($task) {
                Write-Host '检测到计划任务 cnodes-serve，正在重启...'
                Stop-ScheduledTask -TaskName 'cnodes-serve' -ErrorAction SilentlyContinue
                Start-Sleep -Seconds 1
                Get-Process cnodes -ErrorAction SilentlyContinue | Stop-Process -Force
                Start-Sleep -Seconds 1
                Start-ScheduledTask -TaskName 'cnodes-serve'
                Start-Sleep -Seconds 2
                & $cnodesCmd status | Out-Host
                return $LASTEXITCODE
            } else {
                Write-Host '未检测到 cnodes-serve 计划任务，改为前台启动订阅服务（按 Ctrl+C 停止）...'
                & $cnodesCmd serve | Out-Host
                return $LASTEXITCODE
            }
        }
        '5' {
            Write-Host ''
            Write-Host '>> 执行: cnodes resume --apply'
            & $cnodesCmd resume --apply | Out-Host
            return $LASTEXITCODE
        }
        '6' {
            Write-Host ''
            Write-Host '>> 执行: cnodes history --last 5 & doctor'
            & $cnodesCmd history --last 5 | Out-Host
            $rc = $LASTEXITCODE
            Write-Host ''
            & $cnodesCmd doctor | Out-Host
            if ($LASTEXITCODE -ne 0 -and $rc -eq 0) { $rc = $LASTEXITCODE }
            return $rc
        }
        '7' {
            Write-Host ''
            Write-Host '>> 执行: cnodes maintain --throughput --apply --bypass auto'
            & $cnodesCmd maintain --throughput --apply --bypass auto | Out-Host
            return $LASTEXITCODE
        }
        'i' {
            Write-Host ''
            Write-Host '>> 执行: cnodes init'
            & $cnodesCmd init | Out-Host
            return $LASTEXITCODE
        }
        'b' {
            Write-Host ''
            Write-Host '>> 编译正式版: cargo build --locked --release --manifest-path rust\Cargo.toml'
            & cargo build --locked --release --manifest-path (Join-Path $root 'rust\Cargo.toml') | Out-Host
            return $LASTEXITCODE
        }
        default {
            Write-Host ''
            Write-Host "[错误] 无效选项: $Choice"
            return 2
        }
    }
}

if ($Action) {
    if ($Action.Trim() -eq '0') { exit 0 }
    $rc = Invoke-MenuAction -Choice $Action
    Write-Host ''
    if ($rc -eq 0) {
        Write-Host '[完成] 操作成功结束（退出码 0）。'
    } else {
        Write-Host "[提示] 操作结束，退出码: $rc"
    }
    exit $rc
}

while ($true) {
    try {
        if (-not [Console]::IsOutputRedirected) { Clear-Host }
    } catch {}
    $hasBin = Test-CnodesBinary
    $hasCfg = Test-CnodesConfig
    Write-Host '============================================================'
    Write-Host '                 clash-eval 快捷控制台'
    Write-Host '============================================================'
    if (-not $hasBin) {
        Write-Host '[警告] 未找到编译好的 cnodes.exe！'
        Write-Host '       请先按 [B] 一键编译正式版 Release 二进制。'
        Write-Host '------------------------------------------------------------'
    } elseif (-not $hasCfg) {
        Write-Host '[提示] 尚未检测到 config\settings.yaml，请先按 [I] 自动探测并初始化配置。'
        Write-Host '------------------------------------------------------------'
    }
    Write-Host '  [1] 一键维护并下发（推荐：高并发更新手机 + 电脑端）'
    Write-Host '  [2] 仅更新手机端（高并发，电脑端仅预览）'
    Write-Host '  [3] 查看当前状态与计划任务'
    Write-Host '  [4] 启动 / 重启手机订阅服务'
    Write-Host '  [5] 续跑上次未完成维护（含下发电脑端）'
    Write-Host '  [6] 查看最近 5 次历史与环境自检'
    Write-Host '  [7] 自动旁路维护并下发（必要时临时关闭 TUN）'
    Write-Host '  [I] 自动探测并初始化本机配置 (cnodes init)'
    if (-not $hasBin) {
        Write-Host '  [B] 编译正式版 Release 二进制'
    }
    Write-Host '  [0] 退出'
    Write-Host '============================================================'

    $inputChoice = Read-Host '请输入选项编号并回车（直接回车默认 [1]）'
    if ($null -eq $inputChoice) { break }
    $trimmed = $inputChoice.Trim()
    if ($trimmed -eq '') { $trimmed = '1' }
    if ($trimmed -eq '0') { break }

    $rc = Invoke-MenuAction -Choice $trimmed
    Write-Host ''
    if ($rc -eq 0) {
        Write-Host '[完成] 操作成功结束（退出码 0）。'
    } else {
        Write-Host "[提示] 操作结束，退出码: $rc"
    }
    Write-Host ''
    $null = Read-Host '按回车键返回主菜单'
}
exit 0
