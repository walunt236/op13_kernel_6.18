#!/system/bin/sh
# Unified zero-daemon SM8750 runtime tuner (chaos_runtime v2.4).

MODDIR=${0%/*}
STATE_DIR="/data/adb/chaos_runtime"
LOG="$STATE_DIR/boot.log"
THP="/sys/kernel/mm/transparent_hugepage"
MODE=boot
[ "${1:-}" = "--now" ] && MODE=now
FAILS=0
mkdir -p "$STATE_DIR"

if [ "$MODE" = boot ]; then
  i=0
  while [ "$(getprop sys.boot_completed)" != "1" ] && [ "$i" -lt 120 ]; do
    sleep 1
    i=$((i + 1))
  done
  sleep 5
fi

trim_log() {
  [ -f "$LOG" ] || return 0
  lines=$(wc -l < "$LOG" 2>/dev/null || echo 0)
  if [ "$lines" -gt 300 ]; then
    tail -n 150 "$LOG" > "$LOG.tmp" 2>/dev/null && mv -f "$LOG.tmp" "$LOG"
  fi
}

w() {
  local p="$1" v="$2" got
  if [ ! -e "$p" ]; then
    echo "  [SKIP] $p" >> "$LOG"
    return 0
  fi
  [ -w "$p" ] || chmod 0644 "$p" 2>/dev/null
  if ! printf '%s\n' "$v" > "$p" 2>>"$LOG"; then
    echo "  [FAIL] $p <- $v" >> "$LOG"
    FAILS=$((FAILS + 1))
    return 1
  fi
  got=$(cat "$p" 2>/dev/null | tr -d '\n')
  [ "$got" = "$v" ] && return 0
  case "$got" in
    *"$v"*) return 0 ;;
  esac
  echo "  [MISMATCH] $p want=$v got=$got" >> "$LOG"
  FAILS=$((FAILS + 1))
  return 1
}

apply_overlays() {
  local nm="/data/adb/modules/nomount/bin/nm"
  [ -x "$nm" ] && [ -f "$MODDIR/post-fs-data.sh" ] || return 0
  if ! "$nm" rule list 2>/dev/null | grep -q "$MODDIR/overlays/odm/etc/temperature_profile/sys_thermal_control_config.xml"; then
    sh "$MODDIR/post-fs-data.sh"
  fi
}

apply_thp() {
  # M13 cache_extd dynamically governs hugepages-64kB/enabled; avoid clobbering it once running.
  # CounterPoint Oryon-1 PMU proof: 16kB mTHP gives 0% ARM64 CONT_PTE TLB coalescing
  # (+17% slower on C0, +14% slower on C1) while shattering order-9 (2MB) blocks to 0 and
  # blocking M35 Huge-Text MADV_COLLAPSE. Keep 16kB=never, 64kB=CONT_PTE, 2048kB=madvise.
  local ce_live=0
  pidof cache_extd >/dev/null 2>&1 && ce_live=1
  w "$THP/enabled" madvise
  w "$THP/defrag" defer
  for spec in 16:never 64:always 2048:madvise 32:never 128:never 256:never 512:never 1024:never; do
    [ "$ce_live" -eq 1 ] && [ "${spec%%:*}" = "64" ] && continue
    w "$THP/hugepages-${spec%%:*}kB/enabled" "${spec##*:}"
  done
}

apply_mm() {
  local ce_live=0
  pidof cache_extd >/dev/null 2>&1 && ce_live=1
  w /proc/sys/vm/min_free_kbytes 32768
  w /proc/sys/vm/watermark_scale_factor 80
  w /proc/sys/vm/dirty_ratio 10
  w /proc/sys/vm/dirty_background_ratio 3
  w /proc/sys/vm/page-cluster 0
  if [ -e /proc/sys/vm/compact_target_order ]; then
    w /proc/sys/vm/compact_target_order 4
    w /proc/sys/vm/watermark_boost_factor 0
    [ "$ce_live" -eq 0 ] && w /proc/sys/vm/compaction_proactiveness 5
  else
    [ "$ce_live" -eq 0 ] && w /proc/sys/vm/compaction_proactiveness 5
  fi
  w /proc/sys/vm/stat_interval 5
  w /proc/sys/vm/max_map_count 262144
  w /sys/kernel/mm/lru_gen/enabled 0x0003
  w /sys/kernel/mm/lru_gen/min_ttl_ms 1000
  w /proc/sys/vm/dirty_expire_centisecs 1000
  w /sys/kernel/mm/memcomp/dedup_enable 1
  w /sys/kernel/mm/memcomp/recomp_enable 0
  w /sys/kernel/mm/memcomp/zstd_enable 1
  w /sys/kernel/mm/memcomp/zstd_level 3
  w /sys/kernel/mm/memcomp/rust_lz4_enable 1
  w /sys/kernel/mm/memcomp/entropy_skip_enable 1
  w /sys/module/memcomp/parameters/max_stored_pct 50
  # Mute markov_prefault via 0-cost static_branch_disable (live telemetry: 3 hits / 41k major faults).
  if [ -e /proc/markov_prefault ]; then
    printf 'enable 0\n' > /proc/markov_prefault 2>>"$LOG" || FAILS=$((FAILS + 1))
  fi
}

apply_gpu() {
  local dbfs
  w /sys/class/kgsl/kgsl-3d0/min_pwrlevel 13
  w /sys/class/kgsl/kgsl-3d0/default_pwrlevel 13
  w /sys/class/devfreq/kgsl-busmon/min_freq 160000000
  w /sys/class/devfreq/kgsl-busmon/sampling_interval 10000
  w /sys/class/kgsl/kgsl-3d0/idle_timer 64
  # Disable msm_drm sde_evtlog_log (0.62% of all kernel CPU cycles on every 120Hz frame).
  dbfs=$(sed -n 's/^[^ ]* \([^ ]*\) debugfs .*/\1/p' /proc/mounts | head -n 1)
  [ -n "$dbfs" ] && [ -e "$dbfs/dri/0/debug/enable" ] && w "$dbfs/dri/0/debug/enable" 0
  # Align QTI memlat DDR/LLCC sampling with 120Hz frame cadence (8.33ms -> 8ms), unlock
  # hardware LLCC bwmon max_freq (806MHz -> 1211MHz), and enable C1 Prime sched_boost parity.
  w /sys/devices/system/cpu/bus_dcvs/memlat_settings/sample_ms 8
  for llcc_max in /sys/devices/system/cpu/bus_dcvs/LLCC/*bwmon-llcc-*/max_freq; do
    [ -e "$llcc_max" ] && w "$llcc_max" 1211000
  done
  for llcc_p in /sys/devices/system/cpu/bus_dcvs/LLCC/*bwmon-llcc-prime; do
    [ -d "$llcc_p" ] || continue
    w "$llcc_p/use_sched_boost" 1
    # 933 MHz sits at the exact SM8750 pre-cliff LLCC sweet spot (~38 mW vs +200 mW at 1066/1211 MHz);
    # max_freq stays 1211000 so genuine heavy bandwidth bursts still reach peak 1211 MHz.
    w "$llcc_p/sched_boost_freq" 933000
  done
}

apply_sched() {
  local olk_p="/sys/module/oplus_locking_strategy/parameters/locking_enable"
  local olk_cur olk_want
  # Unlock SM8750 C1 Prime 4.20/4.32 GHz hardware boost OPPs (thermal/game-capped by chaos MPC).
  [ -e /sys/devices/system/cpu/cpufreq/boost ] && w /sys/devices/system/cpu/cpufreq/boost 1
  [ -e /proc/sys/kernel/sched_schedstats ] && w /proc/sys/kernel/sched_schedstats 0
  w /proc/oplus_lpm/oplus_irq_hook_on 0
  w /proc/oplus_lpm/oplus_alarmtimer_hook_on 0
  w /proc/oplus_freqreq_monitor/fqm_enable 0
  w /proc/oplus_freqreq_monitor/fqm_dump_enable 0
  # Clear redundant LK_FUTEX_ENABLE (4) | LK_MONITOR_ENABLE (64) (handled by chaos raw_tp/sys_enter).
  if [ -r "$olk_p" ]; then
    olk_cur=$(cat "$olk_p" 2>/dev/null)
    case "$olk_cur" in
      ''|*[!0-9]*) ;;
      *)
        olk_want=$((olk_cur & ~68))
        [ "$olk_want" != "$olk_cur" ] && w "$olk_p" "$olk_want"
        ;;
    esac
  fi
  for dev in /sys/block/sd[a-f]/queue/rq_affinity; do
    [ -e "$dev" ] && w "$dev" 2
  done
  for dev in /sys/block/sd[a-f]/queue/iostats /sys/block/dm-*/queue/iostats; do
    [ -e "$dev" ] && w "$dev" 0
  done
  data_dev=$(df /data 2>/dev/null | awk 'NR==2{sub(".*/", "", $1); print $1}')
  if [ -n "$data_dev" ] && [ -e "/sys/block/$data_dev/queue/read_ahead_kb" ]; then
    w "/sys/block/$data_dev/queue/read_ahead_kb" 128
  fi
  for dev in /sys/block/sd[a-f]/queue/scheduler; do
    if [ -r "$dev" ] && grep -qw ufs_bbr "$dev" 2>/dev/null; then
      w "$dev" ufs_bbr
    fi
  done
  # Isolate high-rate Wi-Fi CE IRQs onto C0 cores 2-5 (aligned with wlan0 RPS=0x3c)
  # and move touchscreen IRQ off congested CPU0 onto clean CPU1.
  for irq in $(awk -F: '/pci0_wlan_ce_/{gsub(/ /,"",$1); print $1}' /proc/interrupts 2>/dev/null); do
    [ -e "/proc/irq/$irq/smp_affinity_list" ] && w "/proc/irq/$irq/smp_affinity_list" "2-5"
  done
  for irq in $(awk -F: '/synaptics_tcm_hbp|oplus_tp|goodix_ts/{gsub(/ /,"",$1); print $1}' /proc/interrupts 2>/dev/null); do
    [ -e "/proc/irq/$irq/smp_affinity_list" ] && w "/proc/irq/$irq/smp_affinity_list" "1"
  done
  # Keep background disk writeback & IPA/rmnet packet workqueues off nohz_full C1 Prime (CPU 6-7).
  for wq in /sys/devices/virtual/workqueue/writeback/cpumask \
            /sys/devices/virtual/workqueue/ipa*/cpumask \
            /sys/devices/virtual/workqueue/rmnet_*/cpumask; do
    [ -e "$wq" ] && w "$wq" 3f
  done
}

