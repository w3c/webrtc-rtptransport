#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# Copyright 2026 The Stormbreaker Authors
#
# Runs every check. Set CHROME to a Chrome binary to include the playground and the slides.
set -euo pipefail
cd "$(dirname "$0")"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
node="${NODE:-node}"
out="$CARGO_TARGET_DIR/check"
mkdir -p "$out"

echo "== format, lint, test"
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --quiet
cargo test --workspace --release --quiet

echo "== C and WebAssembly interfaces"
cargo build --release --quiet -p stormbreaker-ffi
"${CC:-cc}" -std=c11 -Wall -Wextra -Werror -UNDEBUG -Iffi/include ffi/tests/smoke.c \
  "$CARGO_TARGET_DIR/release/libstormbreaker_ffi.a" -o "$out/smoke"
"$out/smoke"
cargo build --release --quiet -p stormbreaker-ffi --target wasm32-unknown-unknown
"$node" ffi/tests/wasm.mjs "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/stormbreaker_ffi.wasm"

echo "== benchmark, 20 seeds, twice"
sim="$CARGO_TARGET_DIR/release/stormbreaker-sim"
cargo build --release --quiet -p stormbreaker-sim
for set in a b; do
  "$sim" --palette "$set" --verify --csv "$out/set-$set.csv"
  cmp "$out/set-$set.csv" "results/set-$set.csv"
done

echo "== Rust and TypeScript agree"
for set in a b; do
  "$sim" --palette "$set" --record "$out/trace.txt"
  "$node" conformance.ts "$out/trace.txt"
done
rm -f "$out/trace.txt"

echo "== generated pages are current"
playground/build.sh "$out/playground.html"
cmp "$out/playground.html" playground.html
cp stormbreaker-slides.html "$out/slides.html"
"$node" tools/build-slides.mjs
cmp "$out/slides.html" stormbreaker-slides.html
if [[ -n "${CHROME:-}" ]]; then
  "$node" tools/check-pages.mjs playground.html stormbreaker-slides.html
fi
echo "all checks passed"
