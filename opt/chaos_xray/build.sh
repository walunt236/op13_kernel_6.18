#!/usr/bin/env bash
# chaos-xray ARM64 静态构建（CO-RE eBPF + Rust + libbpf，复用 chaos_build/libbpf 与 vmlinux.h）
set -euo pipefail

DIR=$(cd "$(dirname "$0")" && pwd)
OUT=${OUT:-/home/lily/k618/chaos_build}
CHAOS_OUT=${CHAOS_OUT:-/home/lily/k618/chaos_build}
WORK=${WORK:-/home/dev/k618/actions-runner-618/_work/op13_kernel_6.18/op13_kernel_6.18}
SYSROOT=${SYSROOT:-/home/dev/k618/arm64-sysroot}
CLANG=${CLANG:-clang-22}
STRIP=${STRIP:-llvm-strip-22}
BPFTOOL=${BPFTOOL:-bpftool}

export PATH="$HOME/.cargo/bin:$PATH"

if ! [ -x "$(command -v "$BPFTOOL" 2>/dev/null || echo /nonexistent)" ]; then
	for cand in "$WORK/src/mods8850/kernel_platform/oplus/tools/bpftool" /usr/lib/linux-tools/*/bpftool; do
		if [ -x "$cand" ]; then
			BPFTOOL="$cand"
			break
		fi
	done
fi

mkdir -p "$OUT/xray"

[ -f "$CHAOS_OUT/libbpf/libbpf.a" ] || { echo "missing $CHAOS_OUT/libbpf/libbpf.a (run opt/chaos/build.sh first)"; exit 1; }
[ -f "$CHAOS_OUT/vmlinux.h" ] || { echo "missing $CHAOS_OUT/vmlinux.h (run opt/chaos/build.sh first)"; exit 1; }

echo "[chaos-xray] building BPF object (arm64 CO-RE)..."
"$CLANG" -g -O2 -target bpf -D__TARGET_ARCH_arm64 -D__BPF__ \
	-I"$CHAOS_OUT" \
	-I"$CHAOS_OUT/libbpf-install/usr/include" \
	-I"$DIR" \
	-c "$DIR/chaos_xray.bpf.c" -o "$OUT/xray/chaos_xray.bpf.o"

# ARM64 PAC 红线：禁止非内联 .text 子程序
TEXT_SZ=$(llvm-readelf-22 -S "$OUT/xray/chaos_xray.bpf.o" | awk '$2==".text"{print $6}')
if [ -n "${TEXT_SZ:-}" ] && [ "$TEXT_SZ" != "00000000" ] && [ "$TEXT_SZ" != "0000000000000000" ]; then
	echo "ERROR: chaos_xray.bpf.o has non-empty .text ($TEXT_SZ)" >&2
	exit 1
fi
"$BPFTOOL" gen skeleton "$OUT/xray/chaos_xray.bpf.o" > "$OUT/xray/chaos_xray.skel.h"

echo "[chaos-xray] building C FFI shim..."
"$CLANG" --target=aarch64-linux-gnu -O2 -Wall -Wextra -Wno-unused-parameter \
	-I"$OUT/xray" \
	-I"$CHAOS_OUT/libbpf-install/usr/include" \
	-I"$DIR" \
	-c "$DIR/bpf_shim.c" -o "$OUT/xray/bpf_shim.o"

echo "[chaos-xray] building Rust userspace (aarch64-unknown-linux-gnu, oryon-1)..."
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$OUT/xray/cargo_target}"
(cd "$DIR" && CARGO_TARGET_DIR="$CARGO_TARGET_DIR" cargo build --release --target aarch64-unknown-linux-gnu)
RUST_LIB="$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release/libchaos_xray_rs.a"

echo "[chaos-xray] linking static arm64 binary..."
"$CLANG" --target=aarch64-linux-gnu -O2 -Wl,--gc-sections \
	"$OUT/xray/bpf_shim.o" "$RUST_LIB" "$CHAOS_OUT/libbpf/libbpf.a" \
	-L"$SYSROOT/lib" -lelf -lz -lzstd -lpthread -ldl -lm \
	-static -o "$OUT/chaos-xray"
"$STRIP" --strip-all "$OUT/chaos-xray"

ls -lh "$OUT/chaos-xray"
sha256sum "$OUT/chaos-xray"
echo "[chaos-xray] OK: $OUT/chaos-xray"
