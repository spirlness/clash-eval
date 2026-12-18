$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$plan = $env:CNODES_TASK_PLAN | ConvertFrom-Json
$utf8 = [Text.UTF8Encoding]::new($false)

function Get-OwnedTask($item) {
    # Only the root folder is used by this installer. Enumeration errors are fatal.
    $tasks = @(Get-ScheduledTask | Where-Object { $_.TaskPath -eq '\' -and $_.TaskName -eq $item.name })
    if (!$tasks.Count) { return }
    $task = $tasks[0]
    $actions = @($task.Actions)
    if ($tasks.Count -ne 1 -or $actions.Count -ne 1 -or
        $actions[0].Execute -ne 'cmd.exe' -or $actions[0].WorkingDirectory -ne $plan.root -or
        $actions[0].Arguments -ne ('/c ""{0}""' -f $item.path)) {
        throw ('拒绝操作其他安装的同名任务 ' + $item.name)
    }
    return $task
}

function Write-Launcher($path, $text) {
    $temp = $path + '.' + [guid]::NewGuid().ToString('N')
    try {
        [IO.File]::WriteAllText($temp, $text, $utf8)
        if ([IO.File]::Exists($path)) { [IO.File]::Replace($temp, $path, ($temp + '.bak'))
            [IO.File]::Delete($temp + '.bak') }
        else { [IO.File]::Move($temp, $path) }
    } finally { if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) } }
}

function Register-Launcher($item, $replace) {
    $action = New-ScheduledTaskAction -Execute 'cmd.exe' -Argument ('/c ""{0}""' -f $item.path) -WorkingDirectory $plan.root
    if ($item.kind -eq 'serve') {
        $trigger = New-ScheduledTaskTrigger -AtLogOn
        $count = 10
        $interval = 1
        $limit = [TimeSpan]::Zero
    } else {
        $trigger = New-ScheduledTaskTrigger -Daily -At $plan.time
        $count = 3
        $interval = 5
        $limit = New-TimeSpan -Hours 6
    }
    $settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -MultipleInstances IgnoreNew -RestartCount $count -RestartInterval (New-TimeSpan -Minutes $interval) -ExecutionTimeLimit $limit -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskPath '\' -TaskName $item.name -Action $action -Trigger $trigger -Settings $settings -Description ('cnodes ' + $item.kind) -Force:$replace | Out-Null
}

$old = @{}
foreach ($item in $plan.items) {
    $task = Get-OwnedTask $item
    $text = $null
    if (Test-Path -LiteralPath $item.path -ErrorAction Stop) {
        $file = Get-Item -LiteralPath $item.path -Force
        if ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw '拒绝操作链接脚本' }
        $text = [IO.File]::ReadAllText($item.path, $utf8)
        if ($text -cne $item.text -and $text -cne $item.alternate) {
            throw ('脚本不属于当前配置或已修改 ' + $item.path)
        }
        if (!$task) { throw ('存在未关联的脚本，请先检查 ' + $item.path) }
    }
    if ($plan.mode -eq 'restart') {
        if (!$task) { 'missing'; return }
        if (!$text) { throw '服务脚本缺失，请先重新安装' }
        if ($task.State -in 'Running','Queued') {
            Stop-ScheduledTask -InputObject $task
            for ($i=0; $i -lt 20; $i++) {
                Start-Sleep -Milliseconds 250
                $task = Get-OwnedTask $item
                if ($task.State -notin 'Running','Queued') { break }
            }
            if (!$task -or $task.State -in 'Running','Queued') { throw '停止服务任务超时或任务已消失' }
        }
        Start-ScheduledTask -InputObject $task
        'started'
        return
    }
    $xml = $null
    if ($task) {
        $xml = Export-ScheduledTask -TaskPath '\' -TaskName $item.name
        if (!$xml) { throw '无法备份已有计划任务' }
    }
    $old[$item.name] = @{xml=$xml; text=$text}
}

$changed = @()
$written = @()
try {
    foreach ($item in $plan.items) {
        $prior = $old[$item.name]
        if ($plan.mode -eq 'install') {
            if ($prior.text -cne $item.text) {
                Write-Launcher $item.path $item.text
                $written += $item
            }
            Register-Launcher $item ([bool]$prior.xml)
            $changed += $item
        } elseif ($plan.mode -eq 'uninstall' -and $prior.xml) {
            Unregister-ScheduledTask -TaskName $item.name -TaskPath '\' -Confirm:$false
            $changed += $item
            if (Get-OwnedTask $item) { throw ('注销未完成 ' + $item.name) }
        }
    }
    if ($plan.mode -eq 'uninstall') {
        foreach ($item in $changed) {
            if ($old[$item.name].text) {
                [IO.File]::Delete($item.path)
                $written += $item
            }
        }
    }
} catch {
    $failure = $_
    $errors = @()
    foreach ($item in $changed) {
        try {
            $prior = $old[$item.name]
            $current = Get-OwnedTask $item
            if ($prior.xml) {
                Register-ScheduledTask -TaskPath '\' -TaskName $item.name -Xml $prior.xml -Force | Out-Null
            } elseif ($current) {
                Unregister-ScheduledTask -TaskPath '\' -TaskName $item.name -Confirm:$false
            }
        } catch { $errors += $_.Exception.Message }
    }
    foreach ($item in $written) {
        try {
            $prior = $old[$item.name]
            if ($prior.text) { Write-Launcher $item.path $prior.text }
            elseif (!(Get-OwnedTask $item)) { [IO.File]::Delete($item.path) }
        } catch { $errors += $_.Exception.Message }
    }
    if ($errors.Count) { throw ($failure.Exception.Message + '。回滚异常 ' + ($errors -join ' / ')) }
    throw $failure
}
if ($plan.mode -eq 'install') {
    Start-ScheduledTask -TaskPath '\' -TaskName $plan.items[0].name
}
