#!/usr/bin/env bash
# From the repository root in WSL: bash plans/dm/tools/p1-legacy.sh
# Requires Windows Cargo with cached crate sources, pwsh.exe, Docker Desktop
# and a locally cached postgres:18 image. Only the current source snapshot,
# fixed old wire codecs and isolated loopback services are used.
set -euo pipefail

baseline=d64ef6c686c94745bd3ae1846ace8f60a85c3ef3
tools_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$tools_dir" rev-parse --show-toplevel)
mkdir -p "$repo/server/dm-master/target"
scratch=$(mktemp -d "$repo/server/dm-master/target/p1-legacy.XXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
cd "$repo"
tar -cf - server/dm-master/{Cargo.toml,Cargo.lock,build.rs,src,migrations,ip2region_v4.xdb} \
    server/account-store/{Cargo.toml,src,check-dm-role.sql,upgrade.sql,finalize.sql,split-grants.sql} \
    server/dm-deploy/{config.example.toml,grant-startup.sql} common/account-vectors \
    common/{modpack-rs,modpack-archive-rs}/{Cargo.toml,src} common/modpack-rs/tests/fixtures/installed.json \
    server/dm-config/{Cargo.toml,src} common/dm-rs/{Cargo.toml,src} common/anvilrw-rs/{Cargo.toml,src} \
    server/master/src/main/resources/db/migration/V1__create_account_schema.sql |
    tar -xf - -C "$scratch"
cd "$scratch/server/dm-master"
mkdir -p src/http/tests/legacy_client/legacy
git -C "$repo" archive "$baseline" server/dm-master/src/v3/{binary,manifest,stream,sync}.rs |
    tar -xf - --strip-components=4 -C src/http/tests/legacy_client/legacy
cp "$tools_dir/p1-legacy.rs" src/http/tests/legacy_client.rs
printf '\nmod legacy_client;\n' >> src/http/tests.rs
# Only the disposable test crate needs HTTP client and original codec dependencies.
cat >> Cargo.toml <<'TOML'

[dev-dependencies.reqwest]
version = "0.12.28"
default-features = false
features = ["json"]

[dev-dependencies.rapidhash]
version = "=4.5.1"

[dev-dependencies.zstd]
version = "=0.13.3"
default-features = false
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
    cargo test --offline --locked --lib http::tests::legacy_client::old_wire_against_current_master -- --exact --nocapture
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    docker stop $container | Out-Null
}
POWERSHELL
pwsh.exe -NoProfile -NonInteractive -File ./run.ps1
