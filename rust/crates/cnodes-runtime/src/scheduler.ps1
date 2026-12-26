$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$plan = $env:CNODES_TASK_PLAN | ConvertFrom-Json
$utf8 = [Text.UTF8Encoding]::new($false)

function Normalize-Eol($s) {
    if ($null -eq $s) { return $null }
    return ($s -replace "`r`n", "`n")
}

function Test-ScriptMatch($actual, $item) {
    $norm = Normalize-Eol $actual
    if ($norm -ceq (Normalize-Eol $item.text) -or $norm -ceq (Normalize-Eol $item.alternate)) {
        return $true
    }
    if ($item.legacy_texts) {
        foreach ($legacy in $item.legacy_texts) {
            if ($norm -ceq (Normalize-Eol $legacy)) { return $true }
        }
    }
    if ($item.script_pattern -and ($norm -cmatch $item.script_pattern)) {
        return $true
    }
    return $false
}

function Test-VbsMatch($actual) {
    $norm = Normalize-Eol $actual
    if ($norm -ceq (Normalize-Eol $plan.vbs_text)) {
        return $true
    }
    if ($plan.legacy_vbs_texts) {
        foreach ($legacy in $plan.legacy_vbs_texts) {
            if ($norm -ceq (Normalize-Eol $legacy)) { return $true }
        }
    }
    return $false
}

