# Switch runbook steps 4 and 7 (J6-PLAN.md / N3e): copies the local launcher mirror written by
# `release-pack.ps1 -Mirror` or `release-prepare.ps1` to the master's client-libs\launcher (/update2)
# in this order: blobs and patches, then <version>.json, latest.txt last.
#
# When -Platforms is specified (recommended for N3e), only manifests, pointers, and referenced
# blobs/patches for those platforms are synced; unselected platforms' latest.txt on -Server are
# verified byte-for-byte unchanged.
param(
    [string]$Mirror = (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'rdi-release\launcher'),
    [string]$Server = '\\rdi6\rdi\master\client-libs\launcher',
    [ValidateSet('windows-x64', 'linux-x64', 'macos-arm64')]
    [string[]]$Platforms = @(),
    [string]$Log = (Join-Path $env:TEMP 'rdi-release-sync.log')
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
function Say([string]$t) { $t | Add-Content $Log -Encoding utf8; $t }
function Sha1([string]$p) { (Get-FileHash -LiteralPath $p -Algorithm SHA1).Hash.ToLower() }
function Put([string]$rel) {
    $src = Join-Path $Mirror $rel
    $dst = Join-Path $Server $rel
    if ((Test-Path -LiteralPath $dst) -and ((Get-Item -LiteralPath $dst).Length -eq (Get-Item -LiteralPath $src).Length) -and ((Sha1 $dst) -eq (Sha1 $src))) { return 'same' }
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dst) | Out-Null
    $part = "$dst.part"
    Copy-Item -LiteralPath $src -Destination $part -Force
    if ((Sha1 $part) -ne (Sha1 $src)) { Remove-Item -LiteralPath $part -Force; throw "copy of $rel does not match" }
    Move-Item -LiteralPath $part -Destination $dst -Force
    return 'copied'
}
$allKnownPlatforms = @('windows-x64', 'linux-x64', 'macos-arm64')
$scopeLabel = if ($Platforms.Count -gt 0) { $Platforms -join ',' } else { 'ALL' }
Say ""
Say "##### release-sync-launcher $(Get-Date -Format s)  [$scopeLabel]  $Mirror -> $Server"
try {
    if (-not (Test-Path -LiteralPath $Mirror -PathType Container)) { throw "mirror $Mirror not found" }
    New-Item -ItemType Directory -Force -Path $Server | Out-Null

    # Snapshot unselected platforms' pointers before syncing so we can prove they never changed.
    $unselectedSnapshots = @{}
    if ($Platforms.Count -gt 0) {
        foreach ($p in $allKnownPlatforms) {
            if ($p -notin $Platforms) {
                $ptr = Join-Path $Server "$p\latest.txt"
                if (Test-Path -LiteralPath $ptr -PathType Leaf) {
                    $unselectedSnapshots[$p] = (Sha1 $ptr)
                } else {
                    $unselectedSnapshots[$p] = $null
                }
            }
        }
    }

    $allMirror = @(Get-ChildItem -LiteralPath $Mirror -Recurse -File -Name)
    if ($Platforms.Count -gt 0) {
        $selectedSet = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
        $stage2 = @()
        $stage3 = @()
        $neededBlobs = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
        $neededPatches = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
        foreach ($p in $Platforms) {
            $pDir = Join-Path $Mirror $p
            if (-not (Test-Path -LiteralPath $pDir -PathType Container)) { throw "selected platform $p not found in mirror $Mirror" }
            $latestRel = "$p\latest.txt"
            if (-not (Test-Path -LiteralPath (Join-Path $Mirror $latestRel) -PathType Leaf)) { throw "missing $latestRel in mirror $Mirror" }
            $stage3 += $latestRel
            $null = $selectedSet.Add($latestRel)
            foreach ($mf in @(Get-ChildItem -LiteralPath $pDir -File -Filter '*.json')) {
                $rel = "$p\$($mf.Name)"
                $stage2 += $rel
                $null = $selectedSet.Add($rel)
                $parsed = Get-Content -LiteralPath $mf.FullName -Raw | ConvertFrom-Json
                foreach ($f in @($parsed.files)) {
                    $blobRel = "blobs\$($f.sha1).zst"
                    if (Test-Path -LiteralPath (Join-Path $Mirror $blobRel) -PathType Leaf) {
                        $null = $neededBlobs.Add($blobRel)
                    } else {
                        throw "manifest $rel references missing blob $blobRel"
                    }
                    foreach ($patch in @($f.patches)) {
                        $patchRel = "patches\$($patch.from)-$($f.sha1).zst"
                        if (Test-Path -LiteralPath (Join-Path $Mirror $patchRel) -PathType Leaf) {
                            $null = $neededPatches.Add($patchRel)
                        }
                    }
                }
            }
        }
        $stage1 = @($neededBlobs) + @($neededPatches) | Sort-Object -Unique
        foreach ($r in $stage1) { $null = $selectedSet.Add($r) }
        $syncList = @($stage1) + @($stage2) + @($stage3)
    } else {
        $stage1 = @($allMirror | Where-Object { $_ -like 'blobs\*' -or $_ -like 'patches\*' })
        $stage3 = @($allMirror | Where-Object { (Split-Path -Leaf $_) -eq 'latest.txt' })
        $stage2 = @($allMirror | Where-Object { $_ -notin $stage1 -and $_ -notin $stage3 })
        $syncList = $allMirror
    }

    foreach ($stage in @(@('1 blobs and patches', $stage1), @('2 manifests', $stage2), @('3 latest.txt', $stage3))) {
        $copied = 0; $same = 0
        foreach ($rel in @($stage[1])) { if ((Put $rel) -eq 'copied') { $copied++ } else { $same++ } }
        Say "stage $($stage[0]): copied $copied, already there $same"
        if ($stage[0] -like '2*') { foreach ($rel in @($stage[1])) { Say "   $rel" } }
    }

    $bad = 0
    foreach ($rel in $syncList) {
        if ((Sha1 (Join-Path $Server $rel)) -ne (Sha1 (Join-Path $Mirror $rel))) { $bad++; Say "MISMATCH $rel" }
    }
    foreach ($p in $unselectedSnapshots.Keys) {
        $ptr = Join-Path $Server "$p\latest.txt"
        $before = $unselectedSnapshots[$p]
        $after = if (Test-Path -LiteralPath $ptr -PathType Leaf) { Sha1 $ptr } else { $null }
        if ($before -ne $after) {
            $bad++
            Say "UNEXPECTED CHANGE on unselected platform pointer $p\latest.txt"
        }
    }

    $serverFiles = @(Get-ChildItem -LiteralPath $Server -Recurse -File -Name)
    $extra = @($serverFiles | Where-Object { $_ -notin $syncList })
    Say "verify: synced files $(@($syncList).Count), mismatches $bad, other server files $($extra.Count)"
    foreach ($l in @($stage3)) { Say "server $l = $((Get-Content -LiteralPath (Join-Path $Server $l) -Raw).Trim())" }
    if ($bad -gt 0) { throw "$bad verification checks failed" }
    Say 'SYNC OK'
} catch {
    Say "SYNC FAILED: $($_.Exception.Message)"
    exit 1
}
