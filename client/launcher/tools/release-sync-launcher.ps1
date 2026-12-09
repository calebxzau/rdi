# Switch runbook steps 4 and 7 (J6-PLAN.md): copies the local launcher mirror written by
# `release-pack.ps1 -Mirror` to the master's client-libs\launcher (/update2) in this order:
# blobs and patches, then <version>.json, latest.txt last. Each file arrives as *.part, is checked
# by sha1, then renamed. Files the server already has with the same sha1 are not copied again.
# Afterwards every mirror file is compared with the server; files only on the server are listed.
# Run it before release-sync-updater.ps1, so Compose players always get the current launcher.
param(
    [string]$Mirror = (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'rdi-release\launcher'),
    [string]$Server = '\\rdi6\rdi\master\client-libs\launcher',
    [string]$Log = (Join-Path $env:TEMP 'rdi-release-sync.log')
)
$ErrorActionPreference = 'Stop'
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
Say ""
Say "##### release-sync-launcher $(Get-Date -Format s)  $Mirror -> $Server"
try {
    if (-not (Test-Path -LiteralPath $Mirror -PathType Container)) { throw "mirror $Mirror not found" }
    New-Item -ItemType Directory -Force -Path $Server | Out-Null
    # -Name gives paths relative to the folder, whatever form (UNC, 8.3 short names) it was given in.
    $all = @(Get-ChildItem -LiteralPath $Mirror -Recurse -File -Name)
    $stage1 = $all | Where-Object { $_ -like 'blobs\*' -or $_ -like 'patches\*' }
    $stage3 = $all | Where-Object { (Split-Path -Leaf $_) -eq 'latest.txt' }
    $stage2 = $all | Where-Object { $_ -notin $stage1 -and $_ -notin $stage3 }
    foreach ($stage in @(@('1 blobs and patches', $stage1), @('2 manifests', $stage2), @('3 latest.txt', $stage3))) {
        $copied = 0; $same = 0
        foreach ($rel in @($stage[1])) { if ((Put $rel) -eq 'copied') { $copied++ } else { $same++ } }
        Say "stage $($stage[0]): copied $copied, already there $same"
        if ($stage[0] -like '2*') { foreach ($rel in @($stage[1])) { Say "   $rel" } }
    }
    $bad = 0
    foreach ($rel in $all) { if ((Sha1 (Join-Path $Server $rel)) -ne (Sha1 (Join-Path $Mirror $rel))) { $bad++; Say "MISMATCH $rel" } }
    $serverFiles = @(Get-ChildItem -LiteralPath $Server -Recurse -File -Name)
    $extra = @($serverFiles | Where-Object { $_ -notin $all })
    Say "verify: mirror files $(@($all).Count), mismatches $bad, server-only files $($extra.Count) $($extra -join ', ')"
    foreach ($l in @($stage3)) { Say "server $l = $((Get-Content -LiteralPath (Join-Path $Server $l) -Raw).Trim())" }
    if ($bad -gt 0) { throw "$bad files differ from the mirror" }
    Say 'SYNC OK'
} catch {
    Say "SYNC FAILED: $($_.Exception.Message)"
    exit 1
}
