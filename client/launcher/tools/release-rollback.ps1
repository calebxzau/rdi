# N3e: Restores a single platform's latest.txt pointer on a launcher mirror/server to a previously
# verified version (and optionally restores Windows /update/updater from an archived pair), without
# touching any other platform's pointer.
#
# NOTE: Pointer rollback stops new distribution to players who have not upgraded yet. Players who
# already upgraded to a broken build rely on the launcher's 3-start rollback or manual local
# recovery (see client/launcher/N3-RUNBOOK.md).
param(
    [Parameter(Mandatory)][string]$Server,
    [Parameter(Mandatory)][ValidateSet('windows-x64', 'linux-x64', 'macos-arm64')][string]$Platform,
    [Parameter(Mandatory)][string]$Version,
    [string]$UpdaterServer = '',
    [string]$UpdaterArchiveDir = ''
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if ($UpdaterServer -and $Platform -ne 'windows-x64') {
    throw '-UpdaterServer rollback only applies to windows-x64'
}

$manifestPath = Join-Path $Server "$Platform\$Version.json"
if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
    throw "Cannot restore $Platform to ${Version}: manifest not found at $manifestPath"
}
$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
if ($manifest.platform -ne $Platform -or $manifest.version -ne $Version) {
    throw "Manifest $manifestPath metadata mismatch (platform=$($manifest.platform), version=$($manifest.version))"
}
foreach ($f in @($manifest.files)) {
    $blob = Join-Path $Server "blobs\$($f.sha1).zst"
    if (-not (Test-Path -LiteralPath $blob -PathType Leaf)) {
        throw "Cannot restore $Platform to ${Version}: missing blob $blob"
    }
}

$latestPath = Join-Path $Server "$Platform\latest.txt"
$previous = if (Test-Path -LiteralPath $latestPath -PathType Leaf) {
    (Get-Content -LiteralPath $latestPath -Raw).Trim()
} else {
    '<none>'
}
$part = "$latestPath.part"
[System.IO.File]::WriteAllText($part, "$Version`n", (New-Object System.Text.UTF8Encoding($false)))
Move-Item -LiteralPath $part -Destination $latestPath -Force
$verified = (Get-Content -LiteralPath $latestPath -Raw).Trim()
if ($verified -ne $Version) {
    throw "Pointer verification failed: expected $Version, got $verified"
}
Write-Host "Restored $Platform latest.txt: $previous -> $verified ($Server)"

if ($UpdaterServer) {
    if (-not $UpdaterArchiveDir) { throw '-UpdaterServer requires -UpdaterArchiveDir <updaters\archive\<sha1>>' }
    & (Join-Path $PSScriptRoot 'release-sync-updater.ps1') -Mirror $UpdaterArchiveDir -Server $UpdaterServer
    if ($LASTEXITCODE -ne 0) { throw "release-sync-updater.ps1 failed with exit code $LASTEXITCODE" }
}
