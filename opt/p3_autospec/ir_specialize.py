#!/usr/bin/env python3
"""P3 Step 2: DWARF5-Stripped LLVM 22 IR Extractor & Oryon-1 Auto-Specializer.

Reads compiled LLVM bitcode `.o` files from a kernel out/gki directory
(strictly READ-ONLY!), extracts allowlisted hot built-in kernel functions,
strips DWARF5 debug metadata (preventing 43.6 GB SplitModule OOM and shrinking
IR size 10-30x), runs real LLVM 22 Oryon-1 specialization passes + llc codegen,
verifies ARM64 instruction metrics, and writes a compact off-boot.img IR
archive + LTO hot-symbol manifest (--lto-partitions=1 enforced).
"""
from __future__ import annotations

import argparse
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
from typing import Dict, List, Tuple

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from allowlist import (
    DEVICE_IR_DIR,
    MAX_IR_ARCHIVE_BYTES,
    assert_lto_partitions_safe,
    is_symbol_allowlisted,
)

ORYON_LLC_FLAGS = [
    "-mtriple=aarch64-linux-gnu",
    "-mcpu=oryon-1",
    "-mattr=-spe",
    "-relocation-model=static",
    "-code-model=small",
    "-O3",
    "-enable-misched=true",
    "-misched-postra=true",
    "-aarch64-enable-global-merge=false",
    "-filetype=obj",
]

BASE_LLC_FLAGS = [
    "-mtriple=aarch64-linux-gnu",
    "-mcpu=generic",
    "-mattr=-spe",
    "-relocation-model=static",
    "-code-model=small",
    "-O2",
    "-filetype=obj",
]


def _tool(llvm_bin: pathlib.Path, name: str) -> str:
    p = llvm_bin / name
    if p.is_file():
        return str(p)
    found = shutil.which(name)
    if not found:
        raise FileNotFoundError(f"Required LLVM tool not found: {name}")
    return found


def analyze_arm64_obj(objdump: str, obj_path: pathlib.Path, func: str) -> Dict[str, int]:
    """Disassemble ARM64 object and count total insns, branches, mem ops, spills."""
    out = subprocess.check_output(
        [objdump, "-d", f"--disassemble-symbols={func}", str(obj_path)],
        text=True,
        stderr=subprocess.STDOUT,
    )
    total = 0
    branches = 0
    mem_ops = 0
    sp_mem = 0
    for line in out.splitlines():
        m = re.match(r"^\s*[0-9a-f]+:\s+[0-9a-f]{8}\s+([a-z0-9_.]+)\s*(.*)$", line)
        if not m:
            continue
        op = m.group(1)
        ops = m.group(2)
        total += 1
        if op == "b" or op.startswith(("b.", "cb", "tb", "bl", "br")):
            branches += 1
        if op.startswith(("ldr", "str", "ldp", "stp", "ldar", "ldapr", "stlr")):
            mem_ops += 1
            if "[sp" in ops:
                sp_mem += 1
    return {
        "insns": total,
        "branches": branches,
        "mem_ops": mem_ops,
        "stack_ops": sp_mem,
    }


def specialize_function(
    sym: str,
    bc_obj: pathlib.Path,
    out_dir: pathlib.Path,
    llvm_bin: pathlib.Path,
) -> Tuple[bool, Dict[str, object]]:
    opt_bin = _tool(llvm_bin, "opt")
    extract_bin = _tool(llvm_bin, "llvm-extract")
    llc_bin = _tool(llvm_bin, "llc")
    objdump_bin = _tool(llvm_bin, "llvm-objdump")

    raw_size = bc_obj.stat().st_size
    ir_out = out_dir / "ir" / f"{sym}.bc"
    ir_out.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="p3_ir_") as tmp:
        tmp_p = pathlib.Path(tmp)
        stripped_tu = tmp_p / "tu_nodbg.bc"
        extracted = tmp_p / "fn.bc"
        base_obj = tmp_p / "base.o"
        spec_obj = tmp_p / "spec.o"

        # 1. Strip DWARF5 metadata from TU bitcode (2e68634 / 13bb59f red line)
        subprocess.run(
            [opt_bin, "--strip-debug", str(bc_obj), "-o", str(stripped_tu)],
            check=True,
            capture_output=True,
        )
        stripped_tu_size = stripped_tu.stat().st_size

        # 2. Extract target hot function into isolated IR module
        res = subprocess.run(
            [extract_bin, f"--func={sym}", str(stripped_tu), "-o", str(extracted)],
            capture_output=True,
            text=True,
        )
        if res.returncode != 0:
            return False, {"symbol": sym, "error": res.stderr.strip() or "extract_failed"}

        # 3. Specialize IR for Oryon-1 (extra CFG/GVN/jump-threading/unroll)
        subprocess.run(
            [
                opt_bin,
                "-mcpu=oryon-1",
                "-passes=default<O3>,instcombine,gvn,jump-threading,simplifycfg",
                str(extracted),
                "-o",
                str(ir_out),
            ],
            check=True,
            capture_output=True,
        )

        # 4. Lower baseline vs Oryon-1 specialized native ARM64 objects
        subprocess.run(
            [llc_bin, *BASE_LLC_FLAGS, str(extracted), "-o", str(base_obj)],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            [llc_bin, *ORYON_LLC_FLAGS, str(ir_out), "-o", str(spec_obj)],
            check=True,
            capture_output=True,
        )

        base_m = analyze_arm64_obj(objdump_bin, base_obj, sym)
        spec_m = analyze_arm64_obj(objdump_bin, spec_obj, sym)

        return True, {
            "symbol": sym,
            "source_obj": str(bc_obj),
            "tu_raw_bytes": raw_size,
            "tu_stripped_bytes": stripped_tu_size,
            "dwarf_strip_ratio": round(raw_size / max(1, stripped_tu_size), 2),
            "fn_ir_bytes": ir_out.stat().st_size,
            "ir_file": f"ir/{sym}.bc",
            "baseline_arm64": base_m,
            "oryon1_specialized_arm64": spec_m,
            "insn_delta": spec_m["insns"] - base_m["insns"],
            "branch_delta": spec_m["branches"] - base_m["branches"],
            "stack_op_delta": spec_m["stack_ops"] - base_m["stack_ops"],
        }


