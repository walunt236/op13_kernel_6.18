#!/usr/bin/env python3
"""M32 regression tests: GPU <-> DPU hw_fence/synx unlock & oplus_locking_strategy dyn-unreg."""
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parent.parent
OPT = REPO / "opt"


def run_py(script: str, *args):
    return subprocess.run(
        [sys.executable, "-I", str(OPT / script), *[str(a) for a in args]],
        capture_output=True, text=True, check=True,
    )


class TestM32HwFenceAndLocking(unittest.TestCase):
    def test_m32_1_hwfence_synx_unlock_and_safe_default(self):
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            files = {
                "mm-drivers/config/kalamammdrivers.conf": (
                    "export CONFIG_QTI_HW_FENCE=y\n"
                    "export CONFIG_QTI_HFI_CORE=y\n"
                ),
                "mm-drivers/config/kalamammdriversconf.h": (
                    "#define CONFIG_QTI_HW_FENCE 1\n"
                    "#define CONFIG_QTI_HFI_CORE 1\n"
                ),
                "mm-drivers/hw_fence/Kbuild": (
                    "msm_hw_fence-y := src/msm_hw_fence.o\n"
                    "msm_hw_fence-$(CONFIG_DEBUG_FS) += src/hw_fence_ioctl.o\n"
                ),
                "mm-drivers/hw_fence/src/hw_fence_drv_utils.c": (
                    "\twhile (drv_data->has_soccp) {\n"
                    "\t\twait_event(drv_data->soccp_wait_queue,\n"
                    "\t\t\tatomic_read(&drv_data->signaled_clients_mask) != 0);\n"
                    "\t}\n"
                ),
                "synx-kernel/msm/Kbuild": (
                    "ifeq ($(CONFIG_ARCH_SUN), y)\n"
                    "$(info within KBUILD file CONFIG_ARCH_PINEAPPLE = $(CONFIG_ARCH_SUN))\n"
                    "# include $(SYNX_ROOT)/config/sun.mk\n"
                    "KBUILD_CPPFLAGS += -DCONFIG_SYNX_SUN=1\n"
                    "ccflags-y += -DCONFIG_SYNX_SUN=1\n"
                    "endif\n"
                ),
            }
            for rel, body in files.items():
                p = root / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(body, encoding="utf-8", newline="\n")

            r_mm = run_py("vendor_fix.py", "--only", "mm-drivers", root)
            self.assertIn("4 fixes applied", r_mm.stdout)
            r_mm2 = run_py("vendor_fix.py", "--only", "mm-drivers", root)
            self.assertIn("0 fixes applied", r_mm2.stdout)

            r_sx = run_py("vendor_fix.py", "--only", "synx-kernel", root)
            self.assertIn("1 fixes applied", r_sx.stdout)
            r_sx2 = run_py("vendor_fix.py", "--only", "synx-kernel", root)
            self.assertIn("0 fixes applied", r_sx2.stdout)

            conf = (root / "mm-drivers/config/kalamammdrivers.conf").read_text()
            conf_h = (root / "mm-drivers/config/kalamammdriversconf.h").read_text()
            kb = (root / "mm-drivers/hw_fence/Kbuild").read_text()
            ut = (root / "mm-drivers/hw_fence/src/hw_fence_drv_utils.c").read_text()
            sx = (root / "synx-kernel/msm/Kbuild").read_text()

            # Translation + interop + M33 default-ON + TASK_IDLE hung_task fix
            self.assertIn("export CONFIG_QTI_HW_FENCE_USE_SYNX=y", conf)
            self.assertIn("export CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT=y", conf)
            self.assertIn("#define CONFIG_QTI_HW_FENCE_USE_SYNX 1", conf_h)
            self.assertIn("#define CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT 1", conf_h)
            self.assertIn("wait_event_idle(drv_data->soccp_wait_queue", ut)
            self.assertIn("src/msm_hw_fence_synx_translation.o", kb)
            self.assertIn("src/hw_fence_drv_interop.o", kb)
            self.assertIn("-DCONFIG_QTI_HW_FENCE=1", sx)

    def test_m32_1_apply_inject_reorders_hwfence_before_synx(self):
        with tempfile.TemporaryDirectory() as td:
            dst = pathlib.Path(td) / "repo"
            for d in ("scripts", "tools", "opt"):
                shutil.copytree(
                    REPO / d, dst / d,
                    ignore=shutil.ignore_patterns("chaos", "chaos_xray", "io_prefetch", "scx_oryon", "memcomp", "patches"),
                )
            for rel in ("opt/memcomp/mods-drop.txt", "opt/pgo/mods-drop.txt"):
                if (REPO / rel).is_file():
                    (dst / rel).parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(REPO / rel, dst / rel)
            for rel, body in {
                "src/common/usr/Makefile": "obj-$(CONFIG_BLK_DEV_INITRD) := initramfs_data.o\n",
                "src/common/scripts/link-vmlinux.sh": '\tobjs="${objs} init/version-timestamp.o"\n',
                "src/common/scripts/Makefile.vmlinux": (
                    "vmlinux.unstripped: scripts/link-vmlinux.sh vmlinux.o .vmlinux.export.o $(KBUILD_LDS) FORCE\n"
                    "\t+$(call if_changed_dep,link_vmlinux)\n"
                ),
                "out/gki/include/generated/utsversion.h": '#define UTS_VERSION "#1 SMP PREEMPT Mon Jan 12 03:04:05 UTC 2026"\n',
            }.items():
                p = dst / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(body, encoding="utf-8", newline="\n")

            run_py("apply_inject.py", dst)
            tp_sh = (dst / "scripts/build_tp.sh").read_text(encoding="utf-8")
            self.assertIn("--only mm-drivers", tp_sh)
            self.assertIn("--only synx-kernel", tp_sh)
            self.assertLess(
                tp_sh.index('"hw_fence|mm-drivers/hw_fence|'),
                tp_sh.index('"synx|synx-kernel|'),
                "hw_fence must build before synx so synx links synx_hwfence_* exports",
            )
            bv_sh = (dst / "scripts/build_vendor.sh").read_text(encoding="utf-8")
            self.assertIn("--skip graphics-kernel --skip mm-drivers --skip synx-kernel", bv_sh)
            self.assertIn("chaos-gate: sched_assist_locking scx dyn-unreg", bv_sh)

    def test_m32_2_sched_assist_locking_stateless_dyn_unreg(self):
        vfix = (OPT / "vendor_fix.py").read_text(encoding="utf-8")
        self.assertIn("chaos_register_dstate_vh", vfix)
        self.assertIn("chaos_dstate_hooks_work_fn", vfix)
        self.assertIn("bool want = !static_branch_unlikely(&__scx_enabled);", vfix)
        self.assertIn("register_trace_android_vh_scx_enabled(chaos_locking_scx_cb, NULL);", vfix)
        self.assertIn("cancel_work_sync(&chaos_dstate_hooks_work);", vfix)
        # Restricted hook android_rvh_entity_tick must only register once in register_dstate_opt_vendor_hooks,
        # never inside chaos_register_dstate_vh (which toggles on scx enable/disable).
        idx_vh = vfix.index("static int chaos_register_dstate_vh(void)")
        idx_reg = vfix.index("static int register_dstate_opt_vendor_hooks(void)", idx_vh)
        self.assertNotIn("android_rvh_entity_tick", vfix[idx_vh:idx_reg])


if __name__ == "__main__":
    unittest.main()
