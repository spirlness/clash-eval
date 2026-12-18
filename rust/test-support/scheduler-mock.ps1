$ErrorActionPreference = 'Stop'
$tasks = @{}
$events = [Collections.Generic.List[string]]::new()
$spec = $env:CNODES_TASK_PLAN | ConvertFrom-Json
$serve = $spec.items[0]
$maintain = $spec.items[1]
function Get-ScheduledTask { $tasks.Values }
function New-ScheduledTaskAction($Execute,$Argument,$WorkingDirectory) {
    [pscustomobject]@{ Execute=$Execute; Arguments=$Argument; WorkingDirectory=$WorkingDirectory }
}
function New-ScheduledTaskTrigger { }
function New-ScheduledTaskSettingsSet { }
function Export-ScheduledTask($TaskPath,$TaskName) { $tasks[$TaskName] | ConvertTo-Json -Compress }
function Register-ScheduledTask($TaskPath,$TaskName,$Action,$Xml,$Trigger,$Description,$Settings,[switch]$Force) {
    if ($Xml) { $tasks[$TaskName] = $Xml | ConvertFrom-Json; return }
    if ($fail -eq $TaskName) { throw 'register-failed' }
    $tasks[$TaskName]=[pscustomobject]@{TaskPath=$TaskPath;TaskName=$TaskName;Actions=$Action;State='Ready'}
}
function Unregister-ScheduledTask($TaskName,$TaskPath,$Confirm) {
    if ($fail -eq $TaskName) { throw 'remove-failed' }
    $tasks.Remove($TaskName)
}
function Start-ScheduledTask($TaskName,$TaskPath,$InputObject) {
    if ($InputObject) { $TaskName=$InputObject.TaskName }
    $tasks[$TaskName].State='Running'
    $events.Add('start-'+$TaskName)
}
function Stop-ScheduledTask($InputObject) {
    $InputObject.State='Ready'
    $events.Add('stop-'+$InputObject.TaskName)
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
if ($tasks.Count -or (Test-Path $serve.path) -or (Test-Path $maintain.path)) {throw 'rollback'}
$fail=''
Invoke-Management install
if ($tasks.Count -ne 2 -or (Invoke-Management restart) -ne 'started') {throw 'restart'}
if (($events -join ',') -ne 'start-custom-serve,stop-custom-serve,start-custom-serve') { throw 'wrong instance' }
$original = [IO.File]::ReadAllText($maintain.path)
$maintain.text,$maintain.alternate=$maintain.alternate,$maintain.text
$fail=$maintain.name
Assert-Failure install 'register-failed'
if ($tasks.Count -ne 2 -or [IO.File]::ReadAllText($maintain.path) -cne $original) {throw 'lost previous installation'}
Assert-Failure uninstall 'remove-failed'
if ($tasks.Count -ne 2 -or !(Test-Path $serve.path)) {throw 'partial uninstall'}
$fail=''
$tasks[$serve.name].Actions.Execute='other.exe'
Assert-Failure restart '*custom-serve*'
Assert-Failure uninstall '*custom-serve*'
Assert-Failure install '*custom-serve*'
$tasks[$serve.name].Actions.Execute='cmd.exe'
Invoke-Management uninstall
if ($tasks.Count -or (Test-Path $serve.path) -or (Test-Path $maintain.path)) {throw 'uninstall'}
'ok'
