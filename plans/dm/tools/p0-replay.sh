#!/usr/bin/env bash
set -euo pipefail

baseline=d64ef6c686c94745bd3ae1846ace8f60a85c3ef3
tools_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(git -C "$tools_dir" rev-parse --show-toplevel)
if [[ $# != 1 ]]; then
    printf 'Usage: %s NEW_OUTPUT_DIRECTORY\n' "$0" >&2
    exit 2
fi
mkdir -m 700 -- "$1"
output=$(cd -- "$1" && pwd)
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
git -C "$repo" archive "$baseline" server/dm-master server/dm-config |
    tar -xf - -C "$scratch"
mkdir -- "$scratch/server/dm-master/tests"
cp -- "$tools_dir/p0-replay.rs" "$scratch/server/dm-master/tests/p0_replay.rs"
(
    cd -- "$scratch/server/dm-master"
    env -u DATABASE_URL -u DM_V3_EXPORT CARGO_NET_OFFLINE=true \
        CARGO_TARGET_DIR="$scratch/target" CARGO_PROFILE_TEST_DEBUG=0 \
        DM_P0_OUTPUT="$output" cargo test --offline --locked --test p0_replay
)
(
    cd -- "$output"
    find run-1 -type f -print0 | sort -z | xargs -0 sha256sum > SHA256SUMS
    diff -qr run-1 run-2
)
printf 'P0 replay and reset verified. Results in %s\n' "$output"
