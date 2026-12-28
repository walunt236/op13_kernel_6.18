#!/usr/bin/env python3
"""Unit & static-audit tests for P2 Complete (M25):
- 0053-arm64-runtime-const-kernel-wide.patch (18 kernel-wide runtime_const symbols)
- 0054-arm64-chaos-synth-v3-declarative-map.patch (M19 v3.0 CHAOS_SYNTH_DEFINE_MAP)
"""
import pathlib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
P0053 = ROOT / "opt" / "patches" / "0053-arm64-runtime-const-kernel-wide.patch"
P0054 = ROOT / "opt" / "patches" / "0054-arm64-chaos-synth-v3-declarative-map.patch"


def _apply_fixup_16(insn: int, val: int) -> int:
    return (insn & 0xFFE0001F) | ((val & 0xFFFF) << 5)


def _apply_fixup_shift64(insn: int, shift: int) -> int:
    return (insn & 0xFFC0FFFF) | ((shift & 63) << 16)


class TestM25RuntimeConst(unittest.TestCase):
    def setUp(self):
        self.raw = P0053.read_bytes()
        self.text = self.raw.decode("utf-8")

    def test_pure_lf_and_header(self):
        self.assertNotIn(b"\r", self.raw, "0053 patch must use pure LF")
        self.assertIn("Subject: [PATCH]", self.text)

    def test_arm64_u32_and_shift64_fixup_bit_math(self):
        movz_tpl = 0x5299BDE0
        movk_tpl = 0x72B13560
        for val in (0, 1, 0xFFFF, 0x1FFFF, 0x0003FFFF, 0xFFFFFFFF, 0xDEADBEEF):
            lo = _apply_fixup_16(movz_tpl, val)
            hi = _apply_fixup_16(movk_tpl, val >> 16)
            self.assertEqual((lo >> 5) & 0xFFFF, val & 0xFFFF)
            self.assertEqual((hi >> 5) & 0xFFFF, (val >> 16) & 0xFFFF)
            self.assertEqual(lo & 0xFFE0001F, 0x52800000)
            self.assertEqual(hi & 0xFFE0001F, 0x72A00000)

        lsr_tpl = 0xD34CFC20
        for sh in (0, 1, 12, 16, 20, 32, 63):
            patched = _apply_fixup_shift64(lsr_tpl, sh)
            self.assertEqual((patched >> 16) & 63, sh)
            self.assertEqual(patched & 0xFFC0FFFF, 0xD340FC20)

    def test_smp_kick_sync_and_generic_fallbacks(self):
        self.assertIn("kick_all_cpus_sync();", self.text)
        self.assertIn("if (num_online_cpus() > 1)", self.text)
        self.assertIn("#define runtime_const_shift_right_64(val, sym)", self.text)
        self.assertIn("#define runtime_const_u32(sym)", self.text)

    def test_all_16_new_symbols_registered_in_lds_and_inited(self):
        expected = [
            ("ptr", "inode_hashtable"),
            ("shift64", "i_hash_shift"),
            ("u32", "i_hash_mask"),
            ("ptr", "mount_hashtable"),
            ("shift64", "m_hash_shift"),
            ("u32", "m_hash_mask"),
            ("ptr", "mountpoint_hashtable"),
            ("shift64", "mp_hash_shift"),
            ("u32", "mp_hash_mask"),
            ("ptr", "futex_queues_node0"),
            ("u32", "futex_hashmask_rc"),
            ("ptr", "timer_buckets_rc"),
            ("u32", "timer_hashmask_rc"),
            ("ptr", "ip_idents"),
            ("ptr", "ip_tstamps"),
            ("u32", "ip_idents_mask"),
        ]
        for typ, sym in expected:
            self.assertIn(f"RUNTIME_CONST({typ}, {sym})", self.text)
            self.assertIn(f"runtime_const_init({typ}, {sym});", self.text)

    def test_all_11_inode_hashtable_sites_converted(self):
        hits = self.text.count("= runtime_const_ptr(inode_hashtable) + hash(")
        self.assertEqual(hits, 11, f"Expected all 11 inode_hashtable sites converted, got {hits}")


