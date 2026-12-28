#!/usr/bin/env python3
"""Unit & audit-invariant tests for P3 (M26) and P2-second-half hardening:
- 0054-arm64-chaos-synth-v3-declarative-map.patch (this_cpu_inc audit fix)
- 0055-arm64-chaos-synth-p3-autospec.patch (v3.1 steering, irq_desc_hot, memcg_id_map)
- opt/p3_autospec/{allowlist,pmu_profile,ir_specialize}.py (all 4 historical red lines)
"""
import pathlib
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
P0054 = ROOT / "opt" / "patches" / "0054-arm64-chaos-synth-v3-declarative-map.patch"
P0055 = ROOT / "opt" / "patches" / "0055-arm64-chaos-synth-p3-autospec.patch"
P3_DIR = ROOT / "opt" / "p3_autospec"

sys.path.insert(0, str(P3_DIR))
import allowlist  # noqa: E402
import pmu_profile  # noqa: E402


class TestP2SecondHalfAuditFixes(unittest.TestCase):
    def test_0054_uses_preempt_safe_this_cpu_inc(self):
        raw = P0054.read_bytes()
        self.assertNotIn(b"\r", raw)
        text = raw.decode("utf-8")
        self.assertNotIn("raw_cpu_inc(map->pcpu->", text)
        self.assertEqual(text.count("this_cpu_inc(map->pcpu->"), 6)


class TestM26P3KernelPatch(unittest.TestCase):
    def setUp(self):
        self.raw = P0055.read_bytes()
        self.text = self.raw.decode("utf-8")

    def test_pure_lf_and_v31_steering_controls(self):
        self.assertNotIn(b"\r", self.raw)
        self.assertIn("ver=3.1", self.text)
        self.assertIn("hit_pct=", self.text)
        for cmd in ('"rebalance"', '"reset_stats"', '"disable "', '"enable "'):
            self.assertIn(cmd, self.text)

    def test_all_four_consumers_register_rebalance_callback(self):
        for sym in ("netdev_ifindex", "selinux_sidtab", "irq_desc_hot", "memcg_id_map"):
            self.assertIn(f"chaos_synth_map_set_rebalance(&{sym},", self.text)

    def test_irq_desc_hot_uses_kstat_irqs_and_post_erase_invalidation(self):
        self.assertIn("CHAOS_SYNTH_DEFINE_MAP(irq_desc_hot,", self.text)
        self.assertIn("mutex_trylock(&sparse_irq_lock)", self.text)
        self.assertIn("desc->kstat_irqs->cnt", self.text)
        self.assertNotIn("irq_synth_sample_cnt", self.text, "irq_to_desc hot path must have zero sampler overhead")
        # Regression guard: mt_for_each() advances irq to mas.last + 1 BEFORE loop body!
        self.assertIn("unsigned long irq = 0;", self.text)
        self.assertIn("real_irq = irq_desc_get_irq(desc);", self.text)
        self.assertIn("mtree_load(&sparse_irqs, real_irq) != desc", self.text)
        self.assertNotIn("top_k[nr] = irq;", self.text)
        self.assertNotIn("top_k[min_j] = irq;", self.text)
        # Verify mas_erase precedes chaos_synth_map_invalidate in delete_irq_desc
        fn_block = self.text.split("static void delete_irq_desc(unsigned int irq)", 1)[1][:450]
        self.assertLess(
            fn_block.index("mas_erase(&mas);"),
            fn_block.index("chaos_synth_map_invalidate(&irq_desc_hot);"),
        )

    def test_memcg_id_map_post_xa_erase_invalidation(self):
        self.assertIn("CHAOS_SYNTH_DEFINE_MAP(memcg_id_map,", self.text)
        self.assertIn("READ_ONCE(memcg->id.id) != idx", self.text)
        fn_block = self.text.split("static void mem_cgroup_id_remove(struct mem_cgroup *memcg)", 1)[1][:450]
        self.assertLess(
            fn_block.index("xa_erase(&mem_cgroup_ids, memcg->id.id);"),
            fn_block.index("chaos_synth_map_invalidate(&memcg_id_map);"),
        )


