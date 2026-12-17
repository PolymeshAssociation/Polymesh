#!/usr/bin/env bash
set -euo pipefail
VERSION=${1:-"v0"}
TESTING=${2:-""}
if [ -n "$TESTING" ]; then
    EXTRA_FLAG=",testing"
    NAME_TAG=".testing"
else
    EXTRA_FLAG=""
    NAME_TAG=""
fi

target="wasm32-unknown-unknown"
# `crypto` is the worker "crypto" protocol (v1); `v0`/`v1` are the DART protocol versions.
# The crypto protocol uses `sp-runtime` (via `polymesh-signatures`), whose `sp-io` needs the
# runtime cfg to drop its native-only dependencies (e.g. `secp256k1-sys`).
EXTRA_RUSTFLAGS=""
if [ "$VERSION" = "crypto" ]; then
    crate="polymesh-worker-protocol-crypto"
    module_dir="./modules/crypto/v1"
    EXTRA_RUSTFLAGS="--cfg substrate_runtime "
else
    crate="polymesh-worker-protocol-dart-$VERSION"
    module_dir="./modules/dart/$VERSION"
fi
lib_name="${crate//-/_}"
wasm_path="../target/$target/release/$lib_name.wasm"

output_path="$module_dir/$crate$NAME_TAG.wasm"
mkdir -p "$module_dir"
rm -f "$output_path" "$wasm_path"

worker_tools() {
  if [ -n "${POLYMESH_WORKER_TOOLS:-}" ]; then
    "$POLYMESH_WORKER_TOOLS" "$@"
  else
    cargo run --locked -r -p polymesh-worker-tools -- "$@"
  fi
}

echo "> Building: '$crate' (-> $output_path)"

if [ "$VERSION" = "v0" ]; then
  CARGO_PACKAGE_ARGS=(--manifest-path protocol/dart-v0/Cargo.toml --target-dir ../target)
else
  CARGO_PACKAGE_ARGS=(-p "$crate")
fi

#RUSTFLAGS="-C target-feature=+simd128,+wide-arithmetic --remap-path-prefix=$(pwd)= --remap-path-prefix=$HOME=~ -C strip=symbols -C codegen-units=1" \
RUSTFLAGS="$EXTRA_RUSTFLAGS-C target-feature=+simd128 --remap-path-prefix=$(pwd)= --remap-path-prefix=$HOME=~ -C strip=symbols -C codegen-units=1" \
  cargo rustc --locked --crate-type cdylib \
	--target=$target \
	--no-default-features \
	--features wasm$EXTRA_FLAG \
  --release --lib "${CARGO_PACKAGE_ARGS[@]}"

cp "$wasm_path" "$output_path"

worker_tools compress "$output_path"
