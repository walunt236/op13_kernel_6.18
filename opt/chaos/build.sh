#!/usr/bin/env bash
# Cross-compile chaos (C BPF CO-RE + zero-dep Rust static arm64 userspace).
set -euo pipefail

DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
WORK=${WORK:-/home/dev/k618/actions-runner-618/_work/op13_kernel_6.18/op13_kernel_6.18}
COMMON=${COMMON:-$WORK/src/common}
BTF_SRC=${BTF_SRC:-$WORK/out/gki/vmlinux.unstripped}
OUT=${OUT:-/home/dev/k618/chaos_build}
CLANG=${CLANG:-/usr/lib/llvm-22/bin/clang}
BPFTOOL=${BPFTOOL:-/usr/sbin/bpftool}

if [ ! -x "$BPFTOOL" ]; then
	FALLBACK_BPFTOOL="$WORK/src/mods8850/kernel_platform/oplus/tools/bpftool"
	if [ -x "$FALLBACK_BPFTOOL" ]; then
		echo "[chaos] BPFTOOL '$BPFTOOL' is not executable; falling back to '$FALLBACK_BPFTOOL'"
		BPFTOOL="$FALLBACK_BPFTOOL"
	else
		echo "[chaos] ERROR: BPFTOOL '$BPFTOOL' is not executable and fallback '$FALLBACK_BPFTOOL' is missing" >&2
		exit 1
	fi
fi

mkdir -p "$OUT/libbpf" "$OUT/libbpf-install"
echo "[chaos] building arm64 static libbpf + headers..."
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

echo "[chaos] BTF source: $BTF_SRC"
"$BPFTOOL" btf dump file "$BTF_SRC" format c > "$OUT/vmlinux.h"

echo "[chaos] building BPF object (arm64 CO-RE)..."
"$CLANG" -g -O2 -Wall -Wextra -Wno-unused-parameter -target bpf -D__TARGET_ARCH_arm64 \
	-I"$OUT" \
	-I"$DIR" \
	-I"$OUT/libbpf-install/usr/include" \
	-I"$COMMON/tools/sched_ext/include" \
	-c "$DIR/chaos.bpf.c" -o "$OUT/chaos.bpf.o"

# Guard: zero BPF-to-BPF subprogs (.text == 0) to avoid ARM64 PAC JIT Oops
TEXT_SZ=$(/usr/lib/llvm-22/bin/llvm-readelf -S "$OUT/chaos.bpf.o" | awk '$2==".text"{print $6}')
if [ -n "${TEXT_SZ:-}" ] && [ "$TEXT_SZ" != "00000000" ] && [ "$TEXT_SZ" != "0000000000000000" ]; then
	echo "[chaos] ERROR: chaos.bpf.o .text=$TEXT_SZ != 0 (ARM64 PAC redline)" >&2
	exit 1
fi

"$BPFTOOL" gen skeleton "$OUT/chaos.bpf.o" > "$OUT/chaos.skel.h"

echo "[chaos] building standalone M12 frame_obs BPF object (arm64 CO-RE)..."
"$CLANG" -g -O2 -Wall -Wextra -Wno-unused-parameter -target bpf -D__TARGET_ARCH_arm64 \
	-I"$OUT" \
	-I"$DIR" \
	-I"$OUT/libbpf-install/usr/include" \
	-c "$DIR/frame_obs.bpf.c" -o "$OUT/frame_obs.bpf.o"

# Guard: zero BPF-to-BPF subprogs (.text == 0) on frame_obs.bpf.o too (ARM64 PAC redline)
F_TEXT_SZ=$(/usr/lib/llvm-22/bin/llvm-readelf -S "$OUT/frame_obs.bpf.o" | awk '$2==".text"{print $6}')
if [ -n "${F_TEXT_SZ:-}" ] && [ "$F_TEXT_SZ" != "00000000" ] && [ "$F_TEXT_SZ" != "0000000000000000" ]; then
	echo "[chaos] ERROR: frame_obs.bpf.o .text=$F_TEXT_SZ != 0 (ARM64 PAC redline)" >&2
	exit 1
fi

"$BPFTOOL" gen skeleton "$OUT/frame_obs.bpf.o" > "$OUT/frame_obs.skel.h"

echo "[chaos] building C libbpf/skel FFI shim..."
"$CLANG" --target=aarch64-linux-gnu -O2 -Wall -Wextra -Wno-sign-compare \
	-ffunction-sections -fdata-sections \
	-I"$OUT" -I"$DIR" \
	-I"$OUT/libbpf-install/usr/include" \
	-I"$COMMON/tools/sched_ext/include" \
	-I"$COMMON/tools/include/uapi" \
	-c "$DIR/bpf_shim.c" -o "$OUT/bpf_shim.o"

echo "[chaos] building Rust userspace (aarch64-unknown-linux-gnu, oryon-1)..."
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$OUT/cargo_target}"
(cd "$DIR" && CARGO_TARGET_DIR="$CARGO_TARGET_DIR" cargo build --release --target aarch64-unknown-linux-gnu)
RUST_LIB="$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release/libchaos_rs.a"

echo "[chaos] linking static arm64 loader..."
SYSROOT_LIB=${SYSROOT_LIB:-/home/dev/k618/arm64-sysroot/lib}
EXTRA_LFLAGS=()
[ -d "$SYSROOT_LIB" ] && EXTRA_LFLAGS+=(-L"$SYSROOT_LIB")
"$CLANG" --target=aarch64-linux-gnu -O2 -Wl,--gc-sections \
	"${EXTRA_LFLAGS[@]}" \
	"$OUT/bpf_shim.o" "$RUST_LIB" "$OUT/libbpf/libbpf.a" \
	-lelf -lz -lzstd -lpthread -ldl -lm -static -o "$OUT/chaos"

/usr/lib/llvm-22/bin/llvm-strip --strip-all "$OUT/chaos"
ls -lh "$OUT/chaos"
sha256sum "$OUT/chaos"
echo "[chaos] OK: $OUT/chaos"
