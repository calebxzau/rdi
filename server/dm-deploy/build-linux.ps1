# Builds dm-master and dm-gateway as static Linux x86_64 (musl) binaries with cargo-zigbuild and
# puts them, with the start scripts and the TOML configuration example, into one folder to copy to the server.
# Each crate uses its own target\zig-musl, so normal Windows builds keep their cache.
param(
    [string]$Out = (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'rdi-release\dm')
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$server = Split-Path -Parent $here
$target = 'x86_64-unknown-linux-musl'
New-Item -ItemType Directory -Force -Path $Out | Out-Null
foreach ($crate in @('dm-master', 'dm-gateway')) {
    Push-Location (Join-Path $server $crate)
    try {
        cargo zigbuild --release --target $target --target-dir target\zig-musl
        if ($LASTEXITCODE -ne 0) { throw "$crate build failed ($LASTEXITCODE)" }
        Copy-Item "target\zig-musl\$target\release\$crate" (Join-Path $Out $crate) -Force
    } finally {
        Pop-Location
    }
}
foreach ($file in @('start-dm-master.sh', 'start-dm-gateway.sh', 'config.example.toml', 'secrets.example.toml', 'grant-startup.sql', 'README.md')) {
    Copy-Item (Join-Path $here $file) (Join-Path $Out $file) -Force
}
Get-ChildItem $Out | ForEach-Object {
    '{0,-22} {1,12:N0}  {2}' -f $_.Name, $_.Length, (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA1).Hash.ToLower()
}
