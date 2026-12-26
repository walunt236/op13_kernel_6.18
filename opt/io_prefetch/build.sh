#!/usr/bin/env bash
set -euo pipefail
DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BUILD_OUT=${BUILD_OUT:-/home/lily/k618/chaos_build}
TARGET="aarch64-unknown-linux-musl"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$BUILD_OUT/io_prefetch_target}"

mkdir -p "$BUILD_OUT"
cd "$DIR"
CARGO_TARGET_DIR="$CARGO_TARGET_DIR" cargo build --release --target "$TARGET"
cp -f "$CARGO_TARGET_DIR/$TARGET/release/io_prefetch" "$BUILD_OUT/io_prefetch"
chmod 755 "$BUILD_OUT/io_prefetch"
file "$BUILD_OUT/io_prefetch"
ls -lh "$BUILD_OUT/io_prefetch"
sha256sum "$BUILD_OUT/io_prefetch"
