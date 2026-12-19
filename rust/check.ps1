[CmdletBinding()]
param(
    [ValidateSet('Fast','Offline','CI','Full','Bench','Live')][string]$Suite = 'Fast',
    [string]$Baseline,
    [string]$BaselineHash,
    [string]$Mihomo = $env:CNODES_TEST_MIHOMO,
    [string]$CountryDb = $env:CNODES_TEST_COUNTRY_MMDB,
    [string]$ExitFixture,
    [string]$Config = 'config/settings.yaml',
    [ValidateRange(2,1000)][int]$Samples = 8
)
$ErrorActionPreference = 'Stop'
function Invoke-CheckedCommand {
    param([string]$Program,[string[]]$Arguments)
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program $Arguments exited $LASTEXITCODE" }
}
Push-Location (Split-Path $PSScriptRoot -Parent)
$names = @('CNODES_REJECT_IN_USER','CNODES_FAIL_SWITCH_LANES','CNODES_FAIL_HS','CNODES_SLOW_FIRST','CNODES_TIMEOUT_BURST','CNODES_FAIL_LANES','CNODES_CRASH_PHASE','CNODES_PRIMARY_FAULT','CNODES_CONFIG','CNODES_ROOT','CNODES_PROFILE','CNODES_BASELINE','CNODES_SAMPLES','CNODES_FAIL_SWITCH','CNODES_FAIL_SECONDARY','CNODES_FIXTURE_DELAY','CNODES_INTERRUPT_DELAY','CARGO_TARGET_DIR','CARGO_NET_OFFLINE','CNODES_MEASURE','CNODES_TEST_MIHOMO','CNODES_TEST_COUNTRY_MMDB')
$previous = @{}
try {
    foreach ($name in $names) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name,'Process')
        Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
    }
    $report = "rust/target/check-$Suite.json"
    New-Item -ItemType Directory -Force rust/target | Out-Null
    $metadata = [ordered]@{suite=$Suite; started=(Get-Date -Format o); passed=$false}
    $metadata | ConvertTo-Json | Set-Content $report
    if ($Suite -in 'Full','Live') {
        if (!$Mihomo) { $Mihomo = 'C:\Program Files\Clash Verge\verge-mihomo.exe' }
        if (!$CountryDb) { $CountryDb = 'coretest/Country.mmdb' }
        foreach ($file in $Mihomo,$CountryDb) {
            if (!(Test-Path -LiteralPath $file -PathType Leaf) -or !(Get-Item -LiteralPath $file).Length) { throw "Missing or empty prerequisite $file" }
        }
        $env:CNODES_TEST_MIHOMO = (Resolve-Path -LiteralPath $Mihomo).Path
        $env:CNODES_TEST_COUNTRY_MMDB = (Resolve-Path -LiteralPath $CountryDb).Path
        $metadata.mihomo = (Get-FileHash -LiteralPath $Mihomo).Hash
        $metadata.countryDb = (Get-FileHash -LiteralPath $CountryDb).Hash
        Invoke-CheckedCommand $env:CNODES_TEST_MIHOMO @('-v')
    }
    if ($Suite -in 'Fast','Offline','Bench') { $env:CARGO_NET_OFFLINE = 'true' }
    Invoke-CheckedCommand python @('-B','rust/test-support/test_live_gate.py')
    Invoke-CheckedCommand python @('-B','rust/test-support/test_live_unit.py')
    $manifest = @('--manifest-path','rust\Cargo.toml')
    $workspace = @('--locked','--workspace') + $manifest
    Invoke-CheckedCommand cargo (@('fmt','--all') + $manifest + @('--','--check'))
    Invoke-CheckedCommand cargo (@('clippy','--all-targets') + $workspace + @('--','-D','warnings'))
    $tests = @('test') + $workspace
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
    if ($Suite -in 'Full','Live') {
        Invoke-CheckedCommand cargo (@('test','--locked','-p','cnodes-core','--test','core','--test','build_pc') + $manifest + @('--','--ignored'))
    }
    if ($Suite -eq 'Fast') { $metadata.passed=$true; $metadata | ConvertTo-Json | Set-Content $report; return }
    $compiler = Join-Path $env:windir 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    Invoke-CheckedCommand $compiler @('/nologo','/out:rust\target\fixture-core.exe','rust\test-support\FixtureCore.cs')
    $env:CNODES_PROFILE = 'candidate/release'
    Invoke-CheckedCommand cargo (@('build','--locked','--release','--target-dir','rust\target\candidate') + $manifest)
    $metadata.candidate=(Get-FileHash rust/target/candidate/release/cnodes.exe).Hash
    $metadata | ConvertTo-Json | Set-Content $report
    $reuse = $false
    if ($Suite -eq 'Live') {
        $fullReport = 'rust/target/check-Full.json'
        if (Test-Path -LiteralPath $fullReport) {
            $full = Get-Content -Raw $fullReport | ConvertFrom-Json
            $reuse = $full.passed -and $full.candidate -eq $metadata.candidate -and $full.mihomo -eq $metadata.mihomo -and $full.countryDb -eq $metadata.countryDb
        }
        $metadata.reusedFullSmoke = $reuse
    }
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
    } elseif (!$reuse) {
        Invoke-CheckedCommand node @('rust/test-support/replay.cjs','--smoke') | Tee-Object -FilePath rust/target/smoke.jsonl
    }
    if ($Suite -eq 'Live') {
        $liveArgs = @('-B','rust/test-support/live.py','--config',$Config,'--candidate-hash',$metadata.candidate)
        if ($Baseline) { $liveArgs += @('--baseline',$Baseline) }
        if ($BaselineHash) { $liveArgs += @('--baseline-hash',$BaselineHash) }
        if ($ExitFixture) { $liveArgs += @('--exit-fixture',$ExitFixture) }
        Invoke-CheckedCommand python @('-B','rust/test-support/test_live.py')
        $metadata | ConvertTo-Json | Set-Content $report
        Invoke-CheckedCommand python $liveArgs
        $metadata.evidence = (Get-Content -Raw rust/target/live-result.json | ConvertFrom-Json).evidence
    }
    $metadata.passed=$true
    $metadata | ConvertTo-Json | Set-Content $report
} finally {
    foreach ($name in $previous.Keys) { if ($null -eq $previous[$name]) { Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue } else { [Environment]::SetEnvironmentVariable($name,$previous[$name],"Process") } }
    Pop-Location
}
