$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '../receipt.ps1')
$commit = 'a' * 40
$digest = 'b' * 64
$manifest = @{schema_version=1; commit=$commit; candidate_sha256=$digest; workflow_run_id='12345';archive_sha256=('a'*64)}
$gates = @{baseline_nonempty=$true; no_count_loss=$true; stable_nodes_retained=$true; stable_regions_retained=$true; stable_exits_retained=$true; under_420_seconds=$true}
$result = @{accepted=$true; candidate_sha256=$digest; baseline_sha256=('d'*64); exit_fixture_sha256=('e'*64); sources_sha256=('f'*64); recent_replayed=$false; gates=$gates; seconds=123}
$path = Join-Path ([IO.Path]::GetTempPath()) "cnodes-receipt-$([guid]::NewGuid()).json"
try {
    Write-LiveReceipt $manifest $commit $digest $result $path
    $receipt = Get-Content -Raw -LiteralPath $path | ConvertFrom-Json
    Assert-CandidateIdentity $receipt $commit $digest
    if ($receipt.archive_sha256 -ne $manifest.archive_sha256 -or $receipt.workflow_run_id -ne $manifest.workflow_run_id -or $receipt.baseline_sha256 -ne $result.baseline_sha256) { throw 'Identity lost' }
    # check.ps1 reads both files with ConvertFrom-Json (PSCustomObject).
    $jsonManifest = $manifest | ConvertTo-Json | ConvertFrom-Json
    $jsonResult = $result | ConvertTo-Json -Depth 5 | ConvertFrom-Json
    Write-LiveReceipt $jsonManifest $commit $digest $jsonResult $path
    $receipt = Get-Content -Raw -LiteralPath $path | ConvertFrom-Json
    if ($receipt.archive_sha256 -cne $manifest.archive_sha256) { throw 'JSON archive identity lost' }
    $legacy = $jsonManifest | Select-Object -Property * -ExcludeProperty archive_sha256
    Write-LiveReceipt $legacy $commit $digest $jsonResult $path
    $receipt = Get-Content -Raw -LiteralPath $path | ConvertFrom-Json
    if ($receipt.PSObject.Properties['archive_sha256']) { throw 'Unexpected archive on legacy manifest' }
    $original = (Get-FileHash -LiteralPath $path).Hash
    foreach ($case in 'commit','candidate','run','archive','gate','digest','accepted') {
        $m = $manifest.Clone()
        $r = $result.Clone()
        $r.gates = $gates.Clone()
        switch ($case) {
            commit { $m.commit = '0' * 40 }
            candidate { $r.candidate_sha256 = '0' * 64 }
            archive { $m.archive_sha256 = 'invalid' }
            run { $m.workflow_run_id = '' }
            gate { $r.gates.no_count_loss = $false }
            digest { $r.sources_sha256 = '' }
            accepted { $r.accepted = 'false' }
        }
        $rejected = $false
        try { Write-LiveReceipt $m $commit $digest $r $path } catch { $rejected = $true }
        if (!$rejected -or (Get-FileHash -LiteralPath $path).Hash -ne $original) { throw "Failed receipt case $case" }
    }
    Write-Output 'Receipt contract passed (3 positive, 7 rejection cases)'
} finally {
    if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path }
}
