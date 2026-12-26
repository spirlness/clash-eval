# Shared by Live and isolated contract tests.
function Assert-CandidateIdentity($Identity, $Commit, $Digest) {
    if ($Identity.schema_version -ne 1 -or $Commit -notmatch '^[a-f0-9]{40}$' -or
        $Identity.commit -ne $Commit -or $Digest -notmatch '^[a-f0-9]{64}$' -or
        $Identity.candidate_sha256 -ne $Digest -or "$($Identity.workflow_run_id)" -notmatch '^[1-9][0-9]*$') {
        throw 'Candidate manifest identity mismatch'
    }
}

function Write-LiveReceipt($Identity, $Commit, $Digest, $Result, $Destination) {
    Assert-CandidateIdentity $Identity $Commit $Digest
    if ($Result.accepted -isnot [bool] -or !$Result.accepted -or $Result.candidate_sha256 -ne $Digest) {
        throw 'Live result missing or not accepted'
    }
    foreach ($key in 'baseline_nonempty','no_count_loss','stable_nodes_retained','stable_regions_retained','stable_exits_retained','under_420_seconds') {
        if ($Result.gates.$key -isnot [bool] -or !$Result.gates.$key) { throw "Gate failed or missing $key" }
    }
    foreach ($key in 'baseline_sha256','exit_fixture_sha256','sources_sha256') {
        if ($Result.$key -notmatch '^[a-f0-9]{64}$' -or !$Result.$key) { throw "Invalid digest $key" }
    }
    $receipt = [ordered]@{
        schema_version = 1
        commit = $Commit
        workflow_run_id = "$($Identity.workflow_run_id)"
        candidate_sha256 = $Digest.ToLowerInvariant()
        baseline_sha256 = $Result.baseline_sha256
        exit_fixture_sha256 = $Result.exit_fixture_sha256
        sources_sha256 = $Result.sources_sha256
        recent_replayed = $Result.recent_replayed
        gates = $Result.gates
        seconds = $Result.seconds
        accepted = $true
    }
    if ($Identity.PSObject.Properties['archive_sha256'] -or ($Identity -is [System.Collections.IDictionary] -and $Identity.Contains('archive_sha256'))) {
        if ($Identity.archive_sha256 -cnotmatch '^[a-f0-9]{64}$') { throw 'Invalid archive digest' }
        $receipt['archive_sha256'] = $Identity.archive_sha256
    }
    $path = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)
    [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path)) | Out-Null
    $temp = "$path.$([guid]::NewGuid()).tmp"
    try {
        [IO.File]::WriteAllText($temp, ($receipt | ConvertTo-Json -Depth 6))
        [IO.File]::Move($temp, $path, $true)
    } finally {
        if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp }
    }
}
