#!/usr/bin/env python3
"""Unit tests for 2026 top-venue milestones:
- M37 Mobile AppFlow (MobiCom '26) + M13 64KB CONT_PTE false-stressed fix
- M38 PACT (ASPLOS '26): AMU hardware stall-criticality memory tiering (0062)
- M39 Xkernel (OSDI '26): ARM64 single-insn atomic dynamic perf-consts (0063)
"""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
CE_HDR = ROOT / "opt" / "cache_ext" / "cache_ext_shared.h"
CE_BPF = ROOT / "opt" / "cache_ext" / "cache_ext.bpf.c"
CE_DAEMON = ROOT / "opt" / "cache_ext" / "cache_extd.c"
P0062 = ROOT / "opt" / "patches" / "0062-mm-pact-amu-stall-criticality-memcomp.patch"
P0063 = ROOT / "opt" / "patches" / "0063-arm64-xkernel-dynamic-perf-consts.patch"
CHAOS_SYSFS = ROOT / "opt" / "chaos" / "src" / "sysfs.rs"


class Test2026Frontiers(unittest.TestCase):
    def test_01_m37_appflow_bpf_and_daemon_contracts(self):
        hdr = CE_HDR.read_text(encoding="utf-8")
        bpf = CE_BPF.read_text(encoding="utf-8")
        daemon = CE_DAEMON.read_text(encoding="utf-8")

        self.assertIn("CE_APPFLOW_MAP_MAX", hdr)
        self.assertIn("CE_PIN_APPFLOW", hdr)
        self.assertIn("evict_protect_appflow", hdr)

        # AppFlow protection must execute BEFORE cold-large/streaming eviction.
        af_pos = bpf.index("bpf_map_lookup_elem(&appflow_inodes")
        evict_pos = bpf.index("evict_force_cold_large")
        self.assertLess(af_pos, evict_pos)
        self.assertIn("fctx->sc_priority >= 6", bpf)

        # Kernel MKDEV encoding ((major << 20) | minor), refault_max_pages 128MB, M13 fb_high fix.
        self.assertIn("major(st.st_dev) << 20", daemon)
        self.assertIn(".refault_max_pages = 32768", daemon)
        self.assertIn("d_64tot >= 64 && (d_f64 * 100ULL >= d_64tot * 15ULL)", daemon)
        self.assertIn("APPFLOW_YIELD_AVAIL_KB", daemon)
        self.assertIn("POSIX_FADV_WILLNEED", daemon)

    def test_02_m38_pact_patch_structure_and_safety(self):
        raw = P0062.read_bytes()
        self.assertNotIn(b"\r", raw, "0062 must use pure LF")
        txt = raw.decode("utf-8")
        for sym in (
            "u32 chaos_amu_system_stall_pct(void)",
            "#include <linux/chaos_soc.h>",
            "bool memcomp_pact_should_spare(struct folio *folio, int sc_priority,",
            "if (sc_priority < DEF_PRIORITY - 4)",
            "if (!folio_test_large(folio) && !folio_test_workingset(folio))",
            "pact_enable_attr",
            "pact_stall_thresh_attr",
            "pact_stat_attr",
            "memcomp_pact_should_spare(folio, sc->priority, &pact_spared)",
        ):
            self.assertIn(sym, txt)

    def test_03_m39_xkernel_atomic_movz_and_rodata_persistence(self):
        raw = P0063.read_bytes()
        self.assertNotIn(b"\r", raw, "0063 must use pure LF")
        txt = raw.decode("utf-8")
        for sym in (
            "include/linux/chaos_xconst.h",
            "arch/arm64/kernel/chaos_xconst.c",
            "PGO_PROFILE_chaos_xconst.o",
            "XKERNEL_CONST_VARIABLES",
            "movz %w0, #",
            "#define ARM64_MOVZ_W_MASK\t0xffe00000U",
            "#define ARM64_MOVZ_W_OP\t\t0x52800000U",
            "cpus_read_lock();",
            "aarch64_insn_patch_text_nosync(where, insn);",
            "kick_all_cpus_sync();",
            'proc_create("chaos_xconst"',
            "#define CS_CE_REFAULT_MAX_PAGES\t32768U",
            "xconst_u16(ce_max_batch_protect, 24)",
            "xconst_u16(ce_min_protect_prio, 5)",
            "xconst_u16(pact_batch_cap, 8)",
        ):
            self.assertIn(sym, txt)

        # Verify ARM64 movz wN, #imm16 encoding math for sample immediates & registers.
        mask = 0xFFE00000
        op = 0x52800000
        imm_mask = 0xFFE0001F
        for rd in (0, 12, 29):
            for val in (0, 5, 8, 24, 96, 32768, 65535):
                insn = op | (val << 5) | rd
                self.assertEqual(insn & mask, op)
                patched = (insn & imm_mask) | (48 << 5)
                self.assertEqual((patched >> 5) & 0xFFFF, 48)
                self.assertEqual(patched & 0x1F, rd)

        # Verify userspace MPC regime wiring in chaos.
        sysfs_txt = CHAOS_SYSFS.read_text(encoding="utf-8")
        self.assertIn("/proc/chaos_xconst", sysfs_txt)
        self.assertIn("xconst_regime_name", sysfs_txt)

    def test_04_pure_lf_all_files(self):
        for p in (CE_HDR, CE_BPF, CE_DAEMON, P0062, P0063, CHAOS_SYSFS):
            self.assertNotIn(b"\r", p.read_bytes(), f"CRLF found in {p}")


if __name__ == "__main__":
    unittest.main()
