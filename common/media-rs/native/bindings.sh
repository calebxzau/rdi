#!/usr/bin/env bash
# Run with bindgen 0.71.1 on Linux x64 after native/build.py.
set -eu
out=build/x86_64-unknown-linux-gnu
src() {
    python3 -c 'import sys,tomllib; print(tomllib.load(open("native/dependencies.toml","rb"))[sys.argv[1]]["sha256"])' "$1"
}
bindgen "$out/$(src opusfile)/include/opusfile.h" --output src/sys.rs \
    --allowlist-function 'op_(open_callbacks|free|channel_count|read)' \
    --allowlist-var 'OP_(HOLE|EREAD|EINVAL|EBADLINK|EFAULT)' \
    --rust-target 1.85 --rust-edition 2024 --no-layout-tests --no-doc-comments --no-prepend-enum-name \
    -- -I"$out/$(src opus)/include" -I"$out/$(src ogg)/include" -I"$out/ogg/include"

bindgen "$out/$(src avif)/include/avif/avif.h" --output src/avif_sys.rs \
    --allowlist-function 'avif(Decoder(Create|Destroy|SetIOMemory|Parse|NextImage)|RGBImageSetDefaults|ImageYUVToRGB)' \
    --rust-target 1.85 --rust-edition 2024 --no-layout-tests --no-doc-comments --no-prepend-enum-name
