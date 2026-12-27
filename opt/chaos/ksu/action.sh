#!/system/bin/sh
# One-tap KSU Action: refresh runtime tunings + cycle safe profiles (auto -> performance -> powersave).
MODDIR=${0%/*}
BIN="$MODDIR/bin/chaos"
STATE_DIR="/data/adb/chaos"
PROF_FILE="$STATE_DIR/profile"

mkdir -p "$STATE_DIR"
rm -f "$STATE_DIR/boot_fail_cnt"

[ -x "$MODDIR/runtime.sh" ] && sh "$MODDIR/runtime.sh" --now
if [ -r /proc/cache_ext ] && [ -x "$MODDIR/bin/cache_extd" ] && ! pidof cache_extd >/dev/null 2>&1; then
  nohup "$MODDIR/bin/cache_extd" >> "$STATE_DIR/cache_extd.log" 2>&1 < /dev/null &
fi
if [ -x "$MODDIR/bin/io_prefetch" ] && ! pidof io_prefetch >/dev/null 2>&1; then
  mkdir -p "$STATE_DIR/io_profiles"
  nohup "$MODDIR/bin/io_prefetch" daemon --profile-dir "$STATE_DIR/io_profiles" --auto-learn >> "$STATE_DIR/io_prefetch.log" 2>&1 < /dev/null &
fi

CUR_STATE=$(cat /sys/kernel/sched_ext/state 2>/dev/null)
CUR_PROF="auto"
[ -r "$PROF_FILE" ] && CUR_PROF=$(cat "$PROF_FILE" 2>/dev/null | tr -d ' \r\n')

if [ "$CUR_STATE" != "enabled" ]; then
  NEXT="auto"
else
  case "$CUR_PROF" in
  auto)        NEXT="performance" ;;
  performance) NEXT="powersave" ;;
  *)           NEXT="auto" ;;
  esac
fi

echo "$NEXT" > "$PROF_FILE"
if [ "$CUR_STATE" = "enabled" ] && pidof chaos >/dev/null 2>&1; then
  "$BIN" profile "$NEXT"
else
  "$BIN" guard --daemon "$NEXT"
fi

echo "=== Chaos Suite v11.0 ==="
"$BIN" status | head -n 10
THP=/sys/kernel/mm/transparent_hugepage
echo "runtime: 16k=$(cat $THP/hugepages-16kB/enabled 2>/dev/null) 64k=$(cat $THP/hugepages-64kB/enabled 2>/dev/null) mglru=$(cat /sys/kernel/mm/lru_gen/enabled 2>/dev/null) io=$(cat /sys/block/sda/queue/scheduler 2>/dev/null | grep -oE '\[[^]]+\]')"
echo "daemons: chaos=$(pidof chaos 2>/dev/null || echo off) cache_extd=$(pidof cache_extd 2>/dev/null || echo off) io_prefetch=$(pidof io_prefetch 2>/dev/null || echo off)"
echo "xray   : $MODDIR/bin/chaos-xray snap 10"
