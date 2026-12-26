#!/usr/bin/env bash
# Cross-compile cache_ext (C BPF CO-RE struct_ops + static arm64 cache_extd).
set -euo pipefail

DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
WORK=${WORK:-/home/lily/k618/actions-runner-618/_work/op13_kernel_6.18/op13_kernel_6.18}
[ -d "$WORK" ] || WORK=/home/dev/k618/actions-runner-618/_work/op13_kernel_6.18/op13_kernel_6.18
COMMON=${COMMON:-$WORK/src/common}
BTF_SRC=${BTF_SRC:-$WORK/out/gki/vmlinux.unstripped}
OUT=${OUT:-/home/lily/k618/cache_ext_build}
CLANG=${CLANG:-/usr/lib/llvm-22/bin/clang}
BPFTOOL=${BPFTOOL:-/usr/sbin/bpftool}

if [ ! -x "$BPFTOOL" ]; then
	FALLBACK="$WORK/src/mods8850/kernel_platform/oplus/tools/bpftool"
	[ -x "$FALLBACK" ] && BPFTOOL="$FALLBACK"
fi

mkdir -p "$OUT/libbpf" "$OUT/libbpf-install"

# Reuse libbpf built by chaos if present, else build static arm64 libbpf.
LIBBPF_A=/home/lily/k618/chaos_build/libbpf/libbpf.a
LIBBPF_INC=/home/lily/k618/chaos_build/libbpf-install/usr/include
if [ ! -f "$LIBBPF_A" ]; then
	LIBBPF_A=/home/dev/k618/chaos_build/libbpf/libbpf.a
	LIBBPF_INC=/home/dev/k618/chaos_build/libbpf-install/usr/include
fi
if [ ! -f "$LIBBPF_A" ] || [ ! -d "$LIBBPF_INC/bpf" ]; then
	echo "[cache_ext] building arm64 static libbpf + headers..."
	make -C "$COMMON/tools/lib/bpf" \
		ARCH=arm64 \
		CC="$CLANG --target=aarch64-linux-gnu" \
		LD=/usr/lib/llvm-22/bin/ld.lld \
		AR=/usr/lib/llvm-22/bin/llvm-ar \
		OUTPUT="$OUT/libbpf/" \
		DESTDIR="$OUT/libbpf-install" \
		prefix=/usr \
		BUILD_STATIC_ONLY=1 \
		EXTRA_CFLAGS="-O2 -g -D_GNU_SOURCE" \
		install_headers "$OUT/libbpf/libbpf.a"
	LIBBPF_A="$OUT/libbpf/libbpf.a"
	LIBBPF_INC="$OUT/libbpf-install/usr/include"
fi

echo "[cache_ext] BTF source: $BTF_SRC"
"$BPFTOOL" btf dump file "$BTF_SRC" format c > "$OUT/vmlinux.h"

echo "[cache_ext] compiling cache_ext.bpf.c (arm64 CO-RE)..."
"$CLANG" -g -O2 -Wall -Wextra -Wno-unused-parameter -target bpf -D__TARGET_ARCH_arm64 \
	-I"$OUT" -I"$DIR" -I"$LIBBPF_INC" \
	-c "$DIR/cache_ext.bpf.c" -o "$OUT/cache_ext.bpf.o"

# Guard: zero BPF-to-BPF subprogs (.text == 0) to avoid ARM64 PAC JIT issues.
TEXT_SZ=$(/usr/lib/llvm-22/bin/llvm-readelf -S "$OUT/cache_ext.bpf.o" | awk '$2==".text"{print $6}')
if [ -n "${TEXT_SZ:-}" ] && [ "$TEXT_SZ" != "00000000" ] && [ "$TEXT_SZ" != "0000000000000000" ]; then
	echo "[cache_ext] ERROR: cache_ext.bpf.o .text=$TEXT_SZ != 0 (ARM64 PAC redline)" >&2
	exit 1
fi

"$BPFTOOL" gen skeleton "$OUT/cache_ext.bpf.o" > "$OUT/cache_ext.skel.h"

echo "[cache_ext] building static arm64 cache_extd..."
SYSROOT_LIB=${SYSROOT_LIB:-/home/lily/k618/arm64-sysroot/lib}
[ -d "$SYSROOT_LIB" ] || SYSROOT_LIB=/home/dev/k618/arm64-sysroot/lib
EXTRA_LFLAGS=()
[ -d "$SYSROOT_LIB" ] && EXTRA_LFLAGS+=(-L"$SYSROOT_LIB")
"$CLANG" --target=aarch64-linux-gnu -O2 -Wall -Wextra -Wno-sign-compare \
	-ffunction-sections -fdata-sections -Wl,--gc-sections \
	-I"$OUT" -I"$DIR" -I"$LIBBPF_INC" -I"$COMMON/tools/include/uapi" \
	"$DIR/cache_extd.c" "$LIBBPF_A" \
	"${EXTRA_LFLAGS[@]}" -lelf -lz -lzstd -lpthread -ldl -lm -static \
	-o "$OUT/cache_extd"

/usr/lib/llvm-22/bin/llvm-strip --strip-all "$OUT/cache_extd"
ls -lh "$OUT/cache_extd"
sha256sum "$OUT/cache_extd"
echo "[cache_ext] OK: $OUT/cache_extd"
