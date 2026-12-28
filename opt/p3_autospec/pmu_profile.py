#!/usr/bin/env python3
"""P3 Step 1: PMU & Profile Collector + Live M19 v3.1 Map Steering.

Supports two verified non-ETM profile sources:
  1. --mode live:
     Uses 8-core Oryon PMU counters via `simpleperf stat` + `simpleperf record`
     (strictly CPU cycles / L1i / iTLB / branch-misses — NEVER cs-etm/SPE),
     reads /sys/kernel/debug/kprobes/list for dynamic kprobe exclusion, and
     parses /proc/chaos_synth_maps for live hit-rate telemetry & optional
     per-map steering (--apply-steering).
  2. --mode profdata:
     Parses LLVM 22 B1+CS-PGO vmlinux.profdata via `llvm-profdata show`.

Outputs canonical JSON profile for ir_specialize.py.
"""
from __future__ import annotations

import argparse
import json
import pathlib
import re
import subprocess
import sys
import time
from typing import Dict, List, Optional

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from allowlist import (
    BUILTIN_HOT_MAP,
    assert_pmu_events_safe,
    is_symbol_allowlisted,
    load_kprobe_blocklist,
    load_pgo_dropped_modules,
    normalize_profdata_symbol,
)

PMU_STAT_EVENTS = (
    "cpu-cycles:k",
    "instructions:k",
    "raw-l1i-cache-refill:k",
    "raw-l1i-tlb-refill:k",
    "branch-misses:k",
)
PMU_RECORD_EVENT = "cpu-cycles:k"


def _adb_detect_serial(explicit: Optional[str]) -> str:
    if explicit:
        return explicit
    out = subprocess.check_output(["adb", "devices"], text=True, stderr=subprocess.STDOUT)
    for line in out.splitlines()[1:]:
        parts = line.split()
        if len(parts) >= 2 and parts[1] == "device":
            return parts[0]
    raise RuntimeError("No online ADB device detected")


def _adb_su(serial: str, script: str, timeout: int = 45) -> str:
    proc = subprocess.run(
        ["adb", "-s", serial, "shell", "tr -d '\\r' | su -c sh"],
        input=script,
        text=True,
        capture_output=True,
        timeout=timeout,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"adb shell failed (rc={proc.returncode}): {proc.stderr.strip()}")
    return proc.stdout


def parse_simpleperf_stat(text: str) -> Dict[str, float]:
    counts: Dict[str, float] = {}
    for line in text.splitlines():
        m = re.match(r"^\s*([0-9,]+)\s+([a-zA-Z0-9_:-]+)\b", line)
        if m:
            val = float(m.group(1).replace(",", ""))
            counts[m.group(2)] = val
    insns = counts.get("instructions:k", 0.0)
    cycles = counts.get("cpu-cycles:k", 0.0)
    metrics: Dict[str, float] = dict(counts)
    if insns > 0:
        metrics["kernel_cpi"] = round(cycles / insns, 4)
        if "raw-l1i-cache-refill:k" in counts:
            metrics["l1i_mpki"] = round(counts["raw-l1i-cache-refill:k"] * 1000.0 / insns, 4)
        if "raw-l1i-tlb-refill:k" in counts:
            metrics["itlb_mpki"] = round(counts["raw-l1i-tlb-refill:k"] * 1000.0 / insns, 4)
        if "branch-misses:k" in counts:
            metrics["branch_miss_mpki"] = round(counts["branch-misses:k"] * 1000.0 / insns, 4)
    return metrics


def parse_chaos_synth_maps(text: str) -> List[Dict[str, object]]:
    maps: List[Dict[str, object]] = []
    for line in text.splitlines():
        if not line.startswith("map["):
            continue
        m = re.match(
            r"^map\[(\d+)\]\s+(\S+)\s+kind=(\S+).*?entries=(\d+).*?hits=(\d+)\s+fallbacks=(\d+)",
            line,
        )
        if not m:
            continue
        hits = int(m.group(5))
        fb = int(m.group(6))
        tot = hits + fb
        hit_pct = round((hits * 100.0 / tot), 2) if tot > 0 else 100.0
        maps.append({
            "slot": int(m.group(1)),
            "name": m.group(2),
            "kind": m.group(3),
            "entries": int(m.group(4)),
            "hits": hits,
            "fallbacks": fb,
            "hit_pct": hit_pct,
        })
    return maps


