#!/system/bin/sh
# CounterPoint-style Oryon-1 (SM8750) PMU, mTHP, M35 Huge-Text & M36 bpf_fault diagnostic.
# Read-only on device; requires root + /system/bin/simpleperf.

set -u
echo "=== 1. Kernel & Memory Topology ==="
uname -a
grep -E "^(MemTotal|MemAvailable|Cached|AnonHugePages|FilePmdMapped):" /proc/meminfo
echo "--- buddyinfo (orders 0..10: 4KB .. 4MB) ---"
cat /proc/buddyinfo

echo "=== 2. mTHP Granularity & Compaction Health ==="
for sz in 16 64 2048; do
  d="/sys/kernel/mm/transparent_hugepage/hugepages-${sz}kB"
  [ -d "$d" ] || continue
  en=$(cat "$d/enabled" 2>/dev/null || echo "?")
  alloc=$(cat "$d/stats/anon_fault_alloc" 2>/dev/null || echo 0)
  fb=$(cat "$d/stats/anon_fault_fallback" 2>/dev/null || echo 0)
  spl=$(cat "$d/stats/split" 2>/dev/null || echo 0)
  echo "  ${sz}kB: enabled=$en alloc=$alloc fallback=$fb split=$spl"
done
grep -E "^(compact_stall|compact_fail|compact_success|thp_collapse_alloc|thp_collapse_alloc_failed|pgfault|pgmajfault) " /proc/vmstat

echo "=== 3. ART CMC GC userfaultfd & M36 bpf_fault ==="
echo "  uffd_gc_prop=$(getprop ro.dalvik.vm.enable_uffd_gc)"
echo "  active_uffd_fds=$(ls -l /proc/[0-9]*/fd/* 2>/dev/null | grep -c userfaultfd || true)"
if [ -r /proc/chaos_bpf_fault ]; then
  cat /proc/chaos_bpf_fault
else
  echo "  /proc/chaos_bpf_fault: not present (pre-M36 kernel)"
fi

echo "=== 4. M35 Huge-Text & M13 cache_ext ==="
[ -r /data/adb/chaos/m35_hugetext.status ] && echo "  m35: $(cat /data/adb/chaos/m35_hugetext.status)"
[ -r /data/adb/chaos/m13_cache_ext.status ] && echo "  m13: $(cat /data/adb/chaos/m13_cache_ext.status)"

echo "=== 5. Oryon-1 CounterPoint PMU (2s C0 0-5 vs C1 6-7) ==="
if [ -x /system/bin/simpleperf ]; then
  echo "--- C0 (Oryon-L, cpus 0-5) ---"
  /system/bin/simpleperf stat -a --cpu 0-5 \
    -e cpu-cycles,instructions,raw-l1i-tlb-refill,raw-itlb-walk,raw-l1d-tlb-refill,raw-dtlb-walk,raw-l2d-tlb-refill,raw-l2d-cache-refill \
    --duration 2 2>&1 | grep -E "cpu-cycles|instructions|raw-|Total test"
  echo "--- C1 (Oryon-M, cpus 6-7) ---"
  /system/bin/simpleperf stat -a --cpu 6-7 \
    -e cpu-cycles,instructions,raw-l1i-tlb-refill,raw-itlb-walk,raw-l1d-tlb-refill,raw-dtlb-walk,raw-l2d-tlb-refill,raw-l2d-cache-refill \
    --duration 2 2>&1 | grep -E "cpu-cycles|instructions|raw-|Total test"
else
  echo "  simpleperf not available"
fi
