# J6a/J6b: builds the Slint launcher's installer and, with -Mirror, its update files
# (J6-PLAN.md sections 3 to 5).
#   start.exe     the launcher with the release layout and a static CRT
#   runtime\      game runtime jars (in sha1 folders), mod_catalog.db, licence, installed.json
#   -> client.tar.zst -> rdi-installer.exe
#   -Mirror <dir> also publishes that package into a local mirror of the master's
#                 client-libs\launcher (blobs, patches, <version>.json, latest.txt last), which is
#                 then synced to the server. The version is [package] version in Cargo.toml and
#                 must be higher than every published one.
#   -Updater <dir> with -Mirror: also writes this launcher to a copy of the master's
#                 client-libs\updaters (/update/updater), which moves Compose players to it.
#                 Only from the switch on (J6-PLAN.md section 4); the replaced pair is kept in
#                 <dir>\archive\<sha1>.
# Output in target\ship\out unless -Out is given. Dev builds (target\debug, target\release) and the
# Compose installer package in client\installer\assets are not touched.
param(
    [string]$Out = "",
    [string]$Mirror = "",
    [string]$Updater = "",
    # Reuse client\ui\ui-service\build\game-runtime instead of running Gradle.
    [switch]$SkipGameRuntime
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($Updater -and -not $Mirror) { throw '-Updater needs -Mirror' }

$project = Split-Path -Parent $PSScriptRoot
$client = Split-Path -Parent $project
$repo = Split-Path -Parent $client
$ship = Join-Path $project 'target\ship'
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
Push-Location $project
try {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
    Invoke-Step 'launcher' {
        cargo build --release --locked --features release-layout --bin start --target $triple --target-dir $ship
    }
} finally {
    Remove-Item Env:\CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS -ErrorAction SilentlyContinue
    Pop-Location
}
$launcher = Join-Path $ship "$triple\release\start.exe"

# 2. Export the game runtime jars with `:ui-service:gameRuntime`.
$gameRuntime = Join-Path $client 'ui\ui-service\build\game-runtime'
if (-not $SkipGameRuntime) {
    Push-Location (Join-Path $client 'ui')
    try {
        Invoke-Step 'game runtime' { .\gradlew.bat :ui-service:gameRuntime --no-daemon -Prdi.targetPlatform=windows-x64 }
    } finally {
        Pop-Location
    }
}

# 3. client.tar.zst with runtime\installed.json, checked after writing.
Push-Location $project
try {
    Invoke-Step 'package' {
        cargo run --release --locked -p rdi-release --target-dir $ship -- pack `
            --platform windows-x64 `
            --cargo-toml (Join-Path $project 'Cargo.toml') `
            --launcher $launcher `
            --dxcompiler (Join-Path $project 'third_party\dxc\x64\dxcompiler.dll') `
            --dxc-license (Join-Path $project 'third_party\dxc\LICENSE-LLVM.txt') `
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

# 5. Update files, only when asked for: publishing changes what players get once synced.
if ($Mirror) {
    $publishArgs = @('--package', $package, '--mirror', $Mirror)
    if ($Updater) {
        $publishArgs += @('--updater', $Updater)
    }
    Push-Location $project
    try {
        Invoke-Step 'publish' {
            cargo run --release --locked -p rdi-release --target-dir $ship -- publish @publishArgs
        }
    } finally {
        Pop-Location
    }
}

Write-Host "== done"
Get-Item $launcher, $package, $installer | ForEach-Object { '{0,14:N0}  {1}' -f $_.Length, $_.FullName }
