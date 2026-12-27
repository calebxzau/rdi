#!/usr/bin/env bash
# From the repository root in WSL: bash plans/dm/tools/p34-interop.sh
# Requires Windows Cargo with cached crate sources, pwsh.exe, Docker Desktop
# and a locally cached postgres:18 image. Only the current source snapshot,
# current Rust client and isolated loopback services are used.
set -euo pipefail

tools_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$tools_dir" rev-parse --show-toplevel)
mkdir -p "$repo/server/dm-master/target"
scratch=$(mktemp -d "$repo/server/dm-master/target/p34-interop.XXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
cd "$repo"
# Resolve a separate lockfile for the temporary crate. The client's anvilrw
# dependencies pin versions that differ from the server-only Cargo.lock.
tar -cf - server/dm-master/{Cargo.toml,build.rs,src,migrations,ip2region_v4.xdb} \
    server/account-store/{Cargo.toml,src,check-dm-role.sql,upgrade.sql,finalize.sql,split-grants.sql} \
    server/dm-deploy/{config.example.toml,grant-startup.sql} common/account-vectors \
    common/{modpack-rs,modpack-archive-rs}/{Cargo.toml,src} common/modpack-rs/tests/fixtures/installed.json \
    server/dm-config/{Cargo.toml,src} common/dm-rs/{Cargo.toml,src} common/anvilrw-rs/{Cargo.toml,src} \
    server/master/src/main/resources/db/migration/V1__create_account_schema.sql |
    tar -xf - -C "$scratch"
cd "$scratch/server/dm-master"
mkdir -p src/http/tests
cp "$tools_dir/p34-interop.rs" src/http/tests/client_interop.rs
printf '\nmod client_interop;\n' >> src/http/tests.rs
# Enable client APIs and the HTTP test adapter only in the temporary crate.
cat >> Cargo.toml <<'TOML'

[dev-dependencies.rdi-dm]
path = "../../common/dm-rs"
features = ["client"]

[dev-dependencies.reqwest]
version = "0.12.28"
default-features = false
features = ["json"]
TOML
cat > run.ps1 <<'POWERSHELL'
$ErrorActionPreference = 'Stop'
$env:CARGO_PROFILE_TEST_DEBUG = '0'
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target'
Remove-Item Env:DATABASE_URL -ErrorAction SilentlyContinue
cargo test --offline --lib --no-run
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$password = [guid]::NewGuid().ToString('N')
$container = docker run --pull=never --rm -d -e "POSTGRES_PASSWORD=$password" -p '127.0.0.1::5432' postgres:18
if ($LASTEXITCODE -ne 0) { throw 'PG18 startup failed' }
try {
    $address = docker port $container 5432/tcp
    if ($LASTEXITCODE -ne 0 -or $address -notmatch '^127\.0\.0\.1:[0-9]+$') {
        throw 'PG18 must be bound to loopback'
    }
    for ($i = 0; $i -lt 60; $i++) {
        docker exec $container pg_isready -h 127.0.0.1 -U postgres -q
        if ($LASTEXITCODE -eq 0) { break }
        Start-Sleep -Milliseconds 500
    }
    if ($LASTEXITCODE -ne 0) { throw 'PG18 readiness timed out' }
    docker exec $container psql -U postgres -Atc 'SHOW server_version'
    if ($LASTEXITCODE -ne 0) { throw 'PG18 version check failed' }
    $env:DATABASE_URL = "postgres://postgres:$password@$address/postgres"
    cargo test --offline --locked --lib http::tests::client_interop::client_against_current_master -- --exact --nocapture
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    docker stop $container | Out-Null
}
POWERSHELL
pwsh.exe -NoProfile -NonInteractive -File ./run.ps1
