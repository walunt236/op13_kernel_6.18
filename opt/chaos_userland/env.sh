#!/usr/bin/env bash
# Shared LLVM 22 + SM8750 Oryon-1 Android arm64 cross-compile environment.
set -euo pipefail

export NDK_ROOT="${NDK_ROOT:-/home/lily/k618/ndk/android-ndk-r28c}"
export NDK_SYSROOT="$NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/sysroot"
export NDK_CLANG_RT_DIR="$(echo "$NDK_ROOT"/toolchains/llvm/prebuilt/linux-x86_64/lib/clang/*/lib/linux)"
export LLVM_BIN="${LLVM_BIN:-/usr/lib/llvm-22/bin}"
export API_LEVEL="${API_LEVEL:-35}"
export TRIPLE="aarch64-linux-android${API_LEVEL}"

export CC="$LLVM_BIN/clang"
export CXX="$LLVM_BIN/clang++"
export LD="$LLVM_BIN/ld.lld"
export AR="$LLVM_BIN/llvm-ar"
export NM="$LLVM_BIN/llvm-nm"
export RANLIB="$LLVM_BIN/llvm-ranlib"
export STRIP="$LLVM_BIN/llvm-strip"
export READELF="$LLVM_BIN/llvm-readelf"
export OBJDUMP="$LLVM_BIN/llvm-objdump"
export PROFDATA="$LLVM_BIN/llvm-profdata"

export ORYON_CFLAGS="--target=$TRIPLE --sysroot=$NDK_SYSROOT -mcpu=oryon-1 -mbranch-protection=standard -O3 -DNDEBUG -fPIC -fomit-frame-pointer -fno-plt -fvisibility=default"
export ORYON_LTO_CFLAGS="-flto=full"
# CounterPoint Oryon-1 proof: 16KB gives 0% ARM64 CONT_PTE TLB coalescing, while
# 64KB (0x10000) aligns PT_LOAD to exact 16x4KB CONT_PTE boundaries (-89% dTLB walks on C0).
export ORYON_LDFLAGS="--target=$TRIPLE --sysroot=$NDK_SYSROOT -fuse-ld=$LD -nodefaultlibs -L$NDK_SYSROOT/usr/lib/aarch64-linux-android/$API_LEVEL -L$NDK_CLANG_RT_DIR -Wl,--as-needed -Wl,--icf=safe -Wl,--gc-sections -Wl,-O3 -Wl,-z,max-page-size=65536 -Wl,--build-id=sha1"
export ORYON_LTO_LDFLAGS="-flto=full -Wl,-mllvm,-enable-ext-tsp-block-placement=true -Wl,--lto-O3"
export ORYON_BUILTINS="-l:libclang_rt.builtins-aarch64-android.a"
export ORYON_LIBS="-lc -lm -ldl $ORYON_BUILTINS"

export USERLAND_OUT="${USERLAND_OUT:-/home/lily/k618/userland_build}"
mkdir -p "$USERLAND_OUT/stock_libs" "$USERLAND_OUT/out_libs" "$USERLAND_OUT/pgo" "$USERLAND_OUT/src"
