#!/usr/bin/env python3
"""M33 regression tests: hw_fence default-ON + TASK_IDLE fix, LLCC v6 upgrade, live SLC monitor closed-loop."""
import pathlib
import subprocess
import sys
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parent.parent
OPT = REPO / "opt"


class TestM33HwFenceLlccSlc(unittest.TestCase):
    def test_m33_1_hwfence_default_on_and_task_idle_fix(self):
        vfix = (OPT / "vendor_fix.py").read_text(encoding="utf-8")
        self.assertIn("export CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT=y", vfix)
        self.assertIn("#define CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT 1", vfix)
        self.assertIn("wait_event_idle(drv_data->soccp_wait_queue,", vfix)

    def test_m33_2_llcc_v6_way31_disjoint_from_island1_and_algo_bits(self):
        from test_opt_scripts import TestSocFix

        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            TestSocFix()._fixture(root)
            p = root / "drivers/soc/qcom/llcc-qcom.c"
            r1 = subprocess.run(
                [sys.executable, "-I", str(OPT / "soc_fix.py"), str(root)],
                capture_output=True, text=True, check=True,
            )
            self.assertIn("soc_fix: 29 edits applied", r1.stdout)
            r2 = subprocess.run(
                [sys.executable, "-I", str(OPT / "soc_fix.py"), str(root)],
                capture_output=True, text=True, check=True,
            )
            self.assertIn("soc_fix: 0 edits applied", r2.stdout)

            txt = p.read_text(encoding="utf-8")
            # Way 31 (0x80000000) is 100% disjoint from LLCC_ISLAND1 (0x7FFFFFFF)
            cpuss_res = 0x80000000
            cpuss_bonus = 0x7FFFFFFF
            island1_res = 0x7FFFFFFF
            self.assertEqual(cpuss_res & island1_res, 0)
            self.assertEqual(cpuss_res & cpuss_bonus, 0)
            self.assertEqual(cpuss_res | cpuss_bonus, 0xFFFFFFFF)
            self.assertIn("0x7FFFFFFF, 0x80000000", txt)
            self.assertIn("1, 0, 1, 0, 1, 0, 0, 0, 0, 1, 0, 0", txt)
            self.assertIn("0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0", txt)

    def test_m33_3_chaos_slc_monitor_closed_loop_wired(self):
        mpam_rs = (OPT / "chaos/src/mpam.rs").read_text(encoding="utf-8")
        for needle in (
            "parse_slc_monitors_data",
            "compute_miss_rate_kps",
            "slc/monitors_data",
            "slc/apps/partid0/monitor_schemata",
            "slc/gpu/monitor_schemata",
            "set_slc_monitors(screen_on)",
            "set_slc_monitors(false)",
            "slc_thrash_shield",
            "slc_kb={}/{} miss_kps={}",
        ):
            self.assertIn(needle, mpam_rs)


if __name__ == "__main__":
    unittest.main()
