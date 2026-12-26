#!/usr/bin/env bash
# Native Unix transport test without linking a renderer or starting the game.
# Requires JDK 25 and the launcher's cached Cargo dependencies.
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)
launcher="$repo/client/launcher"
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT

# Preserve the paths used by compile_fixture() in the real interop test.
mkdir -p "$scratch/client/ipc/src/ipc" "$scratch/common"
ln -s "$repo/common/ipc-vectors" "$scratch/common/ipc-vectors"
ln -s "$repo/client/mc" "$scratch/client/mc"
cd "$scratch/client/ipc"
cp "$launcher/Cargo.lock" Cargo.lock
cp "$launcher/src/ipc/"{chunk,server,session,wire,interop}.rs src/ipc/
cat > src/lib.rs <<'RUST'
#![allow(dead_code)]
mod ipc {
    mod chunk;
    mod server;
    mod session;
    mod wire;
    use server::IpcServer;
    use session::Session;
    mod interop;
}
RUST
cat > Cargo.toml <<'TOML'
[package]
name = "dm-ipc-interop"
version = "0.0.0"
edition = "2024"

[dependencies]
TOML
grep -E '^(anyhow|serde|serde_json|sysinfo|tokio|tracing) = ' "$launcher/Cargo.toml" >> Cargo.toml
CARGO_PROFILE_TEST_DEBUG=0 cargo test --offline --lib ipc::interop -- --ignored --nocapture
