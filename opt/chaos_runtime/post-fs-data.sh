#!/system/bin/sh
# Early ART ISA props (must precede odsign/odrefresh) + cross-partition NoMount XML overlays.
MODDIR=${0%/*}
RP="/data/adb/ksu/bin/resetprop"
if [ -x "$RP" ]; then
  "$RP" dalvik.vm.isa.arm64.features lse,crc,fp16,dotprod >/dev/null 2>&1 || true
  "$RP" dalvik.vm.dex2oat-minidebuginfo false >/dev/null 2>&1 || true
  "$RP" dalvik.vm.minidebuginfo false >/dev/null 2>&1 || true
  # Tighten QHD+ 120Hz SurfaceFlinger pipeline (24.2ms -> 15.5ms, ~1 full frame lower touch-to-photon)
  # while preserving auto_latch_unsignaled=1 and enable_gl_backpressure=1 for zero tearing.
  "$RP" debug.sf.early.app.duration 9500000 >/dev/null 2>&1 || true
  "$RP" debug.sf.late.app.duration 9500000 >/dev/null 2>&1 || true
  "$RP" debug.sf.earlyGl.app.duration 9500000 >/dev/null 2>&1 || true
  "$RP" debug.sf.early.sf.duration 6000000 >/dev/null 2>&1 || true
  "$RP" debug.sf.late.sf.duration 6000000 >/dev/null 2>&1 || true
  "$RP" debug.sf.earlyGl.sf.duration 6000000 >/dev/null 2>&1 || true
  "$RP" debug.sf.predict_hwc_composition_strategy 1 >/dev/null 2>&1 || true
fi
NM="/data/adb/modules/nomount/bin/nm"
[ -x "$NM" ] || exit 0
for rel in \
  my_product/etc/DexConfig/android_dexopt_config.xml \
  my_product/etc/sys_touch_preload_config.xml \
  my_product/etc/extension/sys_custom_memory_nirvana_config.xml \
  my_stock/etc/extension/sys_memory_nirvana_config.xml \
  odm/etc/ThermalServiceConfig/sys_thermal_config.xml \
  odm/etc/temperature_profile/sys_thermal_control_config.xml; do
  src="$MODDIR/overlays/$rel"
  dst="/$rel"
  if [ -f "$src" ] && [ -f "$dst" ]; then
    "$NM" rule del "$dst" >/dev/null 2>&1 || true
    "$NM" rule add "$dst" "$src" >/dev/null 2>&1 || true
  fi
done