def main() -> int:
    ap = argparse.ArgumentParser(description="P3 LLVM 22 DWARF5-stripped IR specializer")
    ap.add_argument("--profile", required=True, help="Input JSON from pmu_profile.py")
    ap.add_argument("--gki-out", required=True, help="Read-only kernel out/gki dir with bitcode .o")
    ap.add_argument("--out-dir", required=True, help="Output dir for stripped IR archive & manifest")
    ap.add_argument("--llvm-bin", default="/usr/lib/llvm-22/bin")
    ap.add_argument("--limit", type=int, default=12, help="Max hot functions to specialize")
    ap.add_argument("--lto-partitions", type=int, default=1)
    args = ap.parse_args()

    # Enforce 2e68634/13bb59f Full-LTO partition red line
    assert_lto_partitions_safe(args.lto_partitions)

    profile = json.loads(pathlib.Path(args.profile).read_text(encoding="utf-8"))
    gki_out = pathlib.Path(args.gki_out)
    out_dir = pathlib.Path(args.out_dir)
    llvm_bin = pathlib.Path(args.llvm_bin)

    out_dir.mkdir(parents=True, exist_ok=True)
    ir_dir = out_dir / "ir"
    if ir_dir.exists():
        shutil.rmtree(ir_dir)
    ir_dir.mkdir(parents=True, exist_ok=True)

    results: List[Dict[str, object]] = []
    skipped: List[Dict[str, object]] = []
    total_ir_bytes = 0

    for item in profile.get("selected_hot_functions", []):
        if len(results) >= args.limit:
            break
        sym = str(item["symbol"])
        ok, reason = is_symbol_allowlisted(sym)
        if not ok:
            skipped.append({"symbol": sym, "reason": reason})
            continue
        obj_rel = item.get("obj_rel")
        if not obj_rel:
            skipped.append({"symbol": sym, "reason": "no_obj_mapping"})
            continue
        bc_obj = gki_out / obj_rel
        if not bc_obj.is_file():
            skipped.append({"symbol": sym, "reason": f"missing_obj:{obj_rel}"})
            continue

        # Verify file is actually LLVM IR bitcode (magic 'BC\xc0\xde')
        if bc_obj.read_bytes()[:4] != b"BC\xc0\xde":
            skipped.append({"symbol": sym, "reason": "not_llvm_bitcode"})
            continue

        ok_sp, info = specialize_function(sym, bc_obj, out_dir, llvm_bin)
        if ok_sp:
            info["profile_weight"] = item.get("weight", 0)
            results.append(info)
            total_ir_bytes += int(info["fn_ir_bytes"])
        else:
            skipped.append(info)

    if total_ir_bytes > MAX_IR_ARCHIVE_BYTES:
        raise RuntimeError(
            f"P3 red-line violation: stripped IR archive {total_ir_bytes} B > {MAX_IR_ARCHIVE_BYTES} B"
        )

    # Emit LTO hot-symbol order / specialization hints (100% compatible with --lto-partitions=1)
    hints_path = out_dir / "p3_lto_hints.txt"
    hints_lines = [
        "# Auto-generated by opt/p3_autospec/ir_specialize.py",
        "# Safe built-in hot functions (0 kprobe targets, DWARF5 stripped, --lto-partitions=1)",
    ]
    for r in results:
        hints_lines.append(str(r["symbol"]))
    hints_path.write_text("\n".join(hints_lines) + "\n", encoding="utf-8", newline="\n")

    manifest = {
        "schema": "op13-p3-ir-manifest-v1",
        "lto_partitions": args.lto_partitions,
        "dwarf5_stripped": True,
        "boot_img_bytes_added": 0,
        "device_storage_dir": DEVICE_IR_DIR,
        "archive_ir_bytes": total_ir_bytes,
        "archive_budget_bytes": MAX_IR_ARCHIVE_BYTES,
        "specialized_count": len(results),
        "skipped_count": len(skipped),
        "functions": results,
        "skipped": skipped,
    }
    manifest_path = out_dir / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n")

    print(
        f"[p3_ir] specialized={len(results)} skipped={len(skipped)} "
        f"archive={total_ir_bytes} B (< {MAX_IR_ARCHIVE_BYTES} B, 0 B in boot.img) -> {manifest_path}"
    )
    for r in results:
        b = r["baseline_arm64"]
        s = r["oryon1_specialized_arm64"]
        print(
            f"  {r['symbol']:32s} ir={r['fn_ir_bytes']:6d}B "
            f"(DWARF strip {r['dwarf_strip_ratio']:4.1f}x) "
            f"insns:{b['insns']:3d}->{s['insns']:3d} "
            f"br:{b['branches']:2d}->{s['branches']:2d} "
            f"sp:{b['stack_ops']:2d}->{s['stack_ops']:2d}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