class TestP3AutospecRedLines(unittest.TestCase):
    def test_all_p3_scripts_pure_lf(self):
        for p in sorted(P3_DIR.iterdir()):
            if p.is_file():
                self.assertNotIn(b"\r", p.read_bytes(), f"CRLF in {p}")

    def test_red_line_1_forbids_cs_etm_spe_brbe(self):
        allowlist.assert_pmu_events_safe(["cpu-cycles:k", "instructions:k", "branch-misses:k"])
        for bad in ("cs-etm", "cs_etm/@tmc_etr0/", "arm_spe_0//", "brbe:k"):
            with self.assertRaises(ValueError):
                allowlist.assert_pmu_events_safe([bad])

    def test_red_line_2_enforces_lto_partitions_1(self):
        allowlist.assert_lto_partitions_safe(1)
        for bad in (0, 2, 4, 8):
            with self.assertRaises(ValueError):
                allowlist.assert_lto_partitions_safe(bad)

    def test_red_line_3_blocks_kprobes_vendor_hooks_and_ko_modules(self):
        kprobes = allowlist.load_kprobe_blocklist(
            "ffffffc080123400 k mas_state_walk+0x10\n"
            "ffffffc080567800 k __tty_insert_flip_string_flags+0x8c [oplus_btuart_ux]\n"
        )
        self.assertIn("mas_state_walk", kprobes)
        self.assertIn("__tty_insert_flip_string_flags", kprobes)

        ok, why = allowlist.is_symbol_allowlisted("mas_state_walk", live_kprobes=kprobes)
        self.assertFalse(ok)
        self.assertEqual(why, "active_kprobe_target")

        ok2, _ = allowlist.is_symbol_allowlisted("__tty_insert_flip_string_flags")
        self.assertFalse(ok2)

        ok3, _ = allowlist.is_symbol_allowlisted("trace_android_vh_mutex_lock")
        self.assertFalse(ok3)

        ok4, why4 = allowlist.is_symbol_allowlisted("mas_state_walk", module_name="camera.ko")
        self.assertFalse(ok4)
        self.assertIn("vendor_module", why4)

        ok5, why5 = allowlist.is_symbol_allowlisted("mas_state_walk", live_kprobes=set())
        self.assertTrue(ok5)
        self.assertEqual(why5, "allowlisted")

    def test_pmu_stat_and_map_steering_parsers(self):
        stat_sample = """
Performance counter statistics:
  1,000,000,000  cpu-cycles:k
  1,500,000,000  instructions:k
      1,500,000  raw-l1i-cache-refill:k
        150,000  raw-l1i-tlb-refill:k
      3,000,000  branch-misses:k
"""
        m = pmu_profile.parse_simpleperf_stat(stat_sample)
        self.assertAlmostEqual(m["kernel_cpi"], 0.6667, places=4)
        self.assertAlmostEqual(m["l1i_mpki"], 1.0, places=4)
        self.assertAlmostEqual(m["itlb_mpki"], 0.1, places=4)
        self.assertAlmostEqual(m["branch_miss_mpki"], 2.0, places=4)

        maps_sample = (
            "enable=1 ready=1 rx_arena=ok bti=yes w_xor_x=strict ver=3.1 maps=3/8 arena_kb=32\n"
            "map[0] selinux_sidtab     kind=bst_u64_u64 state=on entries=17 gen=16 bank=0 insns=131 swap_us=42 self_test=PASS hits=2000 fallbacks=8000 hit_pct=20.0% vfails=0 hex=d503245f\n"
            "map[1] netdev_ifindex     kind=bst_u64_u64 state=on entries=28 gen=9 bank=1 insns=214 swap_us=39 self_test=PASS hits=9000 fallbacks=0 hit_pct=100.0% vfails=0 hex=d503245f\n"
            "map[2] bad_map            kind=bst_u64_u64 state=on entries=4 gen=1 bank=0 insns=40 swap_us=10 self_test=PASS hits=100 fallbacks=9900 hit_pct=1.0% vfails=0 hex=d503245f\n"
        )
        parsed = pmu_profile.parse_chaos_synth_maps(maps_sample)
        self.assertEqual(len(parsed), 3)
        cmds = pmu_profile.recommend_map_steering(parsed)
        self.assertIn("disable bad_map", cmds)
        self.assertIn("rebalance", cmds)
        self.assertNotIn("disable netdev_ifindex", cmds)


if __name__ == "__main__":
    unittest.main()