tune_cg() {
  local dir="/dev/cpuctl/$1"
  [ -d "$dir" ] || return 0
  [ -w "$dir/cpu.uclamp.max" ] && echo "$2" > "$dir/cpu.uclamp.max" 2>/dev/null || true
  [ -w "$dir/cpu.shares" ] && echo "$3" > "$dir/cpu.shares" 2>/dev/null || true
}

# Leave /dev/cpuctl/background untouched.
apply_cpuctl() {
  w /dev/cpuctl/top-app/cpu.uclamp.latency_sensitive 1
  w /dev/cpuctl/display/cpu.uclamp.latency_sensitive 1
  w /dev/cpuctl/touch/cpu.uclamp.latency_sensitive 1
  w /dev/cpuctl/camera-daemon/cpu.uclamp.latency_sensitive 1
  tune_cg "l-background"          35 256
  tune_cg "restricted-background" 35 256
  tune_cg "dex2oat"               60 512
  tune_cg "log"                   30 256
}

apply_net() {
  if [ "$(cat /proc/sys/net/core/default_qdisc 2>/dev/null)" != "fq" ]; then
    w /proc/sys/net/core/default_qdisc fq
  fi
  w /proc/sys/net/ipv4/tcp_slow_start_after_idle 0
  w /proc/sys/net/ipv4/tcp_no_metrics_save 1
  # Keep passive ECN (2): active AccECN (3) adds 2x SYN timeout (~3s) on ECN-hostile cellular NATs.
  w /proc/sys/net/ipv4/tcp_ecn 2
  w /proc/sys/net/ipv4/tcp_fastopen 3
  w /proc/sys/net/ipv4/tcp_notsent_lowat 131072
  w /proc/sys/net/ipv4/udp_rmem_min 16384
  w /proc/sys/net/ipv4/udp_wmem_min 16384
  w /proc/sys/net/core/rmem_default 524288
  w /proc/sys/net/core/wmem_default 524288
  w /proc/sys/net/core/gro_normal_batch 16
  w /proc/sys/net/core/rps_sock_flow_entries 32768
  w /proc/sys/net/ipv4/tcp_limit_output_bytes 1048576
  for rq in /sys/class/net/wlan0/queues/rx-*; do
    [ -d "$rq" ] || continue
    w "$rq/rps_cpus" 3c
    w "$rq/rps_flow_cnt" 4096
  done
  for rq in /sys/class/net/rmnet_*/queues/rx-*; do
    [ -d "$rq" ] || continue
    [ -w "$rq/rps_flow_cnt" ] || continue
    case "$(cat "$rq/rps_cpus" 2>/dev/null)" in
      ""|0|00|00000000) continue ;;
    esac
    w "$rq/rps_flow_cnt" 4096
  done
}

