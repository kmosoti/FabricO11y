#!/bin/sh
set -eu
: "${CARGO_TARGET_DIR:?Set CARGO_TARGET_DIR to a disk-backed build directory}"
script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
cargo build --locked --manifest-path "$script_dir/../Cargo.toml" -p fabric-app-wasm --target wasm32-unknown-unknown --release
mkdir -p "$script_dir/public"
cp "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/fabric_app_wasm.wasm" "$script_dir/public/fabric_app_wasm.wasm"
