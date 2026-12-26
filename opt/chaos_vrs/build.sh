#!/usr/bin/env bash
# Cross-compile M14 libVkLayer_chaos_vrs.so + chaos_vk_bench for Android arm64 (SM8750 Oryon-1).
set -euo pipefail

DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
NDK_ROOT="${NDK_ROOT:-/home/lily/k618/ndk/android-ndk-r28c}"
NDK_SYSROOT="$NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/sysroot"
NDK_CLANG_RT_DIR="$(echo "$NDK_ROOT"/toolchains/llvm/prebuilt/linux-x86_64/lib/clang/*/lib/linux)"
LLVM_BIN="${LLVM_BIN:-/usr/lib/llvm-22/bin}"
API_LEVEL="${API_LEVEL:-35}"
TRIPLE="aarch64-linux-android${API_LEVEL}"
OUT="${OUT:-/tmp/chaos_vrs_build}"

mkdir -p "$OUT"
python3 "$DIR/gen_spv.py" "$OUT/bench_spv.h"

CFLAGS=(
	--target="$TRIPLE"
	--sysroot="$NDK_SYSROOT"
	-mcpu=oryon-1
	-mbranch-protection=standard
	-O3 -DNDEBUG -fPIC -Wall -Wextra -Werror
	-I"$DIR" -I"$OUT"
)
LDFLAGS=(
	--target="$TRIPLE"
	--sysroot="$NDK_SYSROOT"
	--ld-path="$LLVM_BIN/ld.lld"
	-nodefaultlibs
	-L"$NDK_SYSROOT/usr/lib/aarch64-linux-android/$API_LEVEL"
	-L"$NDK_CLANG_RT_DIR"
	-Wl,--as-needed -Wl,--gc-sections -Wl,-O3 -Wl,-z,max-page-size=16384
)
LIBS=(-lc -lm -ldl -l:libclang_rt.builtins-aarch64-android.a)

echo "[chaos_vrs] building libVkLayer_chaos_vrs.so..."
"$LLVM_BIN/clang" "${CFLAGS[@]}" -fvisibility=hidden -shared \
	-Wl,-soname,libVkLayer_chaos_vrs.so \
	"$DIR/libVkLayer_chaos_vrs.c" \
	"${LDFLAGS[@]}" "${LIBS[@]}" \
	-o "$OUT/libVkLayer_chaos_vrs.so"

echo "[chaos_vrs] building chaos_vk_bench..."
"$LLVM_BIN/clang" "${CFLAGS[@]}" -fPIE -pie \
	"$DIR/chaos_vk_bench.c" \
	"${LDFLAGS[@]}" "${LIBS[@]}" \
	-o "$OUT/chaos_vk_bench"

"$LLVM_BIN/llvm-strip" --strip-unneeded "$OUT/libVkLayer_chaos_vrs.so"
"$LLVM_BIN/llvm-strip" --strip-all "$OUT/chaos_vk_bench"

ls -lh "$OUT/libVkLayer_chaos_vrs.so" "$OUT/chaos_vk_bench"
sha256sum "$OUT/libVkLayer_chaos_vrs.so" "$OUT/chaos_vk_bench"
echo "[chaos_vrs] OK"