apply_runtime() {
  for p in persist.sys.oplus.gservicesRestricted persist.sys.oplus.dns_proxyd; do
    [ "$(getprop "$p" 2>/dev/null)" != "0" ] && setprop "$p" 0 2>/dev/null || true
  done

  setprop debug.sf.oplus_display_trace.enable 0 2>/dev/null || true
  if [ "$(getprop persist.traced.enable)" = "0" ]; then
    stop traced_probes 2>/dev/null || true
    stop traced 2>/dev/null || true
  fi

  if command -v cmd >/dev/null 2>&1; then
    cmd device_config put runtime_native metrics.write-to-statsd false >/dev/null 2>&1 || true
    cmd device_config put runtime_native metrics.reporting-mods 0 >/dev/null 2>&1 || true
    cmd device_config put runtime_native metrics.reporting-mods-server 0 >/dev/null 2>&1 || true
    cmd device_config put runtime_native_boot disable_lock_profiling true >/dev/null 2>&1 || true
    cmd device_config put interaction_jank_monitor enabled false >/dev/null 2>&1 || true
    cmd device_config put activity_manager bg_current_drain_auto_restrict_abusive_apps_enabled true >/dev/null 2>&1 || true
  fi

  setprop persist.sys.oplus.bt.diagnose_tool_on false 2>/dev/null || true
  setprop persist.sys.midasd.enable 0 2>/dev/null || true
  setprop persist.vendor.tracing.hsuart.enabled 0 2>/dev/null || true
  setprop persist.sys.input.statistics.enable 0 2>/dev/null || true
  setprop persist.sys.input.tracker.enable 0 2>/dev/null || true
  setprop persist.sys.lmk.reportkills false 2>/dev/null || true
  setprop persist.sys.fflag.override.settings_enable_monitor_phantom_procs false 2>/dev/null || true
  setprop persist.sys.ostats_tpd.enable 0 2>/dev/null || true
  setprop persist.sys.ostats_tpd.start 0 2>/dev/null || true
  setprop persist.sys.oplus.bt.cache_hcilog_mode 0 2>/dev/null || true
  setprop persist.sys.oplus.bt.cache_hcilog_allow_all_devices 0 2>/dev/null || true
  setprop persist.sys.oplus.bt.switch_log.enable false 2>/dev/null || true
  setprop persist.bluetooth.btsnooplogmode disabled 2>/dev/null || true
  setprop persist.sys.oplus.textureview.monitor.enabled false 2>/dev/null || true
  setprop persist.sys.oplus.need_log 0 2>/dev/null || true

  # Silence noisy kernel driver debug/log masks on hot IPC, Wi-Fi 7, video, and PMIC paths.
  w /sys/module/qca_cld3_peach_v2/parameters/qdf_log_dump_at_kernel_enable N
  w /sys/module/rust_binder/parameters/debug_mask 0
  w /sys/module/msm_video/parameters/msm_fw_debug 0x0
  w /sys/module/msm_video/parameters/msm_vidc_debug 0x0
  w /sys/module/oplus_chg_v2/parameters/oplus_log_level 0
  w /sys/module/ufcs_class/parameters/ufcs_log_level 0
  w /sys/module/oplus_wireless_pen/parameters/wls_pen_log_level 0

  # Rescue M34 sb[4] selinux_inode_sb if noisy early-boot AVC churn auto-muted it (~67% live hit rate post-boot).
  if [ -r /proc/chaos_superblock ] && [ -x /data/adb/modules/chaos/bin/chaos ]; then
    up_s=$(awk '{print int($1)}' /proc/uptime 2>/dev/null)
    if [ "${up_s:-0}" -ge 45 ] && grep -q 'selinux_inode_sb.*state=muted' /proc/chaos_superblock 2>/dev/null; then
      /data/adb/modules/chaos/bin/chaos superblock enable selinux_inode_sb >/dev/null 2>&1 || true
    fi
  fi

  for tag in SDM SensorFeature UsageStatsService IntervalStats WindowManager WindowManagerShell \
             InsetsSourceProvider WM-GreedyScheduler ActivityTaskManager DeviceStatisticsService \
             libnfc_nci APM_AudioPolicyManager AudioFlinger AudioBoost AudioPolicyManagerExtImpl \
             AudioRecord AudioTrack GameAudioEffects PatchPanel Finsky MediaProvider \
             ContinuousTransitionController AccessibilityWindowManager; do
    setprop "log.tag.$tag" W 2>/dev/null || true
  done
}

