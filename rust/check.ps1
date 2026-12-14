[CmdletBinding()]
param(
    [ValidateSet('Fast','Offline','CI','Full','Bench')][string]$Suite = 'Fast',
    [string]$Baseline,
    [ValidateRange(2,1000)][int]$Samples = 8
)
$ErrorActionPreference = 'Stop'
function Invoke-CheckedCommand {
    param([string]$Program,[string[]]$Arguments)
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program $Arguments exited $LASTEXITCODE" }
}
Push-Location (Split-Path $PSScriptRoot -Parent)
$names = @('CNODES_CONFIG','CNODES_ROOT','CNODES_PROFILE','CNODES_BASELINE','CNODES_SAMPLES','CNODES_FAIL_SWITCH','CNODES_FAIL_SECONDARY','CNODES_FIXTURE_DELAY','CARGO_TARGET_DIR','CARGO_NET_OFFLINE','CNODES_MEASURE')
$previous = @{}
try {
    foreach ($name in $names) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name,'Process')
        Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
    }
    if ($Suite -in 'Fast','Offline','Bench') { $env:CARGO_NET_OFFLINE = 'true' }
    Invoke-CheckedCommand python @('-B','rust/test-support/test_live_gate.py')
    $manifest = @('--manifest-path','rust\Cargo.toml')
    $workspace = @('--locked','--workspace') + $manifest
    Invoke-CheckedCommand cargo (@('fmt','--all') + $manifest + @('--','--check'))
    Invoke-CheckedCommand cargo (@('clippy','--all-targets') + $workspace + @('--','-D','warnings'))
    $tests = @('test') + $workspace
    if ($Suite -ne 'Full') {
        # These three tests need the workstation's real core and Country.mmdb.
        $tests += @('--','--skip','fix_subscription_drops_invalid_proxy_and_groups','--skip','temp_core_prepares_starts_serves_api_and_closes','--skip','build_dry_run_writes_preview')
    }
    if ($IsWindows -or $env:OS -eq 'Windows_NT') {
        $limit = (Get-Date).AddMinutes(20)
        $busy = $null
        while ([Threading.Mutex]::TryOpenExisting('Global\clash-eval-cnodes-maintenance',[ref]$busy)) {
            $busy.Dispose()
            if ((Get-Date) -ge $limit) { throw 'Maintenance is still active. No CLI tests were started.' }
            Write-Host 'Waiting for the existing maintenance operation to release the lock.'
            Start-Sleep -Seconds 15
        }
    }
    Invoke-CheckedCommand cargo $tests
    if ($Suite -eq 'Fast') { return }
    $compiler = Join-Path $env:windir 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    Invoke-CheckedCommand $compiler @('/nologo','/out:rust\target\fixture-core.exe','rust\test-support\FixtureCore.cs')
    $env:CNODES_PROFILE = 'candidate/release'
    Invoke-CheckedCommand cargo (@('build','--locked','--release','--target-dir','rust\target\candidate') + $manifest)
    $report = "rust/target/check-$Suite.json"
    $metadata = [ordered]@{suite=$Suite; candidate=(Get-FileHash rust/target/candidate/release/cnodes.exe).Hash; passed=$false}
    $metadata | ConvertTo-Json | Set-Content $report
    if ($Suite -eq 'Bench') {
        if (!$Baseline) { $Baseline = 'rust/target/baselines/f180d29/cnodes.exe' }
        if (!(Test-Path -LiteralPath $Baseline -PathType Leaf)) { throw 'Supply -Baseline <previous cnodes.exe>' }
        $env:CNODES_BASELINE = (Resolve-Path -LiteralPath $Baseline).Path
        if ($env:CNODES_BASELINE -eq (Resolve-Path rust/target/candidate/release/cnodes.exe).Path) { throw 'Choose a frozen copy of the baseline' }
        $metadata.baseline=(Get-FileHash $env:CNODES_BASELINE).Hash
        $metadata.samples=$Samples
        $env:CNODES_SAMPLES = $Samples
        Invoke-CheckedCommand node @('rust/test-support/replay.cjs') | Tee-Object -FilePath rust/target/benchmark.jsonl
        $rows = Get-Content rust/target/benchmark.jsonl | ConvertFrom-Json
        $metadata.medians = @{}
        $regressions = @()
        foreach ($stage in 'scan','verify') {
            foreach ($side in 'A','B') {
                $samplesForSide = @($rows | Where-Object { $_.label -like "$stage-$side*" } | Sort-Object seconds)
                if ($samplesForSide.Count -ne 3) { throw 'Incomplete benchmark' }
                $metadata.medians["$stage-$side"] = $samplesForSide[1].seconds
                Write-Host "$stage $side median $($samplesForSide[1].seconds) s"
            }
            $pct=100*($metadata.medians["$stage-B"]/$metadata.medians["$stage-A"]-1)
            Write-Host ("{0} change {1:N2}%" -f $stage,$pct)
            if ($pct -gt 5) { $regressions += $stage }
        }
        $metadata.regressions=$regressions
        $metadata | ConvertTo-Json | Set-Content $report
        if ($regressions.Count) { throw "Median regression over 5% in $regressions. See rust/target/benchmark.jsonl" }
    } else {
        Invoke-CheckedCommand node @('rust/test-support/replay.cjs','--smoke') | Tee-Object -FilePath rust/target/smoke.jsonl
    }
    $metadata.passed=$true
    $metadata | ConvertTo-Json | Set-Content $report
} finally {
    foreach ($name in $previous.Keys) { if ($null -eq $previous[$name]) { Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue } else { [Environment]::SetEnvironmentVariable($name,$previous[$name],"Process") } }
    Pop-Location
}
