#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# Copyright 2026 The Stormbreaker Authors
#
# Builds the self-contained playground page: ./build.sh OUTPUT.html
# Set CARGO_TARGET_DIR to keep build output outside the source tree.
set -euo pipefail
out="${1:?usage: build.sh OUTPUT.html}"
here="$(cd "$(dirname "$0")" && pwd)"
target="${CARGO_TARGET_DIR:-$here/../target}"

# Panic messages contain source paths. Keep the builder's directories out of the binary.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$(cd "$here/.." && pwd)=stormbreaker"
RUSTFLAGS+=" --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo"
RUSTFLAGS+=" --remap-path-prefix=$(rustc --print sysroot)=rust -C strip=symbols"
cargo build --manifest-path "$here/Cargo.toml" --release --target wasm32-unknown-unknown
wasm="$target/wasm32-unknown-unknown/release/stormbreaker_playground.wasm"

python3 - "$here/index.html" "$wasm" "$out" <<'EOF'
import base64, pathlib, sys
page, wasm, out = map(pathlib.Path, sys.argv[1:])
html = page.read_text()
assert html.count("@@WASM@@") == 1
out.write_text(html.replace("@@WASM@@", base64.b64encode(wasm.read_bytes()).decode()))
print(f"{out}: {out.stat().st_size} bytes ({wasm.stat().st_size} bytes of WebAssembly)")
EOF
