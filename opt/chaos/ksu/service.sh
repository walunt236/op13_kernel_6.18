#!/system/bin/sh
# Unified zero-daemon boot launcher: runtime tuner + sched_ext one-shot attach with 2-fail bootloop guard.
MODDIR=${0%/*}
BIN="$MODDIR/bin/chaos"
STATE_DIR="/data/adb/chaos"
FAIL_FILE="$STATE_DIR/boot_fail_cnt"
PROF_FILE="$STATE_DIR/profile"
LOG_FILE="$STATE_DIR/boot.log"

mkdir -p "$STATE_DIR"
log() {
  echo "$(date '+%Y-%m-%d %H:%M:%S') [chaos-svc] $1" >> "$LOG_FILE"
}

[ -x "$MODDIR/runtime.sh" ] && sh "$MODDIR/runtime.sh" &

# Install M14 Hardware VRS Vulkan layer into Android debug layer path (strictly per-app opt-in).
if [ -f "$MODDIR/bin/libVkLayer_chaos_vrs.so" ]; then
  mkdir -p /data/local/debug/vulkan && chmod 755 /data/local/debug /data/local/debug/vulkan
  cp -f "$MODDIR/bin/libVkLayer_chaos_vrs.so" /data/local/debug/vulkan/libVkLayer_chaos_vrs.so
  chmod 755 /data/local/debug/vulkan/libVkLayer_chaos_vrs.so
  chcon u:object_r:shell_data_file:s0 /data/local/debug/vulkan/libVkLayer_chaos_vrs.so 2>/dev/null || true
fi

# Launch M13 Autonomous Memory & Compaction Engine (cache_extd) if kernel supports /proc/cache_ext.
if [ -r /proc/cache_ext ] && [ -x "$MODDIR/bin/cache_extd" ] && ! pidof cache_extd >/dev/null 2>&1; then
  nohup "$MODDIR/bin/cache_extd" >> "$STATE_DIR/cache_extd.log" 2>&1 < /dev/null &
fi

[ -x "$BIN" ] || { log "ERROR: $BIN missing"; exit 1; }
[ -r /sys/kernel/sched_ext/state ] || { log "ERROR: sched_ext unavailable"; exit 1; }

i=0
while [ "$(getprop sys.boot_completed)" != "1" ] && [ "$i" -lt 120 ]; do
  sleep 1
  i=$((i + 1))
done
sleep 10

FAILS=0
if [ -r "$FAIL_FILE" ]; then
  FAILS=$(cat "$FAIL_FILE" 2>/dev/null | tr -dc '0-9')
  FAILS=${FAILS:-0}
fi
if [ "$FAILS" -ge 2 ]; then
  log "SAFE_MODE: boot_fail_cnt=$FAILS >= 2; staying on stock scheduler (delete $FAIL_FILE to re-enable)"
  exit 0
fi

echo $((FAILS + 1)) > "$FAIL_FILE"
sync

PROFILE="auto"
if [ -r "$PROF_FILE" ]; then
  P=$(cat "$PROF_FILE" 2>/dev/null | tr -d ' \r\n')
  case "$P" in
  auto|balanced|performance|powersave) PROFILE="$P" ;;
  disabled|off)
    rm -f "$FAIL_FILE"
    log "DISABLED by profile=$P; staying on stock scheduler"
    exit 0
    ;;
  esac
fi

log "Starting chaos v11.0 guard+MPC daemon ($PROFILE, attempt $((FAILS + 1)))"
"$BIN" guard --daemon "$PROFILE" >> "$LOG_FILE" 2>&1 || {
  log "ERROR: chaos guard failed"
  exit 1
}

sleep 30
SCX_STATE=$(cat /sys/kernel/sched_ext/state 2>/dev/null)
SCX_REJ=$(cat /sys/kernel/sched_ext/nr_rejected 2>/dev/null)
if [ "$SCX_STATE" = "enabled" ] && [ "$SCX_REJ" = "0" ]; then
  rm -f "$FAIL_FILE"
  log "OK: healthy (state=$SCX_STATE nr_rejected=$SCX_REJ profile=$PROFILE)"
else
  log "WARN: unhealthy (state=$SCX_STATE nr_rejected=$SCX_REJ); stopping & restoring stock governor"
  "$BIN" stop >> "$LOG_FILE" 2>&1 || true
fi
