#!/usr/bin/env bash
# Build the offline Linux x64 receiver bundle locally in WSL.
set -euo pipefail
[[ $(uname -sm) == 'Linux x86_64' ]]
bundle="$PWD/rdi-deploy-linux-x64.tar.gz"
cd "$(dirname "$0")"
out=$(mktemp -d)
trap 'rm -rf -- "$out"' EXIT
(
    cd ../../client/launcher
    cargo build --locked --release --target-dir "${CARGO_TARGET_DIR:-$out/build}" -p rdi-release
    cp "${CARGO_TARGET_DIR:-$out/build}/release/rdi-release" "$out/"
)
cp rdi-deploy master-release launcher-release install-linux.sh "$out/"
files=(rdi-deploy master-release launcher-release install-linux.sh rdi-release)
cd "$out"
sha256sum "${files[@]}" > SHA256SUMS
tar -czf "$bundle" SHA256SUMS "${files[@]}"
sha256sum "$bundle"
