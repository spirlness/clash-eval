$ErrorActionPreference = 'Stop'
$tasks = @{}
$events = [Collections.Generic.List[string]]::new()
$script:mockRunning = @()
$script:mockProcs = @{}
$script:mockKilled = [Collections.Generic.List[int]]::new()
$script:mockReuseAfterStop = $false
$script:mockStickyPid = 0
$spec = $env:CNODES_TASK_PLAN | ConvertFrom-Json
$serve = $spec.items[0]
$maintain = $spec.items[1]
function New-Object {
    param([string]$ComObject, [string]$TypeName, [object[]]$ArgumentList)
    if ($ComObject -eq 'Schedule.Service') {
        $svc = [pscustomobject]@{}
        $svc | Add-Member -MemberType ScriptMethod -Name Connect -Value { }
        $svc | Add-Member -MemberType ScriptMethod -Name GetRunningTasks -Value {
            param($flags)
            return @($script:mockRunning)
        }
        return $svc
    }
    if ($PSBoundParameters.ContainsKey('ComObject')) {
        return Microsoft.PowerShell.Utility\New-Object -ComObject $ComObject
    }
    if ($PSBoundParameters.ContainsKey('ArgumentList')) {
        return Microsoft.PowerShell.Utility\New-Object -TypeName $TypeName -ArgumentList $ArgumentList
    }
    return Microsoft.PowerShell.Utility\New-Object -TypeName $TypeName
}
function Get-CimInstance {
    param([string]$ClassName, [string]$ErrorAction)
    if ($ClassName -eq 'Win32_Process') {
        return @($script:mockProcs.Values)
    }
    throw ('unexpected Get-CimInstance ' + $ClassName)
}
function Stop-MockProcess($entry) {
    $id = [int]$entry.ProcessId
    if ($id -eq $PID) { throw 'mock-tried-to-kill-self' }
    $script:mockKilled.Add($id)
    if ($id -eq $script:mockStickyPid) { return }
    [void]$script:mockProcs.Remove($id)
}
# Aliases outrank functions in command resolution, so this shadows the production
# Stop-VerifiedProcess defined inside the management script block without editing it.
Set-Alias -Name Stop-VerifiedProcess -Value Stop-MockProcess -Scope Script
function Get-ScheduledTask {
    param([string]$ErrorAction)
    $tasks.Values
}
function New-ScheduledTaskAction($Execute,$Argument,$WorkingDirectory,$ErrorAction) {
    [pscustomobject]@{ Execute=$Execute; Arguments=$Argument; WorkingDirectory=$WorkingDirectory }
}
function New-ScheduledTaskTrigger {
    param([switch]$AtLogOn, [switch]$Daily, [string]$At, [string]$ErrorAction)
    [pscustomobject]@{ AtLogOn = [bool]$AtLogOn; Daily = [bool]$Daily; At = $At }
}
function New-ScheduledTaskSettingsSet {
    param(
        [switch]$StartWhenAvailable,
        [string]$MultipleInstances,
        [int]$RestartCount,
        [TimeSpan]$RestartInterval,
        [TimeSpan]$ExecutionTimeLimit,
        [switch]$AllowStartIfOnBatteries,
        [switch]$DontStopIfGoingOnBatteries,
        [string]$ErrorAction
    )
}
function Export-ScheduledTask($TaskPath,$TaskName,$ErrorAction) { $tasks[$TaskName] | ConvertTo-Json -Compress }
function Register-ScheduledTask($TaskPath,$TaskName,$Action,$Xml,$Trigger,$Description,$Settings,[switch]$Force,$ErrorAction) {
    if ($ErrorAction -ne 'Stop') { throw 'missing-error-action-stop-on-register' }
    if ($Xml) { $tasks[$TaskName] = $Xml | ConvertFrom-Json; return }
    if ($fail -eq $TaskName) { throw 'register-failed' }
    $tasks[$TaskName]=[pscustomobject]@{TaskPath=$TaskPath;TaskName=$TaskName;Actions=$Action;Triggers=@($Trigger);State='Ready'}
}
function Unregister-ScheduledTask($TaskName,$TaskPath,$Confirm,$ErrorAction) {
    if ($ErrorAction -ne 'Stop') { throw 'missing-error-action-stop-on-unregister' }
    if ($fail -eq $TaskName) { throw 'remove-failed' }
    $tasks.Remove($TaskName)
}
function Start-ScheduledTask($TaskName,$TaskPath,$InputObject,$ErrorAction) {
    if ($InputObject) { $TaskName=$InputObject.TaskName }
    $tasks[$TaskName].State='Running'
    $events.Add('start-'+$TaskName)
}
function Stop-ScheduledTask($InputObject,$ErrorAction) {
    $InputObject.State='Ready'
    $events.Add('stop-'+$InputObject.TaskName)
    # Real Windows Task Scheduler stops only the EnginePID (wscript.exe) and leaves children alive.
    $path = '\' + $InputObject.TaskName
    foreach ($entry in @($script:mockRunning | Where-Object { $_.Path -eq $path })) {
        [void]$script:mockProcs.Remove([int]$entry.EnginePID)
    }
    $script:mockRunning = @($script:mockRunning | Where-Object { $_.Path -ne $path })
    if ($script:mockReuseAfterStop) {
        $script:mockProcs[991002] = [pscustomobject]@{
            ProcessId = 991002; ParentProcessId = 990500; CreationDate = [datetime]'2026-12-20T12:59:00'
        }
    }
}
function Invoke-Management($mode) {
    $spec.mode=$mode
    $env:CNODES_TASK_PLAN=$spec | ConvertTo-Json -Depth 5 -Compress
    & {
# MANAGEMENT
    }
}
function Assert-Failure($mode,$reason) {
    try { Invoke-Management $mode } catch {
        if ($_.Exception.Message -like $reason) {return}
        throw
    }
    throw 'unexpected success'
}
if ($serve.name -ne 'custom-serve' -or (Invoke-Management restart) -ne 'missing') { throw 'prefix' }
$fail=$maintain.name
Assert-Failure install 'register-failed'
if ($tasks.Count -or (Test-Path $serve.path) -or (Test-Path $maintain.path) -or (Test-Path $spec.vbs_path)) {throw 'rollback'}
$fail=''
Invoke-Management install
if ($tasks.Count -ne 2 -or (Invoke-Management restart) -ne 'started') {throw 'restart'}
$expectedTimes = @($spec.times)
if (!$expectedTimes.Count -and $spec.time) { $expectedTimes = @($spec.time) }
if (@($tasks[$maintain.name].Triggers).Count -ne $expectedTimes.Count) {throw 'wrong-trigger-count'}
if ((@($tasks[$maintain.name].Triggers | ForEach-Object { $_.At }) -join ',') -ne ($expectedTimes -join ',')) {throw 'wrong-trigger-times'}
# Parameterless uninstall must recognize maintain scripts with allowed flags and reject injected flags.
$savedMaintainText = $maintain.text
$savedMaintainAlt = $maintain.alternate
$savedEvents = @($events)
$maintain.text = 'mismatch-text'
$maintain.alternate = 'mismatch-alt'
$tampered = $savedMaintainText -replace '--apply', '--apply & calc'
[IO.File]::WriteAllText($maintain.path, $tampered)
Assert-Failure uninstall '*maintain-task.cmd*'
[IO.File]::WriteAllText($maintain.path, $savedMaintainText)
Invoke-Management uninstall
if ($tasks.Count -or (Test-Path $maintain.path)) {throw 'pattern-uninstall'}
$maintain.text = $savedMaintainText
$maintain.alternate = $savedMaintainAlt
Invoke-Management install
# Mixed forward slashes and lowercase Windows drive letter in serve/maintain scripts must be accepted
# via script_pattern, rewritten cleanly by install, and tampered serve scripts must still be rejected.
$savedServeText = [IO.File]::ReadAllText($serve.path)
$savedMaintainInstalled = [IO.File]::ReadAllText($maintain.path)
$mixedServe = $savedServeText -replace '\\cnodes\.cmd', '/cnodes.cmd'
$mixedMaintain = $savedMaintainInstalled -replace '\\cnodes\.cmd', '/cnodes.cmd'
[IO.File]::WriteAllText($serve.path, $mixedServe)
[IO.File]::WriteAllText($maintain.path, $mixedMaintain)
if ((Invoke-Management restart) -ne 'started') {throw 'mixed-slash-restart'}
Invoke-Management install
if ([IO.File]::ReadAllText($serve.path) -cne $savedServeText) {throw 'serve-mixed-slash-not-normalized'}
if ([IO.File]::ReadAllText($maintain.path) -cne $savedMaintainInstalled) {throw 'maintain-mixed-slash-not-normalized'}
if ($spec.root -match '^[A-Za-z]:\\') {
    $lowerDriveServe = [regex]::Replace($savedServeText, '(?<=["=])([A-Z]):\\', { param($m) $m.Groups[1].Value.ToLowerInvariant() + ':\' })
    $lowerDriveMaintain = [regex]::Replace($savedMaintainInstalled, '(?<=["=])([A-Z]):\\', { param($m) $m.Groups[1].Value.ToLowerInvariant() + ':\' })
    [IO.File]::WriteAllText($serve.path, $lowerDriveServe)
    [IO.File]::WriteAllText($maintain.path, $lowerDriveMaintain)
    if ((Invoke-Management restart) -ne 'started') {throw 'lowercase-drive-restart'}
    Invoke-Management uninstall
    if ($tasks.Count -or (Test-Path $serve.path) -or (Test-Path $maintain.path)) {throw 'lowercase-drive-uninstall'}
    Invoke-Management install
}
$tamperedServe = $savedServeText -replace ' serve ', ' serve & calc '
[IO.File]::WriteAllText($serve.path, $tamperedServe)
Assert-Failure restart '*serve-task.cmd*'
[IO.File]::WriteAllText($serve.path, $savedServeText)
$events.Clear()
foreach ($ev in $savedEvents) { $events.Add($ev) }
if (!(Test-Path $spec.vbs_path)) {throw 'missing-vbs'}
if ($tasks[$serve.name].Actions.Execute -ne 'wscript.exe' -or
    $tasks[$serve.name].Actions.Arguments -ne ('"{0}" "{1}"' -f $spec.vbs_path, $serve.path)) {
    throw 'wrong-silent-action'
}
if (($events -join ',') -ne 'start-custom-serve,stop-custom-serve,start-custom-serve') { throw 'wrong instance' }
$original = [IO.File]::ReadAllText($maintain.path)
$maintain.text,$maintain.alternate=$maintain.alternate,$maintain.text
$fail=$maintain.name
Assert-Failure install 'register-failed'
if ($tasks.Count -ne 2 -or [IO.File]::ReadAllText($maintain.path) -cne $original) {throw 'lost previous installation'}
Assert-Failure uninstall 'remove-failed'
if ($tasks.Count -ne 2 -or !(Test-Path $serve.path) -or !(Test-Path $spec.vbs_path)) {throw 'partial uninstall'}
$fail=''
$tasks[$serve.name].Actions.Execute='other.exe'
Assert-Failure restart '*custom-serve*'
Assert-Failure uninstall '*custom-serve*'
Assert-Failure install '*custom-serve*'
$tasks[$serve.name].Actions.Execute='wscript.exe'
$tasks[$serve.name].Actions.Arguments='"' + $spec.vbs_path + '.evil" "' + $serve.path + '"'
Assert-Failure restart '*custom-serve*'
$tasks[$serve.name].Actions.Arguments='"{0}" "{1}"' -f $spec.vbs_path, $serve.path
# Tampered cnodes-silent.vbs must be rejected on all operations.
$savedVbs = [IO.File]::ReadAllText($spec.vbs_path)
[IO.File]::WriteAllText($spec.vbs_path, 'tampered')
Assert-Failure restart '*cnodes-silent.vbs*'
Assert-Failure install '*cnodes-silent.vbs*'
Assert-Failure uninstall '*cnodes-silent.vbs*'
[IO.File]::WriteAllText($spec.vbs_path, $savedVbs)
# 1) Three-layer process tree cleanup: wscript (991000) -> cmd (991001) -> cnodes (991002).
# Bystander (992000) and older reused-PID fake child (991003) must remain untouched.
$t0 = [datetime]'2026-12-20T12:00:00'
$script:mockProcs = @{
    991000 = [pscustomobject]@{ ProcessId = 991000; ParentProcessId = 990500; CreationDate = $t0 }
    991001 = [pscustomobject]@{ ProcessId = 991001; ParentProcessId = 991000; CreationDate = $t0.AddSeconds(1) }
    991002 = [pscustomobject]@{ ProcessId = 991002; ParentProcessId = 991001; CreationDate = $t0.AddSeconds(2) }
    991003 = [pscustomobject]@{ ProcessId = 991003; ParentProcessId = 991001; CreationDate = $t0.AddMinutes(-5) }
    992000 = [pscustomobject]@{ ProcessId = 992000; ParentProcessId = 990500; CreationDate = $t0.AddSeconds(3) }
}
$script:mockRunning = @([pscustomobject]@{ Path = ('\' + $serve.name); EnginePID = 991000 })
$script:mockKilled.Clear()
$script:mockReuseAfterStop = $false
$script:mockStickyPid = 0
$tasks[$serve.name].State = 'Running'
if ((Invoke-Management restart) -ne 'started') { throw 'tree-restart' }
if (($script:mockKilled -join ',') -ne '991002,991001') { throw ('wrong-kill-order:' + ($script:mockKilled -join ',')) }
if (!$script:mockProcs.ContainsKey(992000) -or !$script:mockProcs.ContainsKey(991003)) { throw 'killed-bystander' }
if ($script:mockProcs.ContainsKey(991001) -or $script:mockProcs.ContainsKey(991002)) { throw 'residual-left' }

# 2) PID reuse after Stop-ScheduledTask must not kill the new unrelated process.
$script:mockProcs = @{
    991000 = [pscustomobject]@{ ProcessId = 991000; ParentProcessId = 990500; CreationDate = $t0 }
    991001 = [pscustomobject]@{ ProcessId = 991001; ParentProcessId = 991000; CreationDate = $t0.AddSeconds(1) }
    991002 = [pscustomobject]@{ ProcessId = 991002; ParentProcessId = 991001; CreationDate = $t0.AddSeconds(2) }
}
$script:mockRunning = @([pscustomobject]@{ Path = ('\' + $serve.name); EnginePID = 991000 })
$script:mockKilled.Clear()
$script:mockReuseAfterStop = $true
$tasks[$serve.name].State = 'Running'
if ((Invoke-Management restart) -ne 'started') { throw 'pid-reuse-restart' }
if (($script:mockKilled -join ',') -ne '991001') { throw ('killed-reused-pid:' + ($script:mockKilled -join ',')) }
if (!$script:mockProcs.ContainsKey(991002)) { throw 'lost-reused-process' }
$script:mockReuseAfterStop = $false

# 3) Sticky residual child fails restart before calling Start-ScheduledTask.
$script:mockProcs = @{
    991000 = [pscustomobject]@{ ProcessId = 991000; ParentProcessId = 990500; CreationDate = $t0 }
    991001 = [pscustomobject]@{ ProcessId = 991001; ParentProcessId = 991000; CreationDate = $t0.AddSeconds(1) }
    991002 = [pscustomobject]@{ ProcessId = 991002; ParentProcessId = 991001; CreationDate = $t0.AddSeconds(2) }
}
$script:mockRunning = @([pscustomobject]@{ Path = ('\' + $serve.name); EnginePID = 991000 })
$script:mockKilled.Clear()
$script:mockStickyPid = 991002
$events.Clear()
$tasks[$serve.name].State = 'Running'
Assert-Failure restart '*停止服务残留子进程超时*'
if ($events -contains ('start-' + $serve.name)) { throw 'started-with-sticky-child' }
$script:mockStickyPid = 0
$script:mockProcs = @{}
$script:mockRunning = @()

Invoke-Management uninstall
if ($tasks.Count -or (Test-Path $serve.path) -or (Test-Path $maintain.path) -or (Test-Path $spec.vbs_path)) {throw 'uninstall'}
# Orphaned cnodes-silent.vbs without any task must block restart, install and uninstall.
[IO.File]::WriteAllText($spec.vbs_path, $spec.vbs_text)
Assert-Failure restart '*cnodes-silent.vbs*'
Assert-Failure install '*cnodes-silent.vbs*'
Assert-Failure uninstall '*cnodes-silent.vbs*'
[IO.File]::Delete($spec.vbs_path)
# Legacy single-quote VBS + silent-guard .cmd scripts can restart, upgrade to sync .cmd + double-quote VBS, and uninstall.
[IO.File]::WriteAllText($spec.vbs_path, $spec.legacy_vbs_texts[0])
[IO.File]::WriteAllText($serve.path, $serve.legacy_texts[0])
[IO.File]::WriteAllText($maintain.path, $maintain.legacy_texts[0])
$tasks[$serve.name]=[pscustomobject]@{TaskPath='\';TaskName=$serve.name;Actions=(New-ScheduledTaskAction 'wscript.exe' ('"{0}" "{1}"' -f $spec.vbs_path, $serve.path) $spec.root);State='Ready'}
$tasks[$maintain.name]=[pscustomobject]@{TaskPath='\';TaskName=$maintain.name;Actions=(New-ScheduledTaskAction 'wscript.exe' ('"{0}" "{1}"' -f $spec.vbs_path, $maintain.path) $spec.root);State='Ready'}
if ((Invoke-Management restart) -ne 'started') {throw 'legacy-silent-restart'}
Invoke-Management install
$upgradedVbs = [IO.File]::ReadAllText($spec.vbs_path) -replace "`r`n", "`n"
$expectedVbs = $spec.vbs_text -replace "`r`n", "`n"
if ($upgradedVbs -cne $expectedVbs) {throw 'vbs-not-upgraded'}
$upgradedCmd = [IO.File]::ReadAllText($serve.path)
if ($upgradedCmd -like '*CNODES_SILENT*') {throw 'cmd-not-upgraded'}
Invoke-Management uninstall
if ($tasks.Count -or (Test-Path $serve.path) -or (Test-Path $maintain.path) -or (Test-Path $spec.vbs_path)) {throw 'legacy-silent-uninstall'}
# Legacy cmd.exe action + legacy script text can restart, upgrade to silent, and uninstall.
[IO.File]::WriteAllText($serve.path, $serve.legacy_texts[0])
[IO.File]::WriteAllText($maintain.path, $maintain.legacy_texts[0])
$tasks[$serve.name]=[pscustomobject]@{TaskPath='\';TaskName=$serve.name;Actions=(New-ScheduledTaskAction 'cmd.exe' ('/c ""{0}""' -f $serve.path) $spec.root);State='Ready'}
$tasks[$maintain.name]=[pscustomobject]@{TaskPath='\';TaskName=$maintain.name;Actions=(New-ScheduledTaskAction 'cmd.exe' ('/c ""{0}""' -f $maintain.path) $spec.root);State='Ready'}
if ((Invoke-Management restart) -ne 'started') {throw 'legacy-restart'}
Invoke-Management install
if ($tasks[$serve.name].Actions.Execute -ne 'wscript.exe' -or !(Test-Path $spec.vbs_path)) {throw 'legacy-upgrade'}
# 4) Real Stop-VerifiedProcess must never throw or kill on missing PID or mismatched CreationDate.
function Stop-Process {
    param([int]$Id, [switch]$Force, [string]$ErrorAction)
    throw ('forbidden-unverified-stop-process:' + $Id)
}
$realCode = @'
# MANAGEMENT
'@
$fnStart = $realCode.IndexOf('function Stop-VerifiedProcess(')
$fnEnd = $realCode.IndexOf('function Stop-ProcessTreeResiduals(')
$realFn = $realCode.Substring($fnStart, $fnEnd - $fnStart)
Remove-Item -Path Alias:\Stop-VerifiedProcess -ErrorAction Stop
. ([ScriptBlock]::Create($realFn))
Stop-VerifiedProcess ([pscustomobject]@{ ProcessId = 991002; CreationDate = $t0 })
Stop-VerifiedProcess ([pscustomobject]@{ ProcessId = $PID; CreationDate = $t0.AddYears(-1) })

Invoke-Management uninstall
if ($tasks.Count -or (Test-Path $serve.path) -or (Test-Path $maintain.path) -or (Test-Path $spec.vbs_path)) {throw 'legacy-uninstall'}
'ok'
