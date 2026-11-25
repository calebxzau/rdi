# J6a: builds the Slint launcher's installer (J6-PLAN.md sections 3 and 5).
#   start.exe     the launcher with the release layout and a static CRT
#   runtime\      game runtime jars, mod_catalog.db, licence, installed.json
#   -> client.tar.zst -> rdi-installer.exe
# Output in target\ship\out unless -Out is given. Dev builds (target\debug, target\release) and the
# Compose installer package in client\installer\assets are not touched.
param(
    [string]$Out = "",
    # Reuse client\ui\ui-service\build\game-runtime instead of running Gradle.
    [switch]$SkipGameRuntime
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$proto = Split-Path -Parent $PSScriptRoot
$client = Split-Path -Parent $proto
$repo = Split-Path -Parent $client
$ship = Join-Path $proto 'target\ship'
if (-not $Out) { $Out = Join-Path $ship 'out' }
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$triple = 'x86_64-pc-windows-msvc'
$package = Join-Path $Out 'client.tar.zst'

function Invoke-Step([string]$Name, [scriptblock]$Body) {
    Write-Host "== $Name"
    & $Body
    if ($LASTEXITCODE -ne 0) { throw "$Name failed with exit code $LASTEXITCODE" }
}

# 1. The launcher. A static CRT, so players need no VC++ runtime (VCRUNTIME140.dll), as
#    client/installer and client/updater. --target keeps the flag off build scripts and macros.
Push-Location $proto
try {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
    Invoke-Step 'launcher' {
        cargo build --release --locked --features release-layout --bin rdi-slint-proto --target $triple --target-dir $ship
    }
} finally {
    Remove-Item Env:\CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS -ErrorAction SilentlyContinue
    Pop-Location
}
$launcher = Join-Path $ship "$triple\release\rdi-slint-proto.exe"

# 2. Game runtime jars (`:ui-service:gameRuntime` until J6 removes the service).
$gameRuntime = Join-Path $client 'ui\ui-service\build\game-runtime'
if (-not $SkipGameRuntime) {
    Push-Location (Join-Path $client 'ui')
    try {
        Invoke-Step 'game runtime' { .\gradlew.bat :ui-service:gameRuntime --no-daemon }
    } finally {
        Pop-Location
    }
}

# 3. client.tar.zst with runtime\installed.json, checked after writing.
Push-Location $proto
try {
    Invoke-Step 'package' {
        cargo run --release --locked -p rdi-release --target-dir $ship -- pack `
            --app-versions (Join-Path $client 'ui\gradle\libs.versions.toml') `
            --launcher $launcher `
            --dxcompiler (Join-Path $proto 'third_party\dxc\x64\dxcompiler.dll') `
            --dxc-license (Join-Path $proto 'third_party\dxc\LICENSE-LLVM.txt') `
            --license (Join-Path $repo 'LICENSE') `
            --game-runtime $gameRuntime `
            --mod-catalog (Join-Path $client 'ui\mod-catalog\src\main\resources\mod_catalog.db') `
            --out $package
    }
} finally {
    Pop-Location
}

# 4. The installer embedding this package, in its own target folder so the Compose installer
#    build (client\installer\target) stays as it is.
Push-Location (Join-Path $client 'installer')
try {
    $env:RDI_INSTALLER_PACKAGE = $package
    Invoke-Step 'installer' {
        cargo build --release --locked --target-dir (Join-Path $ship 'installer')
    }
} finally {
    Remove-Item Env:\RDI_INSTALLER_PACKAGE -ErrorAction SilentlyContinue
    Pop-Location
}
$installer = Join-Path $Out 'rdi-installer.exe'
Copy-Item (Join-Path $ship 'installer\release\rdi-installer.exe') $installer -Force

Write-Host "== done"
Get-Item $launcher, $package, $installer | ForEach-Object { '{0,14:N0}  {1}' -f $_.Length, $_.FullName }
