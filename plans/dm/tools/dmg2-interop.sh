#!/usr/bin/env bash
# From the repository root: bash plans/dm/tools/dmg2-interop.sh
# Requires the Rust toolchain and cached dependencies for rdi-dm and dm-gateway.
# Runs the current gateway and tunnel sources with a simulated HTTP master and
# synthetic Minecraft handshakes. All listeners use ephemeral 127.0.0.1 ports.
set -euo pipefail

tools_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$tools_dir" rev-parse --show-toplevel)
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT

mkdir -p "$scratch/server/dm-gateway/src"
ln -s "$repo/common" "$scratch/common"
ln -s "$repo/server/proxy-rs" "$scratch/server/proxy-rs"
ln -s "$repo/server/dm-config" "$scratch/server/dm-config"
cd "$scratch/server/dm-gateway"
cp "$repo/server/dm-gateway/Cargo.toml" .
cp "$repo/server/dm-gateway/src/"{config,gateway,protocol,relay,rooms}.rs src/
cp "$tools_dir/dmg2-interop.rs" src/main.rs
# Seed resolution with the client lockfile and extend it only in the temporary crate.
cp "$repo/common/dm-rs/Cargo.lock" Cargo.lock
sed -i '/^\[dependencies\]/a rdi-dm = { path = "../../common/dm-rs", features = ["client"] }' Cargo.toml
CARGO_TARGET_DIR="$scratch/target" CARGO_PROFILE_DEV_DEBUG=0 cargo run --offline