def recommend_map_steering(
    maps: List[Dict[str, object]],
    min_samples: int = 5000,
    damp_threshold_pct: float = 5.0,
    rebalance_threshold_pct: float = 40.0,
) -> List[str]:
    """Generate /proc/chaos_synth_maps steering commands from live hit rates."""
    cmds: List[str] = []
    need_rebalance = False
    for entry in maps:
        tot = int(entry["hits"]) + int(entry["fallbacks"])
        if tot < min_samples:
            continue
        pct = float(entry["hit_pct"])
        if pct < damp_threshold_pct:
            cmds.append(f"disable {entry['name']}")
        elif pct < rebalance_threshold_pct:
            need_rebalance = True
    if need_rebalance:
        cmds.append("rebalance")
    return cmds


def collect_live(
    serial: Optional[str],
    duration: int,
    apply_steering: bool,
    repo_root: pathlib.Path,
) -> Dict[str, object]:
    assert_pmu_events_safe(list(PMU_STAT_EVENTS) + [PMU_RECORD_EVENT])
    dev = _adb_detect_serial(serial)
    ev_csv = ",".join(PMU_STAT_EVENTS)
    script = f"""
echo "===KPROBES==="
cat /sys/kernel/debug/kprobes/list 2>/dev/null || true
echo "===MAPS==="
cat /proc/chaos_synth_maps 2>/dev/null || true
echo "===STAT==="
simpleperf stat -a --duration {duration} -e {ev_csv} 2>&1 || true
echo "===RECORD==="
simpleperf record -a --duration {duration} -e {PMU_RECORD_EVENT} -f 4000 -o /data/local/tmp/p3_pmu.data >/dev/null 2>&1 || true
simpleperf report -i /data/local/tmp/p3_pmu.data --sort symbol -n --percent-limit 0.1 2>&1 | head -n 120 || true
rm -f /data/local/tmp/p3_pmu.data
"""
    raw = _adb_su(dev, script, timeout=max(45, duration * 4 + 20))
    sections = {}
    cur = None
    for line in raw.splitlines():
        if line.startswith("===") and line.endswith("==="):
            cur = line.strip("=")
            sections[cur] = []
        elif cur is not None:
            sections[cur].append(line)

    kprobes_text = "\n".join(sections.get("KPROBES", []))
    maps_text = "\n".join(sections.get("MAPS", []))
    stat_text = "\n".join(sections.get("STAT", []))
    rec_text = "\n".join(sections.get("RECORD", []))

    live_kprobes = load_kprobe_blocklist(kprobes_text)
    pmu_metrics = parse_simpleperf_stat(stat_text)
    live_maps = parse_chaos_synth_maps(maps_text)
    steering = recommend_map_steering(live_maps)

    applied_steering: List[str] = []
    if apply_steering and steering:
        steer_script = "\n".join(f"echo '{c}' > /proc/chaos_synth_maps" for c in steering)
        _adb_su(dev, steer_script, timeout=15)
        applied_steering = list(steering)

    selected: List[Dict[str, object]] = []
    rejected: List[Dict[str, object]] = []
    for line in rec_text.splitlines():
        # simpleperf report: " 3.45%   1234   foo_symbol"
        m = re.match(r"^\s*([0-9.]+)%\s+(\d+)\s+(\S+)", line)
        if not m:
            continue
        pct = float(m.group(1))
        samples = int(m.group(2))
        sym = m.group(3)
        ok, reason = is_symbol_allowlisted(sym, live_kprobes=live_kprobes)
        if ok:
            selected.append({
                "symbol": sym,
                "weight": samples,
                "pct": pct,
                "obj_rel": BUILTIN_HOT_MAP[sym],
                "source": "live_pmu",
            })
        else:
            rejected.append({"symbol": sym, "weight": samples, "reason": reason})

    return {
        "schema": "op13-p3-profile-v1",
        "mode": "live",
        "device": dev,
        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "pmu_events": list(PMU_STAT_EVENTS),
        "pmu_metrics": pmu_metrics,
        "live_kprobe_count": len(live_kprobes),
        "dropped_vendor_mods": sorted(load_pgo_dropped_modules(repo_root)),
        "live_synth_maps": live_maps,
        "recommended_steering": steering,
        "applied_steering": applied_steering,
        "selected_hot_functions": selected,
        "rejected_sample_count": len(rejected),
        "rejected_top10": rejected[:10],
    }


