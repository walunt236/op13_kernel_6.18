#!/usr/bin/env python3
"""P3 Auto-Specialization Safety Guard & Built-in Hot-Function Allowlist.

Enforces the four historical OnePlus 13 (SM8750) red lines verified in git:
1. No hardware branch tracing (cs-etm / ETE / TRBE / SPE / BRBE unavailable
   on retail SM8750; commits 7031875, c34f7f9).
2. Full-LTO --lto-partitions=1 and mandatory DWARF5 stripping before storing
   or re-optimizing IR blobs (prevents 43.6 GB SplitModule OOM on 32 GB WSL2
   and keeps boot.img < 94 MiB; commits 2e68634, 13bb59f).
3. Strict built-in allowlist rejecting kprobe-targeted symbols (e.g.
   oplus_btuart_ux hardcoded-offset kprobe panic; commit 71de462), vendor
   modules (*.ko), vendor hooks (trace_android_*), and low-level entry/asm.
4. Off-boot.img IR archive placement (/data/adb/chaos/p3_ir/, < 2 MiB budget).
"""
from __future__ import annotations

import pathlib
import re
from typing import Iterable, Set, Tuple

FORBIDDEN_PMU_EVENTS = frozenset({
    "cs-etm",
    "cs_etm",
    "arm_spe",
    "arm_spe_0",
    "spe",
    "brbe",
    "trbe",
    "ete",
    "etm",
})

REQUIRED_LTO_PARTITIONS = 1
MAX_IR_ARCHIVE_BYTES = 2 * 1024 * 1024  # 2 MiB strict cap off boot.img
DEVICE_IR_DIR = "/data/adb/chaos/p3_ir"

# Prefixes/patterns strictly forbidden from P3 IR specialization / re-layout
FORBIDDEN_SYMBOL_PREFIXES = (
    "trace_android_",
    "__traceiter_",
    "__tracepoint_",
    "__probestub_",
    "__SCT__",
    "__SCK__",
    "kprobe",
    "__kprobe",
    "optprobe",
    "ftrace_",
    "arch_static_call",
    "aarch64_insn_",
    "chaos_synth",
    "chaos_sb",
    "chaos_superblock",
    "__SCT__chaos_sb",
    "el0_",
    "el1_",
    "__entry_",
    "entry_",
    "vectors",
    "cpu_do_",
    "__cpu_",
    "__pi_",
    "__kvm_",
    "__hyp_",
    "__tty_insert_flip_string_flags",  # commit 71de462 hardcoded kprobe target
)

# Vetted built-in hot kernel symbols -> relative source .o path under out/gki/
# All are pure built-in C/hot-path functions (zero vendor-hook ABI, zero kprobes).
BUILTIN_HOT_MAP = {
    "LZ4_compress_fast_extState": "lib/lz4/lz4_compress.o",
    "LZ4_decompress_safe": "lib/lz4/lz4_decompress.o",
    "format_decode": "lib/vsprintf.o",
    "seq_put_hex_ll": "fs/seq_file.o",
    "mas_state_walk": "lib/maple_tree.o",
    "xas_load": "lib/xarray.o",
    "mangle_path": "fs/seq_file.o",
    "get_pte_pfn": "mm/vmscan.o",
    "lru_gen_look_around": "mm/vmscan.o",
    "memcg_rstat_updated": "mm/memcontrol.o",
    "mod_memcg_lruvec_state": "mm/memcontrol.o",
    "mem_cgroup_from_id": "mm/memcontrol.o",
    "__css_rstat_updated": "kernel/cgroup/rstat.o",
    "memcomp_prepare_payload_locked": "mm/memcomp.o",
    "folio_mapping": "mm/util.o",
    "unmap_page_range": "mm/memory.o",
    "futex_hash": "kernel/futex/core.o",
    "d_lookup": "fs/dcache.o",
    "__d_lookup_rcu": "fs/dcache.o",
    "iget_locked": "fs/inode.o",
    "ilookup": "fs/inode.o",
    "lookup_mnt": "fs/namespace.o",
    "dev_get_by_index_rcu": "net/core/dev.o",
    "irq_to_desc": "kernel/irq/irqdesc.o",
    "avc_has_perm_noaudit": "security/selinux/avc.o",
    "sidtab_search_entry": "security/selinux/ss/sidtab.o",
    "tcp_diag_dump": "net/ipv4/tcp_diag.o",
    "__ip_select_ident": "net/ipv4/route.o",
    "dequeue_task": "kernel/sched/core.o",
    "__schedule": "kernel/sched/core.o",
    "vsnprintf": "lib/vsprintf.o",
}

