#!/usr/bin/env bash
# Turnkey on-device kernel PGO / CS-PGO profile collector & verifier for OnePlus 13 (6.18).
# Exercises all hot kernel subsystems (M19 chaos_synth/maps, ufs_bbr, cpufreq_chaos,
# cache_ext, memcomp, sched_ext, chaos_causal/soc, SELinux AVC/sidtab, net/binder)
# on a device running a pgo=gen or pgo=csgen kernel, pulls /proc/pgo_profraw,
# merges into LLVM-22 .profdata, and verifies symbol coverage against vmlinux.
#
# Usage:
#   bash opt/pgo_collect.sh [--base /home/dev/k618/pgo/vmlinux-b1.profdata] \
#                           [--out  /home/dev/k618/pgo/vmlinux.profdata] \
#                           [--dur  60] [--no-reset] [--keep-jit]
set -euo pipefail

ADB="${ADB:-adb}"
BASE_PROF=""
OUT_PROF="/home/lily/k618/pgo/vmlinux-fresh.profdata"
[ -d /home/dev/k618/pgo ] && OUT_PROF="/home/dev/k618/pgo/vmlinux-fresh.profdata"
DUR=60
DO_RESET=1
PAUSE_JIT=1
PROFDATA="${PROFDATA:-/usr/lib/llvm-22/bin/llvm-profdata}"
LLVM_NM="${LLVM_NM:-/usr/lib/llvm-22/bin/llvm-nm}"
VMLINUX="${VMLINUX:-/home/lily/k618/actions-runner-618/_work/op13_kernel_6.18/op13_kernel_6.18/out/gki/vmlinux.unstripped}"

while [ $# -gt 0 ]; do
  case "$1" in
    --base) BASE_PROF="$2"; shift 2 ;;
    --out) OUT_PROF="$2"; shift 2 ;;
    --dur) DUR="$2"; shift 2 ;;
    --no-reset) DO_RESET=0; shift ;;
    --keep-jit) PAUSE_JIT=0; shift ;;
    -h|--help)
      sed -n '2,12p' "$0"
      exit 0
      ;;
    *) echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

[ -x "$PROFDATA" ] || { echo "ERROR: llvm-profdata not found at $PROFDATA" >&2; exit 1; }

adb_su() { "$ADB" shell "su -c '$1'" < /dev/null; }

echo "[pgo_collect] Checking device /proc/pgo_profraw..."
if ! adb_su '[ -r /proc/pgo_profraw ]'; then
  echo "ERROR: /proc/pgo_profraw not found on device. Flash a pgo=gen or pgo=csgen kernel first." >&2
  exit 1
fi

if [ "$PAUSE_JIT" -eq 1 ]; then
  echo "[pgo_collect] Pausing in-kernel Trace-JIT/Synth during PGO capture (use --keep-jit to override)..."
  adb_su 'for f in /proc/chaos_superblock /proc/chaos_synth /proc/chaos_synth_maps; do [ -w "$f" ] && echo 0 > "$f"; done'
  trap 'adb_su "for f in /proc/chaos_superblock /proc/chaos_synth /proc/chaos_synth_maps; do [ -w \"\$f\" ] && echo 1 > \"\$f\"; done" >/dev/null 2>&1 || true' EXIT
fi

if [ "$DO_RESET" -eq 1 ] && adb_su '[ -w /proc/pgo_reset ]'; then
  echo "[pgo_collect] Resetting PGO counters via /proc/pgo_reset..."
  adb_su 'echo 1 > /proc/pgo_reset'
fi

echo "[pgo_collect] Running ${DUR}s multi-subsystem kernel training workload on device..."
"$ADB" shell su <<EOF
set -u
END=\$(( \$(date +%s) + ${DUR} ))
TMP=/data/local/tmp/_pgo_train
rm -rf "\$TMP" && mkdir -p "\$TMP"
trap 'rm -rf "\$TMP"' EXIT

# 1. Background I/O + cache_ext + ufs_bbr churn (seq + sync 4K/64K R/W)
(
  while [ \$(date +%s) -lt \$END ]; do
    dd if=/dev/urandom of="\$TMP/seq.bin" bs=65536 count=256 conv=fsync 2>/dev/null || true
    dd if="\$TMP/seq.bin" of=/dev/null bs=4096 2>/dev/null || true
    dd if=/dev/zero of="\$TMP/sync4k.bin" bs=4096 count=512 oflag=dsync 2>/dev/null || true
    rm -f "\$TMP/seq.bin" "\$TMP/sync4k.bin"
  done
) &
P_IO=\$!

# 2. Background SELinux AVC/sidtab + memcg + VFS/dcache + M19 lookups
(
  while [ \$(date +%s) -lt \$END ]; do
    ls -laZ /system/bin /system/lib64 /data/adb/modules >/dev/null 2>&1 || true
    cat /proc/chaos_synth /proc/chaos_synth_maps /proc/meminfo /proc/vmstat /proc/stat >/dev/null 2>&1 || true
    for i in 1 2 3 4 5 6 7 8; do
      stat /system/lib64/libc.so /system/bin/sh /proc/self/status >/dev/null 2>&1 || true
    done
  done
) &
P_VFS=\$!