function Get-OwnedTask($item) {
    # Only the root folder is used by this installer. Enumeration errors are fatal.
    $tasks = @(Get-ScheduledTask -ErrorAction Stop | Where-Object { $_.TaskPath -eq '\' -and $_.TaskName -eq $item.name })
    if (!$tasks.Count) { return }
    $task = $tasks[0]
    $actions = @($task.Actions)
    if ($tasks.Count -ne 1 -or $actions.Count -ne 1 -or
        $actions[0].WorkingDirectory -ne $plan.root) {
        throw ('拒绝操作其他安装的同名任务 ' + $item.name)
    }
    $isSilent = ($actions[0].Execute -eq 'wscript.exe' -and
        $actions[0].Arguments -eq ('"{0}" "{1}"' -f $plan.vbs_path, $item.path))
    $isLegacy = ($actions[0].Execute -eq 'cmd.exe' -and
        $actions[0].Arguments -eq ('/c ""{0}""' -f $item.path))
    if (!$isSilent -and !$isLegacy) {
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
    $action = New-ScheduledTaskAction -Execute 'wscript.exe' -Argument ('"{0}" "{1}"' -f $plan.vbs_path, $item.path) -WorkingDirectory $plan.root -ErrorAction Stop
    if ($item.kind -eq 'serve') {
        $trigger = New-ScheduledTaskTrigger -AtLogOn -ErrorAction Stop
        $count = 10
        $interval = 1
        $limit = [TimeSpan]::Zero
    } else {
        $times = @($plan.times)
        if (!$times.Count -and $plan.time) { $times = @($plan.time) }
        $trigger = @($times | ForEach-Object { New-ScheduledTaskTrigger -Daily -At $_ -ErrorAction Stop })
        $count = 3
        $interval = 5
        $limit = New-TimeSpan -Hours 6
    }
    $settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -MultipleInstances IgnoreNew -RestartCount $count -RestartInterval (New-TimeSpan -Minutes $interval) -ExecutionTimeLimit $limit -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ErrorAction Stop
    Register-ScheduledTask -TaskPath '\' -TaskName $item.name -Action $action -Trigger $trigger -Settings $settings -Description ('cnodes ' + $item.kind) -Force:$replace -ErrorAction Stop | Out-Null
}

function Get-TaskEnginePids($taskName) {
    $svc = $null
    $running = $null
    $pids = [Collections.Generic.HashSet[int]]::new()
    try {
        $svc = New-Object -ComObject Schedule.Service
        $svc.Connect()
        $targetPath = '\' + $taskName
        $running = $svc.GetRunningTasks(1)
        foreach ($entry in @($running)) {
            if ($entry.Path -eq $targetPath -and $entry.EnginePID -gt 0) {
                [void]$pids.Add([int]$entry.EnginePID)
            }
        }
    } finally {
        if ($null -ne $running -and [Runtime.InteropServices.Marshal]::IsComObject($running)) {
            [void][Runtime.InteropServices.Marshal]::ReleaseComObject($running)
        }
        if ($null -ne $svc -and [Runtime.InteropServices.Marshal]::IsComObject($svc)) {
            [void][Runtime.InteropServices.Marshal]::ReleaseComObject($svc)
        }
    }
    return @($pids)
}

function Get-ProcessTreeSnapshot($rootPids) {
    $roots = @($rootPids | Where-Object { $_ -gt 0 })
    if (!$roots.Count) { return @() }
    $procs = @(Get-CimInstance -ClassName Win32_Process -ErrorAction Stop)
    $byPid = @{}
    $children = @{}
    foreach ($p in $procs) {
        $procId = [int]$p.ProcessId
        $parentId = [int]$p.ParentProcessId
        $byPid[$procId] = $p
        if (!$children.ContainsKey($parentId)) {
            $children[$parentId] = [Collections.Generic.List[object]]::new()
        }
        $children[$parentId].Add($p)
    }
    $visited = [Collections.Generic.HashSet[int]]::new()
    $queue = [Collections.Generic.Queue[object]]::new()
    $snapshot = [Collections.Generic.List[object]]::new()
    foreach ($rootId in $roots) {
        $rootProc = $byPid[[int]$rootId]
        if ($null -eq $rootProc -or $null -eq $rootProc.CreationDate) { continue }
        if ($visited.Add([int]$rootId)) {
            $item = [pscustomobject]@{
                ProcessId    = [int]$rootProc.ProcessId
                CreationDate = $rootProc.CreationDate
                Depth        = 0
            }
            $queue.Enqueue($item)
            $snapshot.Add($item)
        }
    }
    while ($queue.Count -gt 0) {
        $cur = $queue.Dequeue()
        if (!$children.ContainsKey($cur.ProcessId)) { continue }
        foreach ($child in $children[$cur.ProcessId]) {
            $childId = [int]$child.ProcessId
            if ($null -eq $child.CreationDate -or $child.CreationDate -lt $cur.CreationDate) {
                continue
            }
            if ($visited.Add($childId)) {
                $item = [pscustomobject]@{
                    ProcessId    = $childId
                    CreationDate = $child.CreationDate
                    Depth        = $cur.Depth + 1
                }
                $queue.Enqueue($item)
                $snapshot.Add($item)
            }
        }
    }
    return @($snapshot | Sort-Object -Property Depth, ProcessId -Descending)
}

function Get-AliveSnapshotEntries($snapshot) {
    $items = @($snapshot)
    if (!$items.Count) { return @() }
    $byPid = @{}
    foreach ($p in @(Get-CimInstance -ClassName Win32_Process -ErrorAction Stop)) {
        $byPid[[int]$p.ProcessId] = $p
    }
    $alive = [Collections.Generic.List[object]]::new()
    foreach ($entry in $items) {
        $cur = $byPid[$entry.ProcessId]
        if ($null -ne $cur -and $null -ne $cur.CreationDate -and $cur.CreationDate -eq $entry.CreationDate) {
            $alive.Add($entry)
        }
    }
    return @($alive)
}

function Stop-VerifiedProcess($entry) {
    # Use Process.Kill() directly: Stop-Process in Windows PowerShell 5.1 can fail with
    # AccessDenied when opening a Limited scheduled-task child process for termination.
    try {
        $proc = [Diagnostics.Process]::GetProcessById($entry.ProcessId)
        try {
            # CIM CreationDate is microsecond-truncated while Process.StartTime keeps 100ns ticks;
            # allow a tight 10ms tolerance to avoid false mismatches while still rejecting PID reuse.
            $delta = [Math]::Abs(($proc.StartTime.ToUniversalTime() - $entry.CreationDate.ToUniversalTime()).TotalMilliseconds)
            if ($delta -lt 10) {
                $proc.Kill()
            }
        } finally {
            $proc.Dispose()
        }
    } catch {
        # Never fall back to unverified Stop-Process: if the process exited or the PID was reused
        # by a higher-privilege process, defer to the exact CIM (ProcessId + CreationDate) poll below.
    }
}

function Stop-ProcessTreeResiduals($snapshot) {
    $items = @($snapshot)
    if (!$items.Count) { return }
    $alive = @(Get-AliveSnapshotEntries $items)
    if (!$alive.Count) { return }
    foreach ($entry in $alive) {
        Stop-VerifiedProcess $entry
    }
    for ($i = 0; $i -lt 20; $i++) {
        $alive = @(Get-AliveSnapshotEntries $items)
        if (!$alive.Count) { return }
        Start-Sleep -Milliseconds 250
    }
    throw ('停止服务残留子进程超时（PID: ' + (($alive | ForEach-Object { $_.ProcessId }) -join ', ') + '）')
}

function Stop-RunningServiceTask($item, $task) {
    $rootPids = @(Get-TaskEnginePids $item.name)
    $tree = @(Get-ProcessTreeSnapshot $rootPids)
    Stop-ScheduledTask -InputObject $task -ErrorAction Stop
    for ($i = 0; $i -lt 20; $i++) {
        Start-Sleep -Milliseconds 250
        $task = Get-OwnedTask $item
        if (!$task -or $task.State -notin 'Running','Queued') { break }
    }
    if (!$task -or $task.State -in 'Running','Queued') { throw '停止服务任务超时或任务已消失' }
    Stop-ProcessTreeResiduals $tree
}

$vbsOld = $null
if (Test-Path -LiteralPath $plan.vbs_path -ErrorAction Stop) {
    $vbsFile = Get-Item -LiteralPath $plan.vbs_path -Force
    if ($vbsFile.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw '拒绝操作链接脚本' }
    $vbsOld = [IO.File]::ReadAllText($plan.vbs_path, $utf8)
    if (!(Test-VbsMatch $vbsOld)) {
        throw ('静默脚本不属于当前配置或已修改 ' + $plan.vbs_path)
    }
}

$old = @{}
$anyTask = $false
foreach ($item in $plan.items) {
    $task = Get-OwnedTask $item
    if ($task) { $anyTask = $true }
    $text = $null
    if (Test-Path -LiteralPath $item.path -ErrorAction Stop) {
        $file = Get-Item -LiteralPath $item.path -Force
        if ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw '拒绝操作链接脚本' }
        $text = [IO.File]::ReadAllText($item.path, $utf8)
        if (!(Test-ScriptMatch $text $item)) {
            throw ('脚本不属于当前配置或已修改 ' + $item.path)
        }
        if (!$task) { throw ('存在未关联的脚本，请先检查 ' + $item.path) }
    }
    if ($plan.mode -eq 'restart') {
        if (!$task) {
            if ($vbsOld) {
                $otherTask = $false
                foreach ($taskName in @($plan.all_task_names)) {
                    $hits = @(Get-ScheduledTask -ErrorAction Stop | Where-Object { $_.TaskPath -eq '\' -and $_.TaskName -eq $taskName })
                    if ($hits.Count -gt 0) { $otherTask = $true; break }
                }
                if (!$otherTask) { throw ('存在未关联的静默脚本，请先检查 ' + $plan.vbs_path) }
            }
            'missing'; return
        }
        if (!$text) { throw '服务脚本缺失，请先重新安装' }
        if (@($task.Actions)[0].Execute -eq 'wscript.exe' -and !$vbsOld) {
            throw '静默脚本缺失，请先重新安装'
        }
        if ($task.State -in 'Running','Queued') {
            Stop-RunningServiceTask $item $task
        }
        Start-ScheduledTask -InputObject $task -ErrorAction Stop
        'started'
        return
    }
    $xml = $null
    if ($task) {
        $xml = Export-ScheduledTask -TaskPath '\' -TaskName $item.name -ErrorAction Stop
        if (!$xml) { throw '无法备份已有计划任务' }
    }
    $old[$item.name] = @{xml=$xml; text=$text}
}
if ($vbsOld -and !$anyTask) {
    throw ('存在未关联的静默脚本，请先检查 ' + $plan.vbs_path)
}

$changed = @()
$written = @()
$vbsWritten = $false
try {
    if ($plan.mode -eq 'install' -and (Normalize-Eol $vbsOld) -cne (Normalize-Eol $plan.vbs_text)) {
        Write-Launcher $plan.vbs_path $plan.vbs_text
        $vbsWritten = $true
    }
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
            Unregister-ScheduledTask -TaskName $item.name -TaskPath '\' -Confirm:$false -ErrorAction Stop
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
        if ($vbsOld -and $changed.Count -gt 0) {
            $remaining = $false
            foreach ($item in $plan.items) {
                if (Get-OwnedTask $item) { $remaining = $true; break }
            }
            if (!$remaining) {
                [IO.File]::Delete($plan.vbs_path)
                $vbsWritten = $true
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
                Register-ScheduledTask -TaskPath '\' -TaskName $item.name -Xml $prior.xml -Force -ErrorAction Stop | Out-Null
            } elseif ($current) {
                Unregister-ScheduledTask -TaskPath '\' -TaskName $item.name -Confirm:$false -ErrorAction Stop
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
    if ($vbsWritten) {
        try {
            if ($vbsOld) { Write-Launcher $plan.vbs_path $vbsOld }
            else {
                $remaining = $false
                foreach ($item in $plan.items) {
                    if (Get-OwnedTask $item) { $remaining = $true; break }
                }
                if (!$remaining -and [IO.File]::Exists($plan.vbs_path)) {
                    [IO.File]::Delete($plan.vbs_path)
                }
            }
        } catch { $errors += $_.Exception.Message }
    }
    if ($errors.Count) { throw ($failure.Exception.Message + '。回滚异常 ' + ($errors -join ' / ')) }
    throw $failure
}
if ($plan.mode -eq 'install') {
    $serveItem = $plan.items[0]
    $serveTask = Get-OwnedTask $serveItem
    if ($serveTask -and $serveTask.State -in 'Running','Queued') {
        Stop-RunningServiceTask $serveItem $serveTask
    }
    Start-ScheduledTask -TaskPath '\' -TaskName $serveItem.name -ErrorAction Stop
}
