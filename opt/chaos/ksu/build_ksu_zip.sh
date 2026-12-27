#!/usr/bin/env bash
# Build unified flashable KernelSU zip for Chaos Suite (sched_ext + chaos-xray + runtime).
set -euo pipefail

DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
CHAOS_DIR=$(cd "$DIR/.." && pwd)
OPT_DIR=$(cd "$CHAOS_DIR/.." && pwd)
XRAY_DIR="$OPT_DIR/chaos_xray"
RT_DIR="$OPT_DIR/chaos_runtime"
BUILD_OUT=${BUILD_OUT:-/home/lily/k618/chaos_build}
BIN="$BUILD_OUT/chaos"
XRAY_BIN="$BUILD_OUT/chaos-xray"
ZIP_OUT="$BUILD_OUT/chaos-ksu.zip"
STAGE="$BUILD_OUT/ksu_stage"

[ -x "$BIN" ] || OUT="$BUILD_OUT" bash "$CHAOS_DIR/build.sh"
[ -x "$XRAY_BIN" ] || OUT="$BUILD_OUT" bash "$XRAY_DIR/build.sh"

rm -rf "$STAGE" "$ZIP_OUT"
mkdir -p "$STAGE/bin" "$STAGE/system_ext/etc/permissions"

cp "$DIR/module.prop" "$DIR/customize.sh" "$DIR/service.sh" "$DIR/action.sh" "$DIR/uninstall.sh" "$DIR/trim_profiles.sh" "$STAGE/"
cp "$BIN" "$STAGE/bin/chaos"
cp "$XRAY_BIN" "$STAGE/bin/chaos-xray"
[ -x "$BUILD_OUT/io_prefetch" ] && cp "$BUILD_OUT/io_prefetch" "$STAGE/bin/io_prefetch"
for _ce in "$BUILD_OUT/cache_extd" /home/lily/k618/cache_ext_build/cache_extd /tmp/cache_ext_build/cache_extd; do
	[ -x "$_ce" ] && { cp "$_ce" "$STAGE/bin/cache_extd"; break; }
done
for _vrs in "$BUILD_OUT/libVkLayer_chaos_vrs.so" /tmp/chaos_vrs_build/libVkLayer_chaos_vrs.so; do
	[ -f "$_vrs" ] && { cp "$_vrs" "$STAGE/bin/libVkLayer_chaos_vrs.so"; break; }
done

cp "$RT_DIR/system.prop" "$RT_DIR/post-fs-data.sh" "$RT_DIR/reopt_apps.sh" "$STAGE/"
cp "$RT_DIR/service.sh" "$STAGE/runtime.sh"
cp "$RT_DIR/system_ext/etc/permissions/oplus-feature-hans.xml" \
   "$STAGE/system_ext/etc/permissions/oplus-feature-hans.xml"
cp -r "$RT_DIR/overlays" "$STAGE/overlays"

chmod 755 "$STAGE/bin/chaos" "$STAGE/bin/chaos-xray" \
          "$STAGE/customize.sh" "$STAGE/post-fs-data.sh" "$STAGE/service.sh" \
          "$STAGE/runtime.sh" "$STAGE/action.sh" "$STAGE/reopt_apps.sh" \
          "$STAGE/uninstall.sh" "$STAGE/trim_profiles.sh"
[ -f "$STAGE/bin/io_prefetch" ] && chmod 755 "$STAGE/bin/io_prefetch"
[ -f "$STAGE/bin/cache_extd" ] && chmod 755 "$STAGE/bin/cache_extd"
[ -f "$STAGE/bin/libVkLayer_chaos_vrs.so" ] && chmod 755 "$STAGE/bin/libVkLayer_chaos_vrs.so"
find "$STAGE/system_ext" "$STAGE/overlays" -type f -exec chmod 644 {} +

(cd "$STAGE" && python3 -c '
import os, zipfile, sys
out = sys.argv[1]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    for root, dirs, files in os.walk("."):
        for f in sorted(files):
            p = os.path.join(root, f)
            arc = os.path.relpath(p, ".")
            zi = zipfile.ZipInfo(arc)
            zi.create_system = 3
            mode = 0o755 if (f.endswith(".sh") or arc.startswith("bin/")) else 0o644
            zi.external_attr = mode << 16
            with open(p, "rb") as fh:
                z.writestr(zi, fh.read(), zipfile.ZIP_DEFLATED)
' "$ZIP_OUT")

rm -rf "$STAGE"
python3 -m zipfile -l "$ZIP_OUT"
ls -lh "$ZIP_OUT"
sha256sum "$ZIP_OUT"
echo "[chaos-ksu] OK: $ZIP_OUT"
