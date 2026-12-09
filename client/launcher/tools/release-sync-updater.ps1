# Switch runbook steps 5 and 7 (J6-PLAN.md): copies the updater pair written by
# `release-pack.ps1 -Updater` to the master's client-libs\updaters (/update/updater), which moves
# Windows Compose players to the Slint launcher. updater.exe.zst first, updater.exe.sha1 last, so a
# player never gets a hash whose file is not there yet. Each file arrives as *.part, is checked by
# sha1, then renamed. The master reads both files per request; no restart.
# Run release-sync-launcher.ps1 first.
#
# Rollback (stops further moves; players already on Slint stay there): pass the archived
# Compose-era pair, -Mirror <mirror>\updaters\archive\<Compose sha1>.
param(
    [string]$Mirror = (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'rdi-release\updaters'),
    [string]$Server = '\\rdi6\rdi\master\client-libs\updaters',
    [string]$Log = (Join-Path $env:TEMP 'rdi-release-sync.log')
)
$ErrorActionPreference = 'Stop'
function Say([string]$t) { $t | Add-Content $Log -Encoding utf8; $t }
function Sha1([string]$p) { (Get-FileHash -LiteralPath $p -Algorithm SHA1).Hash.ToLower() }
Say ""
Say "##### release-sync-updater $(Get-Date -Format s)  $Mirror -> $Server"
try {
    foreach ($name in @('updater.exe.zst', 'updater.exe.sha1')) {
        if (-not (Test-Path -LiteralPath (Join-Path $Mirror $name) -PathType Leaf)) { throw "$name not found in $Mirror" }
    }
    New-Item -ItemType Directory -Force -Path $Server | Out-Null
    foreach ($name in @('updater.exe.zst', 'updater.exe.sha1')) {
        $src = Join-Path $Mirror $name
        $dst = Join-Path $Server $name
        $part = "$dst.part"
        Copy-Item -LiteralPath $src -Destination $part -Force
        if ((Sha1 $part) -ne (Sha1 $src)) { Remove-Item -LiteralPath $part -Force; throw "copy of $name does not match" }
        Move-Item -LiteralPath $part -Destination $dst -Force
        Say "copied $name ($((Get-Item -LiteralPath $dst).Length) bytes, sha1 $(Sha1 $dst)) at $(Get-Date -Format s)"
    }
    Say "server updater.exe.sha1 = $((Get-Content -LiteralPath (Join-Path $Server 'updater.exe.sha1') -Raw).Trim())"
    Say 'SWITCH OK'
} catch {
    Say "SWITCH FAILED: $($_.Exception.Message)"
    exit 1
}
