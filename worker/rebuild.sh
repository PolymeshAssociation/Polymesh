#!/usr/bin/env bash
set -euo pipefail
VERSIONS=("${@:-v1}")

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
IMAGE="polymesh-worker-module-builder:local"
BUILD_DIR="$(mktemp -d)"
RUST_TOOLCHAIN="$(awk -F'"' '/^channel[[:space:]]*=/ { print $2; exit }' "$REPO_ROOT/rust-toolchain.toml")"
if [[ "${CIRCLECI:-}" == "true" ]]; then
    CARGO_CACHE_DIR="$BUILD_DIR/cargo-home"
else
    CARGO_CACHE_DIR="$SCRIPT_DIR/cargo_home"
fi

cleanup() {
    rm -rf "$BUILD_DIR"
}
trap cleanup EXIT

if ! docker info >/dev/null 2>&1; then
    echo "Docker is unavailable. Start Docker and run 'newgrp docker' if required." >&2
    exit 1
fi
mkdir -p "$CARGO_CACHE_DIR"

# Forward proxy settings (if any) to the builder containers; they don't affect the artifacts.
PROXY_BUILD_ARGS=()
PROXY_RUN_ARGS=()
for var in HTTP_PROXY HTTPS_PROXY NO_PROXY http_proxy https_proxy no_proxy; do
    if [ -n "${!var:-}" ]; then
        PROXY_BUILD_ARGS+=(--build-arg "$var")
        PROXY_RUN_ARGS+=(--env "$var")
    fi
done

TOOLS_IMAGE="$IMAGE-tools"
TOOLS_DIR="$BUILD_DIR/tools"
echo "> Building polymesh-worker-tools"
docker build \
    --platform linux/amd64 \
    ${PROXY_BUILD_ARGS[@]+"${PROXY_BUILD_ARGS[@]}"} \
    --build-arg "RUST_TOOLCHAIN=$RUST_TOOLCHAIN" \
    --build-arg "POLKATOOL_VERSION=0.33.0" \
    --tag "$TOOLS_IMAGE" \
    --file "$SCRIPT_DIR/Dockerfile" \
    "$SCRIPT_DIR"
mkdir -p "$TOOLS_DIR/home"
docker run --rm \
    --platform linux/amd64 \
    ${PROXY_RUN_ARGS[@]+"${PROXY_RUN_ARGS[@]}"} \
    --user "$(id -u):$(id -g)" \
    --env CARGO_HOME=/home/builder/.cargo \
    --env CARGO_INCREMENTAL=0 \
    --env HOME=/home/builder \
    --volume "$TOOLS_DIR/home:/home/builder" \
    --volume "$CARGO_CACHE_DIR:/home/builder/.cargo" \
    --volume "$REPO_ROOT:/workspace" \
    --volume "$TOOLS_DIR:/workspace/target" \
    --workdir /workspace \
    "$TOOLS_IMAGE" \
    cargo build --locked --release -p polymesh-worker-tools
TOOLS_BINARY="$TOOLS_DIR/release/polymesh-worker-tools"

for VERSION in "${VERSIONS[@]}"; do
    case "$VERSION" in
        v0)
            VERSION_RUST_TOOLCHAIN=nightly-2025-12-01
            VERSION_POLKATOOL_VERSION=0.33.0
            ;;
        v1 | crypto)
            VERSION_RUST_TOOLCHAIN="$RUST_TOOLCHAIN"
            VERSION_POLKATOOL_VERSION=0.33.0
            ;;
        *)
            echo "Unknown worker module version: $VERSION" >&2
            exit 1
            ;;
    esac

    image="$IMAGE-$VERSION"
    docker build \
        --platform linux/amd64 \
        ${PROXY_BUILD_ARGS[@]+"${PROXY_BUILD_ARGS[@]}"} \
        --build-arg "RUST_TOOLCHAIN=$VERSION_RUST_TOOLCHAIN" \
        --build-arg "POLKATOOL_VERSION=$VERSION_POLKATOOL_VERSION" \
        --tag "$image" \
        --file "$SCRIPT_DIR/Dockerfile" \
        "$SCRIPT_DIR"

    mkdir -p "$BUILD_DIR/$VERSION/home"
    docker run --rm \
        --platform linux/amd64 \
        ${PROXY_RUN_ARGS[@]+"${PROXY_RUN_ARGS[@]}"} \
        --user "$(id -u):$(id -g)" \
        --env CARGO_HOME=/home/builder/.cargo \
        --env CARGO_INCREMENTAL=0 \
        --env HOME=/home/builder \
        --env POLYMESH_WORKER_TOOLS=/usr/local/bin/polymesh-worker-tools \
        --volume "$BUILD_DIR/$VERSION/home:/home/builder" \
        --volume "$CARGO_CACHE_DIR:/home/builder/.cargo" \
        --volume "$REPO_ROOT:/workspace" \
        --volume "$BUILD_DIR/$VERSION:/workspace/target" \
        --volume "$TOOLS_BINARY:/usr/local/bin/polymesh-worker-tools:ro" \
        --workdir /workspace/worker \
        "$image" \
        ./rebuild_modules.sh "$VERSION"
done