def collect_profdata(
    profdata_path: pathlib.Path,
    llvm_profdata: str,
    topn: int,
    repo_root: pathlib.Path,
) -> Dict[str, object]:
    if not profdata_path.is_file():
        raise FileNotFoundError(f"profdata not found: {profdata_path}")
    out = subprocess.check_output(
        [llvm_profdata, "show", f"--topn={topn}", str(profdata_path)],
        text=True,
        stderr=subprocess.STDOUT,
    )
    selected: List[Dict[str, object]] = []
    rejected: List[Dict[str, object]] = []
    seen = set()
    total_funcs = 0
    total_count = 0

    for line in out.splitlines():
        if line.startswith("Total functions:"):
            total_funcs = int(line.split(":")[1].strip())
        elif line.startswith("Total count:"):
            total_count = int(line.split(":")[1].strip())
        m = re.match(r"^\s+(.+),\s+max count\s*=\s*(\d+)\s*$", line)
        if not m:
            continue
        raw_sym = m.group(1).strip()
        cnt = int(m.group(2))
        sym, obj_guess = normalize_profdata_symbol(raw_sym)
        if sym in seen:
            continue
        seen.add(sym)
        ok, reason = is_symbol_allowlisted(sym)
        if ok:
            selected.append({
                "symbol": sym,
                "weight": cnt,
                "obj_rel": BUILTIN_HOT_MAP.get(sym) or obj_guess,
                "source": "b1_cs_pgo_profdata",
            })
        else:
            rejected.append({"symbol": sym, "weight": cnt, "reason": reason})

    return {
        "schema": "op13-p3-profile-v1",
        "mode": "profdata",
        "profdata_path": str(profdata_path),
        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "total_profiled_functions": total_funcs,
        "total_block_count": total_count,
        "dropped_vendor_mods": sorted(load_pgo_dropped_modules(repo_root)),
        "selected_hot_functions": selected,
        "rejected_sample_count": len(rejected),
        "rejected_top15": rejected[:15],
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="P3 PMU/PGO hot-function collector")
    ap.add_argument("--mode", choices=("live", "profdata"), required=True)
    ap.add_argument("--serial", default=None, help="ADB device serial (live mode)")
    ap.add_argument("--duration", type=int, default=8, help="PMU sample seconds (live mode)")
    ap.add_argument("--apply-steering", action="store_true", help="Write steering to /proc/chaos_synth_maps")
    ap.add_argument("--profdata", default="/home/lily/k618/pgo/vmlinux.profdata")
    ap.add_argument("--llvm-profdata", default="/usr/lib/llvm-22/bin/llvm-profdata")
    ap.add_argument("--topn", type=int, default=200)
    ap.add_argument("--out", required=True, help="Output JSON profile path")
    args = ap.parse_args()

    repo_root = pathlib.Path(__file__).resolve().parent.parent.parent
    if args.mode == "live":
        data = collect_live(args.serial, args.duration, args.apply_steering, repo_root)
    else:
        data = collect_profdata(pathlib.Path(args.profdata), args.llvm_profdata, args.topn, repo_root)

    out_p = pathlib.Path(args.out)
    out_p.parent.mkdir(parents=True, exist_ok=True)
    out_p.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8", newline="\n")
    print(
        f"[p3_pmu] mode={args.mode} selected={len(data['selected_hot_functions'])} "
        f"rejected={data['rejected_sample_count']} -> {out_p}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
