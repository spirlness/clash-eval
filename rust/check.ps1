[CmdletBinding()]
param(
    [ValidateSet('Fast','Offline','CI','Full','Bench','Live')][string]$Suite = 'Fast',
    [ValidateSet('Auto','Debug','Release','CandidateRelease')][string]$BuildProfile = 'Auto',
    [ValidateSet('','transactions','pool','direct-core')][string]$SmokeShard = '',
    [switch]$SkipFmt,
    [switch]$SkipReplay,
    [switch]$ReplayOnly,
    [string]$Baseline,
    [string]$BaselineHash,
    [string]$Mihomo = $env:CNODES_TEST_MIHOMO,
    [string]$CountryDb = $env:CNODES_TEST_COUNTRY_MMDB,
    [string]$ExitFixture,
    [string]$Candidate,
    [string]$CandidateHash,
    [string]$Sources = 'config/sources.txt',
    [string]$BasePool,
    [string]$VerifiedSeed,
    [string]$LiveReceipt,
    [string]$Config = 'config/settings.yaml',
    [ValidateRange(2,1000)][int]$Samples = 8
)
$ErrorActionPreference = 'Stop'
function Invoke-CheckedCommand {
    param([string]$Program,[string[]]$Arguments)
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program $Arguments exited $LASTEXITCODE" }
}
function Wait-MaintenanceLock {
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
}
if ($Candidate -and ($CandidateHash -notmatch '^[a-fA-F0-9]{64}$' -or $Suite -eq 'Fast')) { throw 'Use a non-Fast suite with -CandidateHash SHA256' }
if ($CandidateHash -and !$Candidate) { throw 'Supply -Candidate with -CandidateHash' }
    if ($LiveReceipt -and $Suite -ne 'Live') { throw '-LiveReceipt requires -Suite Live' }