snapshot() {
  local dbfs sde_en
  dbfs=$(sed -n 's/^[^ ]* \([^ ]*\) debugfs .*/\1/p' /proc/mounts | head -n 1)
  sde_en=$([ -n "$dbfs" ] && cat "$dbfs/dri/0/debug/enable" 2>/dev/null || echo "-")
  {
    echo "=== v2.4 $(date '+%F %T') mode=$MODE fails=$FAILS ==="
    echo "  thp=$(cat $THP/enabled 2>/dev/null) 16k=$(cat $THP/hugepages-16kB/enabled 2>/dev/null) 64k=$(cat $THP/hugepages-64kB/enabled 2>/dev/null) 2m=$(cat $THP/hugepages-2048kB/enabled 2>/dev/null)"
    echo "  mglru=$(cat /sys/kernel/mm/lru_gen/enabled 2>/dev/null) minfree=$(cat /proc/sys/vm/min_free_kbytes 2>/dev/null) wm=$(cat /proc/sys/vm/watermark_scale_factor 2>/dev/null) dirty=$(cat /proc/sys/vm/dirty_ratio 2>/dev/null)/$(cat /proc/sys/vm/dirty_background_ratio 2>/dev/null) memcomp_dedup=$(cat /sys/kernel/mm/memcomp/dedup_enable 2>/dev/null) markov=$(awk '/^enabled/{print $2}' /proc/markov_prefault 2>/dev/null)"
    echo "  gpu min_mhz=$(cat /sys/class/kgsl/kgsl-3d0/min_clock_mhz 2>/dev/null) clk=$(cat /sys/class/kgsl/kgsl-3d0/clock_mhz 2>/dev/null) idle=$(cat /sys/class/kgsl/kgsl-3d0/idle_timer 2>/dev/null) busmon_min=$(cat /sys/class/devfreq/kgsl-busmon/min_freq 2>/dev/null) sde_evtlog=$sde_en olk=$(cat /sys/module/oplus_locking_strategy/parameters/locking_enable 2>/dev/null)"
    echo "  qdisc=$(cat /proc/sys/net/core/default_qdisc 2>/dev/null) rps0=$(cat /sys/class/net/wlan0/queues/rx-0/rps_cpus 2>/dev/null) rfc0=$(cat /sys/class/net/wlan0/queues/rx-0/rps_flow_cnt 2>/dev/null) io_sched=$(cat /sys/block/sda/queue/scheduler 2>/dev/null | grep -oE '\[[^]]+\]') rq_aff=$(cat /sys/block/sd*/queue/rq_affinity 2>/dev/null | sort -u | tr '\n' ',') iostats=$(cat /sys/block/sd*/queue/iostats 2>/dev/null | sort -u | tr '\n' ',') lpm=$(cat /proc/oplus_lpm/oplus_irq_hook_on 2>/dev/null)/$(cat /proc/oplus_lpm/oplus_alarmtimer_hook_on 2>/dev/null)"
    echo "  uclamp top.ls=$(cat /dev/cpuctl/top-app/cpu.uclamp.latency_sensitive 2>/dev/null) disp.ls=$(cat /dev/cpuctl/display/cpu.uclamp.latency_sensitive 2>/dev/null) touch.ls=$(cat /dev/cpuctl/touch/cpu.uclamp.latency_sensitive 2>/dev/null) cam.ls=$(cat /dev/cpuctl/camera-daemon/cpu.uclamp.latency_sensitive 2>/dev/null) lbg=$(cat /dev/cpuctl/l-background/cpu.uclamp.max 2>/dev/null) log=$(cat /dev/cpuctl/log/cpu.uclamp.max 2>/dev/null) dex=$(cat /dev/cpuctl/dex2oat/cpu.uclamp.max 2>/dev/null)"
    echo "  rt isa=$(getprop dalvik.vm.isa.arm64.features) re=$(getprop debug.renderengine.backend) traced=$(getprop persist.traced.enable) ostats=$(getprop init.svc.ostats_tpd) bt_hci=$(getprop persist.sys.oplus.bt.cache_hcilog_mode)/$(getprop persist.bluetooth.btsnooplogmode) gms=$(getprop persist.sys.oplus.gservicesRestricted)/$(getprop persist.sys.oplus.dns_proxyd)"
  } >> "$LOG" 2>&1
}

trim_log
apply_overlays
apply_thp
apply_mm
apply_gpu
apply_sched
apply_cpuctl
apply_net
apply_runtime
snapshot

if [ "$MODE" = boot ]; then
  for d in 30 60 120 300; do
    ( sleep "$d"; apply_overlays; apply_thp; apply_mm; apply_gpu; apply_sched; apply_cpuctl; apply_net; apply_runtime
      echo "=== delayed +${d}s $(date '+%F %T') fails=$FAILS ===" ) >> "$LOG" 2>&1 &
  done
fi