_VALID_C_SYM = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


def assert_pmu_events_safe(events: Iterable[str]) -> None:
    """Hard-fail if any requested PMU event uses unavailable hardware tracing."""
    for ev in events:
        low = ev.strip().lower()
        for bad in FORBIDDEN_PMU_EVENTS:
            if bad in low:
                raise ValueError(
                    f"P3 red-line violation (7031875/c34f7f9): forbidden tracing event {ev!r}"
                )


def assert_lto_partitions_safe(partitions: int) -> None:
    """Hard-fail if Full-LTO partitions != 1 under DWARF5 (commit 2e68634)."""
    if partitions != REQUIRED_LTO_PARTITIONS:
        raise ValueError(
            f"P3 red-line violation (2e68634/13bb59f): --lto-partitions={partitions} "
            f"risks 43.6 GB DWARF5 OOM; must be {REQUIRED_LTO_PARTITIONS}"
        )


def load_kprobe_blocklist(kprobes_text: str) -> Set[str]:
    """Parse /sys/kernel/debug/kprobes/list into a set of probed symbol names."""
    blocked: Set[str] = set()
    for line in kprobes_text.splitlines():
        parts = line.split()
        # Format: <addr> k <sym>+0x<off> [module]
        if len(parts) >= 3:
            sym = parts[2].split("+", 1)[0].strip()
            if sym:
                blocked.add(sym)
    return blocked


def load_pgo_dropped_modules(repo_root: pathlib.Path) -> Set[str]:
    """Read opt/pgo/mods-drop.txt so P3 never touches dropped vendor targets."""
    out: Set[str] = set()
    p = repo_root / "opt" / "pgo" / "mods-drop.txt"
    if not p.is_file():
        return out
    for raw in p.read_text(encoding="utf-8").splitlines():
        s = raw.split("#", 1)[0].strip()
        if s:
            out.add(s)
    return out


def normalize_profdata_symbol(raw_name: str) -> Tuple[str, str | None]:
    """Split LLVM profdata 'path/file.c;func' into (func, relative_obj_guess)."""
    if ";" in raw_name:
        src_part, fn = raw_name.rsplit(";", 1)
        fn = fn.strip()
        # Normalize ../../src/common/foo/bar.c -> foo/bar.o
        m = re.search(r"src/common/(.+)\.c$", src_part)
        obj_guess = f"{m.group(1)}.o" if m else None
        return fn, obj_guess
    return raw_name.strip(), None


def is_symbol_allowlisted(
    sym: str,
    live_kprobes: Set[str] | None = None,
    module_name: str | None = None,
) -> Tuple[bool, str]:
    """Return (allowed, reason) enforcing all P3 built-in safety boundaries."""
    if not sym or not _VALID_C_SYM.match(sym):
        return False, "invalid_identifier"
    if module_name and module_name not in ("vmlinux", "[kernel.kallsyms]", "kernel"):
        return False, f"vendor_module:{module_name}"
    for pfx in FORBIDDEN_SYMBOL_PREFIXES:
        if sym.startswith(pfx):
            return False, f"forbidden_prefix:{pfx}"
    if live_kprobes and sym in live_kprobes:
        return False, "active_kprobe_target"
    if sym not in BUILTIN_HOT_MAP:
        return False, "not_in_builtin_allowlist"
    return True, "allowlisted"