# 3. Background binder + sched_ext + cpufreq_chaos + causal IPC bursts
(
  while [ \$(date +%s) -lt \$END ]; do
    service list >/dev/null 2>&1 || true
    pm list packages -3 >/dev/null 2>&1 || true
    dumpsys SurfaceFlinger --latency >/dev/null 2>&1 || true
    ip -s link show >/dev/null 2>&1 || true
    ss -tan >/dev/null 2>&1 || true
    sleep 0.2
  done
) &
P_IPC=\$!

# 4. Foreground multi-core CPU burst + sleep cycling (cpufreq_chaos + sched_ext + futex)
while [ \$(date +%s) -lt \$END ]; do
  for c in 0 1 2 3; do
    ( i=0; while [ \$i -lt 4000 ]; do i=\$((i + 1)); done ) &
  done
  wait 2>/dev/null || true
  sleep 0.1
done

wait "\$P_IO" "\$P_VFS" "\$P_IPC" 2>/dev/null || true
echo "[pgo_collect] Workload finished; snapshotting /proc/pgo_profraw..."
cp /proc/pgo_profraw /data/local/tmp/vmlinux.profraw
chmod 0644 /data/local/tmp/vmlinux.profraw
ls -lh /data/local/tmp/vmlinux.profraw
EOF

OUT_DIR=$(dirname "$OUT_PROF")
mkdir -p "$OUT_DIR"
RAW_LOCAL="${OUT_PROF%.profdata}.profraw"
echo "[pgo_collect] Pulling /data/local/tmp/vmlinux.profraw -> $RAW_LOCAL"
"$ADB" pull /data/local/tmp/vmlinux.profraw "$RAW_LOCAL"
adb_su 'rm -f /data/local/tmp/vmlinux.profraw'

if [ -n "$BASE_PROF" ]; then
  echo "[pgo_collect] Merging CS-PGO ($BASE_PROF + $RAW_LOCAL) -> $OUT_PROF"
  "$PROFDATA" merge -output="$OUT_PROF" "$BASE_PROF" "$RAW_LOCAL"
else
  echo "[pgo_collect] Merging IR-PGO ($RAW_LOCAL) -> $OUT_PROF"
  "$PROFDATA" merge -output="$OUT_PROF" "$RAW_LOCAL"
fi

echo "[pgo_collect] Profile summary:"
"$PROFDATA" show --detailed-summary "$OUT_PROF" | head -n 12
"$PROFDATA" show --showcs "$OUT_PROF" | head -n 5 || true

if [ -r "$VMLINUX" ] && [ -x "$LLVM_NM" ]; then
  echo "[pgo_collect] Custom subsystem coverage vs $VMLINUX:"
  python3 - "$LLVM_NM" "$PROFDATA" "$VMLINUX" "$OUT_PROF" <<'PY'
import re, subprocess, sys
nm_bin, prof_bin, vmlinux, prof = sys.argv[1:5]
nm = subprocess.check_output([nm_bin, "--defined-only", vmlinux], text=True)
ps = subprocess.check_output([prof_bin, "show", "--all-functions", prof], text=True)
prof_syms = {m.group(1) for l in ps.splitlines() if (m := re.match(r"^\s+(?:[^:;]+;)?([A-Za-z0-9_.]+):$", l))}
funcs = [p[2] for l in nm.splitlines() if len(p := l.split()) >= 3 and p[1] in ("t", "T")]
for name, pat in [
    ("chaos_synth (M19 v2.2)", r"^(?:chaos_synth|cs_|avc_synth_)"),
    ("chaos_synth_map (M19 v3.1)", r"^(?:chaos_synth_map|csm_|sidtab_synth|memcg_synth)"),
    ("chaos_superblock (M34 v4.0)", r"^(?:vma_sb_|dc_sb_|se_sb_|seg_sb_|fh_sb_|mnt_sb_|selinux_inode_sb_|selinux_getattr_sb_)"),
    ("ufs_bbr (0042)", r"^(?:ufs_bbr|ub_)"),
    ("cpufreq_chaos (0025)", r"^(?:chaos_get_next_freq|chaos_update_|chaos_should_commit|chaos_limits|chaos_start|chaos_eval_)"),
    ("cache_ext (0040)", r"^(?:cache_ext_)"),
    ("chaos_causal / soc", r"^(?:chaos_causal|chaos_soc)"),
    ("sched_ext (scx)", r"^(?:scx_)"),
    ("memcomp (mc16/memcomp)", r"^(?:memcomp_|mc16_)"),
]:
    rx = re.compile(pat)
    m = [f for f in funcs if rx.search(f)]
    h = [f for f in m if f in prof_syms]
    pct = 100.0 * len(h) / len(m) if m else 0.0
    print(f"  {name:<30s}: {len(h):3d}/{len(m):3d} ({pct:5.1f}%)")
PY
fi
echo "[pgo_collect] DONE: $OUT_PROF"
