#!/system/bin/sh
SKIPUNZIP=0

if [ ! -r /sys/kernel/sched_ext/state ]; then
  ui_print "! ERROR: CONFIG_SCHED_CLASS_EXT is not enabled on this kernel"
  abort "! Aborting installation."
fi

mkdir -p /data/adb/chaos /data/adb/chaos_runtime
[ -f /data/adb/chaos/profile ] || echo "auto" > /data/adb/chaos/profile
rm -f /data/adb/chaos/boot_fail_cnt

mkdir -p "$MODPATH/system/bin"
ln -sf /data/adb/modules/chaos/bin/chaos "$MODPATH/system/bin/chaos"
ln -sf /data/adb/modules/chaos/bin/chaos-xray "$MODPATH/system/bin/chaos-xray"
ln -sf ../system_ext "$MODPATH/system/system_ext"

set_perm "$MODPATH/bin/chaos" 0 0 0755
set_perm "$MODPATH/bin/chaos-xray" 0 0 0755
[ -f "$MODPATH/bin/cache_extd" ] && set_perm "$MODPATH/bin/cache_extd" 0 0 0755
[ -f "$MODPATH/bin/io_prefetch" ] && set_perm "$MODPATH/bin/io_prefetch" 0 0 0755
[ -f "$MODPATH/bin/libVkLayer_chaos_vrs.so" ] && set_perm "$MODPATH/bin/libVkLayer_chaos_vrs.so" 0 0 0755
set_perm "$MODPATH/post-fs-data.sh" 0 0 0755
set_perm "$MODPATH/service.sh" 0 0 0755
set_perm "$MODPATH/runtime.sh" 0 0 0755
set_perm "$MODPATH/action.sh" 0 0 0755
set_perm "$MODPATH/reopt_apps.sh" 0 0 0755
set_perm "$MODPATH/trim_profiles.sh" 0 0 0755
set_perm "$MODPATH/uninstall.sh" 0 0 0755
set_perm "$MODPATH/system_ext/etc/permissions/oplus-feature-hans.xml" 0 0 0644
set_perm "$MODPATH/overlays/my_product/etc/DexConfig/android_dexopt_config.xml" 0 0 0644
set_perm "$MODPATH/overlays/odm/etc/ThermalServiceConfig/sys_thermal_config.xml" 0 0 0644

# Mark legacy split modules for clean removal on reboot.
for old in chaos_sched chaos_runtime chaos_xray; do
  if [ -d "/data/adb/modules/$old" ]; then
    touch "/data/adb/modules/$old/remove"
    ui_print "- Scheduled legacy module '$old' for removal"
  fi
done

ui_print "- Installed Chaos Suite v11.0 (sched_ext + MPC + cache_ext + io_prefetch + chaos-xray + runtime)"
ui_print "- CLI: chaos status|audit|mpc|frame|verify, chaos-xray snap|watch|report|verify"
