#!/usr/bin/env bash
# Rebuilds crates/synk-core/guest-page/guest.wasm from crates/synk-guest-wasm and records
# its sha256 in guest.wasm.sha256 (checked by a synk-core test). The .wasm is committed, so
# the app embeds it with no build step; run this only when synk-guest-wasm changes.
# Needs: rustup target add wasm32-unknown-unknown
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
crate="$root/crates/synk-guest-wasm"
out="$root/crates/synk-core/guest-page"
target="$root/target/guest-wasm"
cd "$crate"
# --locked: the crate's Cargo.lock pins the same versions as the workspace.
# remap-path-prefix: no local paths in the binary, so the build is repeatable.
RUSTFLAGS="--remap-path-prefix=$root=/synk --remap-path-prefix=$HOME=/home" \
  cargo build --release --locked --target wasm32-unknown-unknown --target-dir "$target"
cp "$target/wasm32-unknown-unknown/release/synk_guest_wasm.wasm" "$out/guest.wasm"
(cd "$out" && shasum -a 256 guest.wasm > guest.wasm.sha256)
cat "$out/guest.wasm.sha256"
ls -l "$out/guest.wasm"