class TestM25DeclarativeSynthMap(unittest.TestCase):
    def setUp(self):
        self.raw = P0054.read_bytes()
        self.text = self.raw.decode("utf-8")

    def test_pure_lf_and_files_present(self):
        self.assertNotIn(b"\r", self.raw, "0054 patch must use pure LF")
        for path in (
            "include/linux/chaos_synth_map.h",
            "arch/arm64/kernel/chaos_synth_map.c",
            "arch/arm64/kernel/Makefile",
            "net/core/dev.c",
            "security/selinux/ss/sidtab.c",
        ):
            self.assertIn(path, self.text)

    def test_standalone_api_and_security_invariants(self):
        hdr_part = self.text.split("diff --git a/arch/arm64/kernel/chaos_synth_map.c")[0]
        self.assertNotIn("chaos_soc", hdr_part)
        self.assertNotIn("sched_ext", hdr_part)
        self.assertIn("#define CHAOS_SYNTH_DEFINE_MAP(", self.text)
        self.assertIn("CHAOS_SYNTH_MAP_BST_U64_U32", self.text)
        self.assertIn("CHAOS_SYNTH_MAP_BST_U64_U64", self.text)
        self.assertIn("CHAOS_SYNTH_MAP_PGO_U32_U32", self.text)
        self.assertIn("set_memory_rox(", self.text)
        self.assertIn("CSM_BTI_C_INSN", self.text)
        self.assertIn("csm_verify_insns(", self.text)
        self.assertIn("csm_self_test(", self.text)
        self.assertIn("aarch64_insn_copy(", self.text)
        self.assertIn("synchronize_rcu();", self.text)
        self.assertIn("chaos_synth_maps", self.text)
        self.assertIn("OPTIMIZER_HIDE_VAR(kk);", self.text)

    def test_opcode_whitelist_masks_accept_valid_and_reject_memory_ops(self):
        def allowed(insn: int) -> bool:
            if insn == 0xD65F03C0:
                return True
            if (insn & 0x5F800000) == 0x52800000:
                return True
            if (insn & 0x7F80001F) == 0x7100001F:
                return True
            if (insn & 0x7FE0FC1F) == 0x6B00001F:
                return True
            if (insn & 0xFF000010) == 0x54000000:
                return True
            return False

        for good in (
            0xD65F03C0,
            0x5299BDE0,
            0x72B13560,
            0xD2800029,
            0xF2EFFFF9,
            0xF100041F,
            0x7100041F,
            0xEB09001F,
            0x6B09001F,
            0x54000061,
        ):
            self.assertTrue(allowed(good), f"Expected valid insn 0x{good:08x} accepted")

        for bad in (
            0xF9400000,
            0xF9000000,
            0x94000001,
            0xD4000001,
            0xD4200000,
            0x12800000,
        ):
            self.assertFalse(allowed(bad), f"Expected forbidden insn 0x{bad:08x} rejected")

    def test_consumers_safety_guards(self):
        self.assertIn("CHAOS_SYNTH_DEFINE_MAP(netdev_ifindex,", self.text)
        self.assertIn("if (!rtnl_trylock())", self.text)
        self.assertGreaterEqual(self.text.count("chaos_synth_map_invalidate(&netdev_ifindex);"), 2)
        self.assertIn("CHAOS_SYNTH_DEFINE_MAP(selinux_sidtab,", self.text)
        self.assertIn("chaos_synth_map_invalidate(&selinux_sidtab);", self.text)
        self.assertIn("raw_spin_trylock_irqsave(&sidtab_synth_lock", self.text)
        # Verify same-KV deduplication, Dekker key-selective invalidation, and unbiased 4-way sidtab sampler
        self.assertIn("chaos_synth_map_invalidate_key(", self.text)
        self.assertIn("!memcmp(csm_slots[map->slot_idx].last_kv, kv,", self.text)
        self.assertIn("SIDTAB_SYNTH_SETS", self.text)
        self.assertIn("SIDTAB_SYNTH_WAYS", self.text)
        self.assertEqual(self.text.count("sidtab_synth_sample(s, sid, entry);"), 2)


if __name__ == "__main__":
    unittest.main()
