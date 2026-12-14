[CmdletBinding()]
param(
    [ValidateSet('Fast','CI','Full','Bench')][string]$Suite = 'Fast',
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
$names = @('CNODES_CONFIG','CNODES_ROOT','CNODES_PROFILE','CNODES_BASELINE','CNODES_SAMPLES','CNODES_FAIL_SWITCH','CNODES_FAIL_SECONDARY','CNODES_FIXTURE_DELAY','CARGO_TARGET_DIR')
$previous = @{}
try {
    foreach ($name in $names) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name,'Process')
        Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
    }
    $manifest = @('--manifest-path','rust\Cargo.toml')
    $workspace = @('--locked','--workspace') + $manifest
    Invoke-CheckedCommand cargo (@('fmt','--all') + $manifest + @('--','--check'))
    Invoke-CheckedCommand cargo (@('clippy','--all-targets') + $workspace + @('--','-D','warnings'))
    $tests = @('test') + $workspace
    if ($Suite -ne 'Full') {
        # These three tests need the workstation's real core and Country.mmdb.
        $tests += @('--','--skip','fix_subscription_drops_invalid_proxy_and_groups','--skip','temp_core_prepares_starts_serves_api_and_closes','--skip','build_dry_run_writes_preview')
    }
    Invoke-CheckedCommand cargo $tests
    if ($Suite -eq 'Fast') { return }
    $compiler = Join-Path $env:windir 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    Invoke-CheckedCommand $compiler @('/nologo','/out:rust\target\fixture-core.exe','rust\test-support\FixtureCore.cs')
    $env:CNODES_PROFILE = 'candidate/release'
    Invoke-CheckedCommand cargo (@('build','--locked','--release','--target-dir','rust\target\candidate') + $manifest)
    if ($Suite -eq 'Bench') {
        if (!$Baseline) { $Baseline = 'rust/target/baselines/f180d29/cnodes.exe' }
        if (!(Test-Path -LiteralPath $Baseline -PathType Leaf)) { throw 'Supply -Baseline <previous cnodes.exe>' }
        $env:CNODES_BASELINE = (Resolve-Path -LiteralPath $Baseline).Path
        $env:CNODES_SAMPLES = $Samples
        Invoke-CheckedCommand node @('rust/test-support/replay.cjs') | Tee-Object -FilePath rust/target/benchmark.jsonl
        $rows = Get-Content rust/target/benchmark.jsonl | ConvertFrom-Json
        foreach ($stage in 'scan','verify') {
            foreach ($side in 'A','B') {
                $samplesForSide = @($rows | Where-Object { $_.label -like "$stage-$side*" } | Sort-Object seconds)
                if ($samplesForSide.Count -ne 3) { throw 'Incomplete benchmark' }
                Write-Host "$stage $side median $($samplesForSide[1].seconds) s"
            }
        }
    } else {
        Invoke-CheckedCommand node @('rust/test-support/replay.cjs','--smoke')
    }
} finally {
    foreach ($name in $previous.Keys) { if ($null -eq $previous[$name]) { Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue } else { [Environment]::SetEnvironmentVariable($name,$previous[$name],"Process") } }
    Pop-Location
}
