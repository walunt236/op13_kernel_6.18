import pathlib
import unittest


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
PATCH_0057 = REPO_ROOT / "opt" / "patches" / "0057-m29-hw-direct-inplace-exec.patch"
CHAOS_LIB = REPO_ROOT / "opt" / "chaos" / "src" / "lib.rs"


def scmi_sort_and_lookup(freqs: list[int], levels: list[int], target: int):
    """Exact mirror of kernel/sched/chaos_direct.c OPP sort + binary search."""
    pairs = []
    for f, l in zip(freqs, levels):
        if not f:
            continue
        j = len(pairs)
        pairs.append((f, l))
        while j > 0 and pairs[j - 1][0] > f:
            pairs[j] = pairs[j - 1]
            j -= 1
        pairs[j] = (f, l)

    lo, hi = 0, len(pairs)
    while lo < hi:
        mid = (lo + hi) >> 1
        f, l = pairs[mid]
        if f == target:
            return l
        if f < target:
            lo = mid + 1
        else:
            hi = mid
    return None


def scmi_ring_db_value(cur_val: int, db_set: int, db_mask: int, width_bytes: int) -> int:
    bits = width_bytes * 8
    mask_w = (1 << bits) - 1
    preserved = (cur_val & db_mask) if db_mask else 0
    return (db_set | preserved) & mask_w


class TestM29HwDirect(unittest.TestCase):
    def test_patch_0057_pure_lf_and_zero_include_abi(self):
        self.assertTrue(PATCH_0057.is_file(), "0057 patch must exist")
        raw = PATCH_0057.read_bytes()
        self.assertNotIn(b"\r\n", raw, "0057 patch must use pure LF line endings")
        text = raw.decode("utf-8")

        # Hard invariant: zero include/ or arch/arm64/include/ changes so gki_only ABI guard passes
        self.assertNotIn("a/include/", text)
        self.assertNotIn("b/include/", text)
        self.assertNotIn("a/arch/arm64/include/", text)
        self.assertNotIn("b/arch/arm64/include/", text)

        # Verify all 4 M29 pillars and safety invariants are present
        for token in (
            "kernel/sched/chaos_direct.h",
            "kernel/sched/chaos_direct.c",
            "chaos_direct_scmi_register_fc(",
            "chaos_direct_scmi_bind_cpus(",
            "chaos_direct_scmi_unbind_cpus(",
            "chaos_direct_scmi_fast_switch(",
            "chaos_direct_blk_inplace_enabled()",
            "tick_nohz_full_cpu(rq->mq_ctx->cpu)",
            "tick_sched_flag_test(ts, TS_FLAG_STOPPED)",
            "chaos_direct_record_ipi5_nohz()",
            "chaos_direct_record_ipi5_soc()",
            "void scx_set_sync_handoff(",
            "in_interrupt()",
            "cpumask_test_cpu(cpu_of(rq), p->cpus_ptr)",
            "if (wake_flags & WF_SYNC)",
            "if (single_task && !wake_q_empty(&wake_q))",
            "DEFINE_PER_CPU(struct chaos_direct_pcpu, cd_pcpu);",
            "this_cpu_inc(cd_pcpu.scmi_hits);",
            'proc_create("chaos_direct"',
        ):
            self.assertIn(token, text, f"Missing expected M29 token: {token}")

    def test_scmi_opp_sort_and_exact_binary_search(self):
        # Unsorted SM8750 C0/C1 sample OPPs with level_indexing_mode indices
        freqs = [3532800, 556800, 2745600, 1363200, 0, 2918400, 4089600]
        levels = [15, 0, 11, 4, 99, 12, 18]
        self.assertEqual(scmi_sort_and_lookup(freqs, levels, 556800), 0)
        self.assertEqual(scmi_sort_and_lookup(freqs, levels, 2745600), 11)
        self.assertEqual(scmi_sort_and_lookup(freqs, levels, 3532800), 15)
        self.assertEqual(scmi_sort_and_lookup(freqs, levels, 4089600), 18)
        # Unknown frequency must return None (triggers clean driver fallback)
        self.assertIsNone(scmi_sort_and_lookup(freqs, levels, 2000000))
        self.assertIsNone(scmi_sort_and_lookup(freqs, levels, 0))

    def test_scmi_doorbell_preserve_and_set_mask(self):
        self.assertEqual(scmi_ring_db_value(0xABCD1234, 0x1, 0x0, 4), 0x1)
        self.assertEqual(scmi_ring_db_value(0xABCD1234, 0x1, 0xFFFFFFFE, 4), 0xABCD1235)
        self.assertEqual(scmi_ring_db_value(0xFF, 0x04, 0xF0, 1), 0xF4)
        self.assertEqual(scmi_ring_db_value(0x1122334455667788, 0x1, 0xFFFFFFFF00000000, 8), 0x1122334400000001)

    def test_chaos_lib_wired_for_m29_direct(self):
        lib = CHAOS_LIB.read_text(encoding="utf-8")
        self.assertIn("/proc/chaos_direct", lib)
        self.assertIn("m29_hw_direct", lib)


if __name__ == "__main__":
    unittest.main()