if ($SkipReplay -and $ReplayOnly) { throw '-SkipReplay and -ReplayOnly cannot be used together' }
if ($SkipReplay -and $Suite -ne 'CI') { throw '-SkipReplay is only valid with -Suite CI' }
if ($ReplayOnly -and $Suite -ne 'CI') { throw '-ReplayOnly is only valid with -Suite CI' }
if ($SmokeShard -and $Suite -ne 'CI') { throw '-SmokeShard is only valid with -Suite CI' }
if ($BuildProfile -notin 'Auto','CandidateRelease' -and $Suite -ne 'CI') { throw "-BuildProfile $BuildProfile is only valid with -Suite CI" }
Push-Location (Split-Path $PSScriptRoot -Parent)
$names = @('CNODES_REPLAY_EXE','CNODES_REJECT_IN_USER','CNODES_FAIL_SWITCH_LANES','CNODES_FAIL_HS','CNODES_SLOW_FIRST','CNODES_TIMEOUT_BURST','CNODES_FAIL_LANES','CNODES_CRASH_PHASE','CNODES_PRIMARY_FAULT','CNODES_CONFIG','CNODES_ROOT','CNODES_PROFILE','CNODES_BASELINE','CNODES_SAMPLES','CNODES_FAIL_SWITCH','CNODES_FAIL_SECONDARY','CNODES_FIXTURE_DELAY','CNODES_INTERRUPT_DELAY','CARGO_TARGET_DIR','CARGO_NET_OFFLINE','CNODES_MEASURE','CNODES_TEST_MIHOMO','CNODES_TEST_COUNTRY_MMDB')
$previous = @{}
try {
    foreach ($name in $names) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name,'Process')
        Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
    }
    $resolvedProfile = if ($BuildProfile -eq 'Auto') {
        if ($Suite -eq 'CI') { 'Debug' } else { 'CandidateRelease' }
    } else {
        $BuildProfile
    }
    switch ($resolvedProfile) {
        'Debug' {
            $profileDir = 'debug'
            $candidateExe = 'rust/target/debug/cnodes.exe'
            $buildArgs = @('build','--locked','--bin','cnodes')
        }
        'Release' {
            $profileDir = 'release'
            $candidateExe = 'rust/target/release/cnodes.exe'
            $buildArgs = @('build','--locked','--release')
        }
        'CandidateRelease' {
            $profileDir = 'candidate/release'
            $candidateExe = 'rust/target/candidate/release/cnodes.exe'
            $buildArgs = @('build','--locked','--release','--target-dir','rust\target\candidate')
        }
    }
    if ($Candidate) {
        $candidateExe = (Resolve-Path -LiteralPath $Candidate).Path
        if ((Get-FileHash -LiteralPath $candidateExe).Hash -ne $CandidateHash) { throw 'Candidate SHA256 mismatch' }
        $env:CNODES_REPLAY_EXE = $candidateExe
        $profileDir = 'external'
    }
    $report = if ($SmokeShard) { "rust/target/check-$Suite-$SmokeShard.json" } else { "rust/target/check-$Suite.json" }
    $smokePath = if ($SmokeShard) { "rust/target/smoke-$SmokeShard.jsonl" } else { "rust/target/smoke.jsonl" }
    New-Item -ItemType Directory -Force rust/target | Out-Null
    $metadata = [ordered]@{suite=$Suite; profile=$profileDir; started=(Get-Date -Format o); smokeCompleted=$false; passed=$false}
    if ($SmokeShard) { $metadata.shard = $SmokeShard }
    $metadata | ConvertTo-Json | Set-Content $report
    $manifest = @('--manifest-path','rust\Cargo.toml')
    if (!$ReplayOnly) {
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
        $workspace = @('--locked','--workspace') + $manifest
        if (!$SkipFmt) {
            Invoke-CheckedCommand cargo (@('fmt','--all') + $manifest + @('--','--check'))
        }
        Invoke-CheckedCommand cargo (@('clippy','--all-targets') + $workspace + @('--','-D','warnings'))
        $tests = @('test') + $workspace
        Wait-MaintenanceLock
        Invoke-CheckedCommand cargo $tests
        if ($Suite -in 'Full','Live') {
            Invoke-CheckedCommand cargo (@('test','--locked','-p','cnodes-core','--test','core','--test','build_pc') + $manifest + @('--','--ignored'))
            Invoke-CheckedCommand cargo (@('test','--locked','-p','cnodes-test-support') + $manifest + @('--','--ignored'))
        }
        if ($Suite -eq 'Fast') { $metadata.passed=$true; $metadata | ConvertTo-Json | Set-Content $report; return }
        $compiler = Join-Path $env:windir 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
        Invoke-CheckedCommand $compiler @('/nologo','/out:rust\target\fixture-core.exe','rust\test-support\FixtureCore.cs')
        if (!$Candidate) { Invoke-CheckedCommand cargo ($buildArgs + $manifest) }
    } else {
        foreach ($artifact in 'rust/target/fixture-core.exe',$candidateExe) {
            if (!(Test-Path -LiteralPath $artifact -PathType Leaf) -or !(Get-Item -LiteralPath $artifact).Length) { throw "Missing or empty prerequisite $artifact" }
        }
        Wait-MaintenanceLock
    }
    $env:CNODES_PROFILE = $profileDir
    $metadata.candidate=(Get-FileHash -LiteralPath $candidateExe).Hash
    if ($Candidate -and $metadata.candidate -ne $CandidateHash) { throw 'Candidate changed' }
    $metadata | ConvertTo-Json | Set-Content $report
    if ($SkipReplay) {
        $metadata.passed=$true
        $metadata | ConvertTo-Json | Set-Content $report
        return
    }
    $reuse = $false
    if ($Suite -eq 'Live') {
        $fullReport = 'rust/target/check-Full.json'
        if (Test-Path -LiteralPath $fullReport) {
            $full = Get-Content -Raw $fullReport | ConvertFrom-Json
            $reuse = ($full.passed -eq $true) -and ($full.smokeCompleted -eq $true) -and $full.candidate -eq $metadata.candidate -and $full.mihomo -eq $metadata.mihomo -and $full.countryDb -eq $metadata.countryDb
        }
        $metadata.reusedFullSmoke = $reuse
        if ($reuse) { $metadata.smokeCompleted = $true }
    }
    if ($Suite -eq 'Bench') {
        if (!$Baseline) { $Baseline = 'rust/target/baselines/f180d29/cnodes.exe' }
        if (!(Test-Path -LiteralPath $Baseline -PathType Leaf)) { throw 'Supply -Baseline <previous cnodes.exe>' }
        $env:CNODES_BASELINE = (Resolve-Path -LiteralPath $Baseline).Path
        if ($env:CNODES_BASELINE -eq (Resolve-Path -LiteralPath $candidateExe).Path) { throw 'Choose a frozen copy of the baseline' }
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
        $replayArgs = if ($SmokeShard) {
            @('rust/test-support/replay.cjs','--smoke-shard',$SmokeShard)
        } else {
            @('rust/test-support/replay.cjs','--smoke')
        }
        Invoke-CheckedCommand node $replayArgs | Tee-Object -FilePath $smokePath
        $metadata.smokeCompleted = $true
    }
    if ($Suite -eq 'Live') {
        $liveArgs = @('run','--locked','--quiet','-p','cnodes-test-support') + $manifest +
            @('--','live','--config',$Config,'--candidate-hash',$metadata.candidate)
        $sourceCount = @(Get-Content -LiteralPath $Sources | Where-Object { $_ -match '^\s*[^#\s]' }).Count
        $liveArgs += @('--candidate',$candidateExe,'--sources',$Sources,'--expected-sources',"$sourceCount",'--sources-hash',(Get-FileHash -LiteralPath $Sources).Hash)
        if ($BasePool) { $liveArgs += @('--base-pool',$BasePool) }
        if ($VerifiedSeed) { $liveArgs += @('--verified-seed',$VerifiedSeed) }
        if ($Baseline) { $liveArgs += @('--baseline',$Baseline) }
        if ($BaselineHash) { $liveArgs += @('--baseline-hash',$BaselineHash) }
        if ($ExitFixture) { $liveArgs += @('--exit-fixture',$ExitFixture) }
        $metadata | ConvertTo-Json | Set-Content $report
        Invoke-CheckedCommand cargo $liveArgs
        $liveResult = Get-Content -Raw rust/target/live-result.json | ConvertFrom-Json
        $ExitFixtureHash = if ($ExitFixture) { (Get-FileHash -LiteralPath $ExitFixture).Hash.ToLowerInvariant() } else { '' }
        $metadata.evidence = $liveResult.evidence
        if ($LiveReceipt) {
            $receipt = [ordered]@{
                schema_version = 1
                commit = (git rev-parse HEAD).Trim()
                candidate_sha256 = $metadata.candidate
                baseline_sha256 = $BaselineHash
                exit_fixture_sha256 = $ExitFixtureHash
                sources_sha256 = (Get-FileHash -LiteralPath $Sources).Hash.ToLowerInvariant()
                accepted = ($liveResult.accepted -eq $true)
                gates = $liveResult.gates
                seconds = $liveResult.seconds
            }
            $receiptDir = Split-Path -Parent $LiveReceipt
            if ($receiptDir) { New-Item -ItemType Directory -Force $receiptDir | Out-Null }
            $receipt | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $LiveReceipt -Encoding utf8
            if (-not $receipt.accepted) { throw 'Live receipt did not pass all gates' }
        }
    }
    if ((Get-FileHash -LiteralPath $candidateExe).Hash -ne $metadata.candidate) { throw 'Candidate changed during verification' }
    $metadata.passed=$true
    $metadata | ConvertTo-Json | Set-Content $report
} finally {
    foreach ($name in $previous.Keys) { if ($null -eq $previous[$name]) { Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue } else { [Environment]::SetEnvironmentVariable($name,$previous[$name],"Process") } }
    Pop-Location
}
