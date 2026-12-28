#!/system/bin/sh
# Comprehensive ART AOT re-optimization helper for SM8750 Oryon (+lse,+crc,+fp16,+dotprod).
# Only run AFTER rebooting with dalvik.vm.isa.arm64.features=lse,crc,fp16,dotprod active!
# Modes:
#   sh reopt_apps.sh          # Full: boot.oat + system_server + core UI + all 3rd-party apps
#   sh reopt_apps.sh --apps   # Skip odrefresh; recompile core UI + 3rd-party apps only
set -u

SKIP_BOOT=0
[ "${1:-}" = "--apps" ] && SKIP_BOOT=1

FEAT=$(getprop dalvik.vm.isa.arm64.features)
echo "[chaos-rt] live dalvik.vm.isa.arm64.features=$FEAT"
case "$FEAT" in
*lse*) ;;
*)
  echo "[chaos-rt] ERROR: lse not active yet! Reboot once so system.prop takes effect, then re-run."
  exit 1
  ;;
esac

oat_has_lse() {
  local f="$1"
  [ -r "$f" ] || return 1
  oatdump --header-only --oat-file="$f" 2>/dev/null | grep -A 1 "INSTRUCTION SET FEATURES" | grep -q ",lse"
}

oat_filter() {
  local f="$1"
  [ -r "$f" ] || return 0
  oatdump --header-only --oat-file="$f" 2>/dev/null | awk -F'= ' '/compiler-filter/{print $2; exit}'
}

if [ "$SKIP_BOOT" -eq 0 ]; then
  echo "[chaos-rt] 1/3 Rebuilding boot image & system_server via odrefresh --force-compile ..."
  /apex/com.android.art/bin/odrefresh --force-compile || true
else
  echo "[chaos-rt] 1/3 Skipping odrefresh (--apps)"
fi

echo "[chaos-rt] 2/3 Recompiling core system UI & IME (speed, +lse,+crc,+fp16,+dotprod) ..."
for pkg in com.android.systemui com.android.launcher com.android.settings \
           com.google.android.inputmethod.latin com.android.phone; do
  if pm path "$pkg" >/dev/null 2>&1; then
    echo "  -> speed: $pkg"
    cmd package compile -m speed -f "$pkg" >/dev/null 2>&1 || true
  fi
done

echo "[chaos-rt] 3/3 Sweeping heavy daily + all installed 3rd-party apps ..."
HEAVY_PKGS="com.tencent.mm com.tencent.mobileqq tv.danmaku.bili com.ss.android.ugc.aweme com.twitter.android com.max.xiaoheihe com.android.chrome com.autonavi.minimap com.eg.android.AlipayGphone com.jingdong.app.mall com.taobao.taobao com.xingin.xhs com.zhihu.android com.alibaba.android.rimet com.baidu.netdisk"

reopt_pkg() {
  local pkg="$1" force_speed="$2" odex cf
  pm path "$pkg" >/dev/null 2>&1 || return 0
  odex=$(ls /data/app/*/${pkg}*/oat/arm64/base.odex 2>/dev/null | head -n 1)
  cf=$(oat_filter "${odex:-}")

  # Skip if already speed/speed-profile AND compiled with +lse
  if [ "$force_speed" -eq 0 ] && { [ "$cf" = "speed-profile" ] || [ "$cf" = "speed" ]; } && oat_has_lse "${odex:-}"; then
    return 0
  fi

  cmd package compile -m speed-profile -f "$pkg" >/dev/null 2>&1 || true
  odex=$(ls /data/app/*/${pkg}*/oat/arm64/base.odex 2>/dev/null | head -n 1)
  cf=$(oat_filter "${odex:-}")
  if [ "$cf" != "speed-profile" ] && [ "$force_speed" -eq 1 ]; then
    echo "  -> speed (fallback from ${cf:-verify}): $pkg"
    cmd package compile -m speed -f "$pkg" >/dev/null 2>&1 || true
  elif [ "$cf" = "speed-profile" ]; then
    echo "  -> speed-profile (+lse): $pkg"
  fi
}

for pkg in $HEAVY_PKGS; do
  reopt_pkg "$pkg" 1
done

N_SWEEP=0
for line in $(pm list packages -3 2>/dev/null); do
  pkg="${line#package:}"
  [ -n "$pkg" ] || continue
  reopt_pkg "$pkg" 0
  N_SWEEP=$((N_SWEEP + 1))
done
echo "[chaos-rt] Swept $N_SWEEP 3rd-party packages."

echo "[chaos-rt] Verifying compiled ISA features:"
for f in /data/misc/apexdata/com.android.art/dalvik-cache/arm64/boot.oat \
         /data/dalvik-cache/arm64/system_ext@priv-app@SystemUI@SystemUI.apk@classes.dex; do
  if [ -r "$f" ]; then
    echo "  $f:"
    oatdump --header-only --oat-file="$f" 2>/dev/null | grep -E "INSTRUCTION SET FEATURES|compiler-filter" -A 1 || true
  fi
done
echo "[chaos-rt] DONE."
