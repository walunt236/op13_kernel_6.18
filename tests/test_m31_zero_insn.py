import pathlib
import unittest


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
PATCH_0059 = REPO_ROOT / "opt" / "patches" / "0059-m31-static-branch-zero-insn.patch"
SOC_FIX = REPO_ROOT / "opt" / "soc_fix.py"
CHAOS_SYSFS = REPO_ROOT / "opt" / "chaos" / "src" / "sysfs.rs"
CHAOS_LIB = REPO_ROOT / "opt" / "chaos" / "src" / "lib.rs"


def memlat_eff_sample_ms(base_ms: int, scx_on: bool, now_ns: int, gate_until_ns: int) -> int:
    """Exact mirror of opt/soc_fix.py M31 chaos_memlat_eff_sample_ms."""
    if scx_on and now_ns < gate_until_ns:
        return max(base_ms << 2, 32)
    return base_ms


class TestM31ZeroInsn(unittest.TestCase):
    def test_patch_0059_pure_lf_and_zero_include_abi(self):
        self.assertTrue(PATCH_0059.is_file(), "0059 patch must exist")
        raw = PATCH_0059.read_bytes()
        self.assertNotIn(b"\r\n", raw, "0059 patch must use pure LF line endings")
        text = raw.decode("utf-8")

        # Hard invariant: zero include/ or arch/arm64/include/ changes (gki_only safe)
        self.assertNotIn("a/include/", text)
        self.assertNotIn("b/include/", text)
        self.assertNotIn("a/arch/arm64/include/", text)
        self.assertNotIn("b/arch/arm64/include/", text)

        for token in (
            "DEFINE_STATIC_KEY_TRUE(chaos_direct_scmi_key);",
            "DEFINE_STATIC_KEY_TRUE(chaos_direct_blk_key);",
            "DEFINE_STATIC_KEY_TRUE(chaos_direct_blk_prime_key);",
            "DEFINE_STATIC_KEY_TRUE(chaos_direct_ipi5_key);",
            "DEFINE_STATIC_KEY_TRUE(chaos_direct_handoff_key);",
            "DEFINE_STATIC_KEY_TRUE(chaos_direct_net_key);",
            "DEFINE_STATIC_KEY_TRUE(chaos_amu_en_key);",
            "DEFINE_STATIC_KEY_TRUE(chaos_amu_dvfs_key);",
            "static_branch_likely(&chaos_direct_scmi_key)",
            "static_branch_likely(&chaos_direct_blk_key)",
            "static_branch_likely(&chaos_direct_blk_prime_key)",
            "static_branch_likely(&chaos_direct_net_key)",
            "static_branch_likely(&chaos_direct_ipi5_key)",
            "static_branch_likely(&chaos_direct_handoff_key)",
            "static_branch_likely(&chaos_amu_en_key)",
            "static_branch_likely(&chaos_amu_dvfs_key)",
            "static_branch_enable(",
            "static_branch_disable(",
        ):
            self.assertIn(token, text, f"Missing expected M31 static_branch token: {token}")

    def test_memlat_polling_backoff_model_and_soc_fix(self):
        # Stock / scx off -> unchanged 8ms
        self.assertEqual(memlat_eff_sample_ms(8, False, 100, 500), 8)
        # scx on, gate expired -> unchanged 8ms
        self.assertEqual(memlat_eff_sample_ms(8, True, 500, 500), 8)
        # scx on, gate active -> 4x backoff (32ms)
        self.assertEqual(memlat_eff_sample_ms(8, True, 100, 500), 32)
        # Tiny base_ms still clamps to 32ms minimum backoff
        self.assertEqual(memlat_eff_sample_ms(4, True, 100, 500), 32)
        # Larger base_ms scales 4x
        self.assertEqual(memlat_eff_sample_ms(16, True, 100, 500), 64)

        sf = SOC_FIX.read_text(encoding="utf-8")
        for token in (
            "drivers/soc/qcom/dcvs/memlat.c",
            "chaos_memlat_eff_sample_ms",
            "static_branch_unlikely(&__scx_enabled)",
            "chaos_soc_ctrl.dcvs_gate_until_ns",
        ):
            self.assertIn(token, sf, f"Missing M31 memlat token in soc_fix.py: {token}")

    def test_chaos_adaptive_net_gro_coalescing_wired(self):
        sysfs_rs = CHAOS_SYSFS.read_text(encoding="utf-8")
        lib_rs = CHAOS_LIB.read_text(encoding="utf-8")
        for token in (
            "apply_net_gro_coalesce",
            "CHAOS_NET_GRO_TIMEOUT_NS",
            "CHAOS_NET_GRO_DEFER_IRQS",
            "napi_defer_hard_irqs",
            "gro_flush_timeout",
        ):
            self.assertIn(token, sysfs_rs)
        self.assertIn("apply_net_gro_coalesce", lib_rs)
        self.assertIn("format_net_gro_status", lib_rs)


if __name__ == "__main__":
    unittest.main()
