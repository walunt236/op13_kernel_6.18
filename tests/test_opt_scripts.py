#!/usr/bin/env python3
"""Frozen behavioral baseline test suite for opt/*.py (invoked under python3 -I)."""
import os
import pathlib
import py_compile
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parent.parent
OPT = REPO / "opt"


def run_opt(script, *args, env=None, check=True):
    e = os.environ.copy()
    if env:
        e.update(env)
    return subprocess.run(
        [sys.executable, "-I", str(OPT / script), *map(str, args)],
        capture_output=True, text=True, env=e, check=check,
    )


def write_tree(base: pathlib.Path, files: dict[str, str]):
    for rel, content in files.items():
        p = base / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(content.encode("utf-8"))


def make_stub_bin(tmpdir: pathlib.Path, scripts: dict[str, str]) -> str:
    bdir = tmpdir / "bin"
    bdir.mkdir(exist_ok=True)
    for name, body in scripts.items():
        p = bdir / name
        p.write_text("#!/bin/sh\n" + body, encoding="utf-8")
        p.chmod(p.stat().st_mode | stat.S_IEXEC)
    return str(bdir) + os.pathsep + os.environ.get("PATH", "")


class TestKsuRc(unittest.TestCase):
    def test_inject_idempotent_and_error(self):
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            f = root / "kernel/runtime/ksud_integration.c"
            f.parent.mkdir(parents=True)
            f.write_text(
                'const char KERNEL_SU_RC[] =\n'
                '    "    exec u:r:" KERNEL_SU_DOMAIN ":s0 root -- " KSUD_PATH " boot-completed\\n"\n'
                ';\n', encoding="utf-8",
            )
            r1 = run_opt("ksu_rc.py", root)
            self.assertIn("keeps the HMBird manager off", r1.stdout)
            after1 = f.read_text(encoding="utf-8")
            self.assertIn("setprop sys.oplus.hmbird.manager.enable 0", after1)
            r2 = run_opt("ksu_rc.py", root)
            self.assertIn("already in KERNEL_SU_RC", r2.stdout)
            self.assertEqual(f.read_text(encoding="utf-8"), after1)

            f.write_text("no anchor here\n", encoding="utf-8")
            r3 = run_opt("ksu_rc.py", root, check=False)
            self.assertNotEqual(r3.returncode, 0)


class TestThinLto(unittest.TestCase):
    def _fixture(self, root: pathlib.Path):
        write_tree(root, {
            "init/Kconfig": "config RUST\n\tdepends on !DEBUG_INFO_BTF || (PAHOLE_HAS_LANG_EXCLUDE && !LTO)\n",
            "Makefile": (
                "# Limit inlining across translation units to reduce binary size\n"
                "KBUILD_LDFLAGS += -mllvm -import-instr-limit=5\n"
                "ifdef CONFIG_LTO\n"
                "KBUILD_CFLAGS\t+= -fno-lto $(CC_FLAGS_LTO)\n"
                "KBUILD_AFLAGS\t+= -fno-lto\n"
                "export CC_FLAGS_LTO\n"
                "endif\n"
            ),
            "kernel/Makefile": "obj-$(CONFIG_IKCONFIG) += configs.o\n",
            "scripts/Makefile.autofdo": (
                "ifdef CONFIG_LTO_CLANG_THIN\n"
                "  ifdef CLANG_AUTOFDO_PROFILE\n"
                "  KBUILD_LDFLAGS += --mllvm=-enable-fs-discriminator=true --mllvm=-improved-fs-discriminator=true -plugin-opt=thinlto\n"
                "  endif\n"
                "endif\n"
            ),
            "rust/Makefile": (
                "$(obj)/core.o: private skip_flags = --edition=2021 -Wunreachable_pub\n"
                "$(obj)/compiler_builtins.o: private rustc_objcopy = -w -W '__*'\n"
                "\t\t$(CC) $(CLANG_FLAGS) $(filter-out $(CC_FLAGS_LTO),$(KBUILD_CFLAGS)) \\\n"
                "\t\t$(CC_FLAGS_RUST_INLINE_HELPERS) -Wno-override-module -c $(patsubst %.o,%.m.bc,$@) -o $@ \\\n"
            ),
            "scripts/Makefile.build": (
                "\t\t$(CC) $(CLANG_FLAGS) $(filter-out $(CC_FLAGS_LTO),$(KBUILD_CFLAGS)) \\\n"
                "\t\t$(CC_FLAGS_RUST_INLINE_HELPERS) -Wno-override-module -c $(patsubst %.o,%.m.bc,$@) -o $@ \\\n"
            ),
        })

    def test_default_and_rust_lto_and_idempotency(self):
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._fixture(root)
            r1 = run_opt("thinlto.py", root, env={"OP13_RUST_LTO": "0", "OP13_SYM_ORDER_EN": "0"})
            self.assertIn("thinlto: 4 changes", r1.stdout)
            mk = (root / "Makefile").read_text()
            self.assertIn("CONFIG_LTO_CLANG_THIN", mk)
            self.assertIn("--lto-partitions=$(or $(OP13_LTO_PARTITIONS),1)", mk)
            self.assertNotIn("cross-language C+Rust LTO", mk)
            self.assertNotIn("hot symbol ordering", mk)

            r2 = run_opt("thinlto.py", root, env={"OP13_RUST_LTO": "0", "OP13_SYM_ORDER_EN": "0"})
            self.assertIn("thinlto: 0 changes", r2.stdout)

            # Default enables both Rust cross-LTO and hot symbol ordering
            r3 = run_opt("thinlto.py", root)
            self.assertIn("thinlto: 3 changes", r3.stdout)
            mk3 = (root / "Makefile").read_text()
            self.assertIn("cross-language C+Rust LTO", mk3)
            self.assertIn("--symbol-ordering-file=$(OP13_SYM_ORDER)", mk3)
            self.assertIn("-Clinker-plugin-lto", (root / "rust/Makefile").read_text())
            self.assertIn("$(if $(part-of-module),", (root / "scripts/Makefile.build").read_text())

            r4 = run_opt("thinlto.py", root)
            self.assertIn("thinlto: 0 changes", r4.stdout)

    def test_legacy_partition_migration(self):
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._fixture(root)
            (root / "Makefile").write_text(
                "# op13 fork: LTO link flags (opt/thinlto.py)\n"
                "KBUILD_LDFLAGS += $(if $(KBUILD_EXTMOD),,--lto-O3 --lto-CGO3 --lto-partitions=$(or $(OP13_LTO_PARTITIONS),4)) "
                "-mllvm -partial-unrolling-threshold=16 -mllvm -enable-ext-tsp-block-placement=1\n"
            )
            run_opt("thinlto.py", root, env={"OP13_RUST_LTO": "0", "OP13_SYM_ORDER_EN": "0"})
            mk = (root / "Makefile").read_text()
            self.assertIn("--lto-partitions=$(or $(OP13_LTO_PARTITIONS),1)", mk)
            self.assertIn("-mllvm -enable-load-pre -mllvm -enable-constraint-elimination", mk)


class TestSocFix(unittest.TestCase):
    def _fixture(self, root: pathlib.Path, v1_legacy=False):
        v1 = ""
        if v1_legacy:
            v1 = (
                "/* op13 fork: chaos-soc dcvs proactive DDR/LLCC boost (opt/soc_fix.py) */\n"
                "static void old(void) {\n"
                "\t\tmod_delayed_work(system_wq, &chaos_dcvs_decay_work, msecs_to_jiffies(45));\n\t}\n\tmutex_unlock(&chaos_dcvs_lock);\n}\n"
            )
        write_tree(root, {
            "drivers/firmware/arm_scmi/qcom_scmi_vendor.c": (
                "#define\tSCMI_MAX_TX_RX_SIZE\t\t128\n"
            ),
            "drivers/soc/qcom/dcvs/dcvs.c": (
                "#include <soc/qcom/dcvs.h>\n"
                "static struct qcom_dcvs_data\t*dcvs_data;\n"
                + v1 +
                "\t\tlist_for_each_entry(voter, &path->voter_list, node) {\n"
                "\t\t\tif (!strcmp(voter->name, name)) {\n"
                "\t\t\t\tfound = true;\n"
                "\t\t\t\tvoter->freq.ib = votes[i].ib;\n"
                "\t\t\t\tvoter->freq.ab = votes[i].ab;\n"
                "\t\t\t}\n"
                "\t\t\tnew_freq.ib = max(voter->freq.ib, new_freq.ib);\n"
                "\t\t\tnew_freq.ab += voter->freq.ab;\n"
                "\t\t}\n"
                "static int qcom_dcvs_fp_update(const char *name, struct dcvs_freq *votes,\n"
                "\t\t\t\t\t\tu32 update_mask)\n"
                "{\n"
                "\tint i, ret = 0;\n"
                "\tu32 commit_mask = 0;\n"
                "\tstruct dcvs_voter *voter;\n"
                "\tstruct dcvs_path *path;\n"
                "\tstruct dcvs_freq new_freqs[NUM_DCVS_HW_TYPES];\n"
                "\tenum dcvs_hw_type hw_type;\n\n"
                "\tif (!name || !votes || !update_mask)\n"
                "\t\treturn -EINVAL;\n\n"
                "\tfor (i = 0; i < NUM_DCVS_HW_TYPES; i++) {\n"
                "\t\tif (!(update_mask & BIT(i)))\n"
                "\t\t\tcontinue;\n"
                "\t\thw_type = votes[i].hw_type;\n"
                "\t\tpath = get_dcvs_path(hw_type, DCVS_FAST_PATH);\n"
                "\t\t/* fast path requires votes be passed in correct order */\n"
                "\t\tif (!path || i != hw_type)\n"
                "\t\t\treturn -EINVAL;\n\n"
                "\t\t/* should match one and only voter in list */\n"
                "\t\tvoter = list_first_entry(&path->voter_list, struct dcvs_voter,\n"
                "\t\t\t\t\t\t\t\t\tnode);\n"
                "\t\tif (!voter || strcmp(voter->name, name))\n"
                "\t\t\treturn -EINVAL;\n\n"
                "\t\t/* no aggregation required since only single client allowed */\n"
                "\t\tnew_freqs[i].ib = get_target_freq(path, votes[i].ib);\n"
                "\t\tif (new_freqs[i].ib != path->cur_freq.ib)\n"
                "\t\t\tcommit_mask |= BIT(i);\n"
                "\t\ttrace_qcom_dcvs_update(name, hw_type, path->type, votes[i].ib,\n"
                "\t\t\t\t\tnew_freqs[i].ib, 0, 0, 0);\n"
                "\t}\n\n"
                "\tif (commit_mask)\n"
                "\t\tret = path->commit_dcvs_freqs(path, new_freqs, commit_mask);\n\n"
                "\treturn ret;\n"
                "}\n"
                "int init(void) {\n\tdcvs_data->inited = true;\n\treturn 0;\n}\n"
            ),
            "drivers/soc/qcom/dcvs/memlat.c": (
                "#include <soc/qcom/dcvs.h>\n"
                "\tif (delta_ns > ms_to_ktime(memlat_data->sample_ms)) {\n"
                "\tif (delta_ns < ms_to_ktime(memlat_data->sample_ms))\n"
            ),
            "drivers/soc/qcom/llcc-qcom.c": (
                "static const struct llcc_slice_config sun_data[] = {\n"
                "\t{LLCC_CPUSS,     1, 5120, 1, 0, 0xFFFFFFFF, 0, 0, 0, 0, 0, 1,\n"
                "\t\t\t\t\t\t1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0},\n"
                "\t{LLCC_MMUHWT,   18,  768, 1, 1, 0xFFFFFFFF, 0, 0, 0, 0, 0, 1,\n"
                "\t\t\t\t\t\t0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0},\n"
                "};\n"
            ),
            "drivers/hwtracing/coresight/coresight-funnel.c": (
                "\tdrvdata->pclk = coresight_get_enable_apb_pclk(dev);\n"
                "\tif (IS_ERR(drvdata->pclk))\n"
                "\t\treturn -ENODEV;\n"
                "static const struct dev_pm_ops funnel_dev_pm_ops = {\n"
                "\tSET_RUNTIME_PM_OPS(funnel_runtime_suspend, funnel_runtime_resume, NULL)\n"
                "};\n"
            ),
            "drivers/hwtracing/coresight/coresight-replicator.c": (
                "\tdrvdata->pclk = coresight_get_enable_apb_pclk(dev);\n"
                "\tif (IS_ERR(drvdata->pclk))\n"
                "\t\treturn -ENODEV;\n"
            ),
            "drivers/hwtracing/coresight/coresight-stm.c": (
                "\tdrvdata->pclk = coresight_get_enable_apb_pclk(dev);\n"
                "\tif (IS_ERR(drvdata->pclk))\n"
                "\t\treturn -ENODEV;\n"
            ),
            "drivers/regulator/rpmh-regulator.c": (
                "static struct platform_driver rpmh_regulator_driver = {\n"
                "\t\t.sync_state\t= regulator_proxy_consumer_sync_state,\n"
                "};\n"
            ),
            "drivers/soc/qcom/llcc_heuristics.c": (
                "#include <linux/of.h>\n"
                "static int qcom_llcc_set_params(struct scid_heuristics_params *param, u32 param_id)\n{\n"
                "\treturn ops->set_param(ph, param, SCID_HEURISTICS_SCMI_STR, param_id,\n"
                "\t\t\t\tsizeof(struct scid_heuristics_params));\n}\n"
                "\tplatform_set_drvdata(pdev, heuristics_data);\n\n\treturn 0;\n}\n\n"
                "static int heuristics_set_param_v2(void) { return 0; }\n"
                "static void heuristics_scid_remove(struct platform_device *pdev)\n{\n"
                "\tbool flag = false;\n}\n"
            ),
            "drivers/clk/qcom/gdsc.c": "\tif (sc->flags & ALWAYS_ON)\n\t\tsc->pd.flags |= GENPD_FLAG_ALWAYS_ON;\n",
            "drivers/remoteproc/qcom_q6v5_pas.c": (
                "\t\tif (!node) {\n"
                "\t\t\tdev_err(adsp->dev, \"missing shareable memory-region %d\\n\", offset);\n"
                "\t\t\treturn -EINVAL;\n"
                "\t\t}\n\n"
                "\t\tret = of_address_to_resource(node, 0, &r);\n"
                "\tfor (offset = 0; offset < adsp->region_assign_count; ++offset) {\n"
                "\t\tperm.vmid = QCOM_SCM_VMID_HLOS;\n"
            ),
            "drivers/input/misc/qcom-hv-haptics.c": (
                "#ifdef OPLUS_FEATURE_CHG_BASIC\n#undef dev_dbg\n#define dev_dbg dev_err\n#endif\n"
                "\t\tdev_err(chip->dev, \"aac fill time %d\\n\", fill);\n"
            ),
            "drivers/ufs/host/ufs-qcom.c": (
                "#include <linux/cpu.h>\n"
                "\t/* If device includes perf mask, enable dynamic irq affinity feature */\n"
                "\tif (host->perf_mask.bits[0])\n"
                "\t\thost->irq_affinity_support = true;\n"
                "\t\tif (ufs_qcom_partial_cpu_found(host))\n"
                "\t\t\tufs_qcom_update_esi_affinity_mask(host, num_cqs);\n\n"
                "\t\t/* Ensure the esi-mask only includes possible CPUs. */\n"
            ),
        })

    def test_apply_idempotent_and_v1_upgrade(self):
        for legacy in (False, True):
            with tempfile.TemporaryDirectory() as td:
                root = pathlib.Path(td)
                self._fixture(root, v1_legacy=legacy)
                r1 = run_opt("soc_fix.py", root)
                self.assertIn("soc_fix: 29 edits applied", r1.stdout)
                llcc_txt = (root / "drivers/soc/qcom/llcc-qcom.c").read_text()
                self.assertIn("0x7FFFFFFF, 0x80000000", llcc_txt)
                self.assertIn("op13 M33: LLCC v6 MMUHWT mru_uncap + vict_prio", llcc_txt)
                memlat_txt = (root / "drivers/soc/qcom/dcvs/memlat.c").read_text()
                self.assertIn("chaos_memlat_eff_sample_ms", memlat_txt)
                self.assertIn("6.18 shmem max_msg_size=104", (root / "drivers/firmware/arm_scmi/qcom_scmi_vendor.c").read_text())
                self.assertIn("WRITE_ONCE(chaos_llcc_kick_fn, chaos_llcc_apply_boost);", (root / "drivers/soc/qcom/llcc_heuristics.c").read_text())
                dcvs = (root / "drivers/soc/qcom/dcvs/dcvs.c").read_text()
                self.assertIn("chaos-soc dcvs v3 M18", dcvs)
                self.assertNotIn("proactive DDR/LLCC boost", dcvs)
                self.assertIn("WRITE_ONCE(chaos_dcvs_fp_kick_fn, chaos_dcvs_fp_apply);", dcvs)
                self.assertIn("op13 M18: cap bwmon secondary DDR spike", dcvs)
                funnel_txt = (root / "drivers/hwtracing/coresight/coresight-funnel.c").read_text()
                self.assertIn("AMBA bus already manages pcdev->pclk", funnel_txt)
                self.assertIn("SET_NOIRQ_SYSTEM_SLEEP_PM_OPS(pm_runtime_force_suspend, pm_runtime_force_resume)", funnel_txt)
                self.assertIn("AMBA bus already manages pcdev->pclk", (root / "drivers/hwtracing/coresight/coresight-stm.c").read_text())
                self.assertIn("op13_rpmh_regulator_sync_state", (root / "drivers/regulator/rpmh-regulator.c").read_text())
                self.assertIn("GENPD_FLAG_NO_STAY_ON", (root / "drivers/clk/qcom/gdsc.c").read_text())
                self.assertIn("of_device_is_available(node)", (root / "drivers/remoteproc/qcom_q6v5_pas.c").read_text())
                self.assertIn("dev_dbg(chip->dev,", (root / "drivers/input/misc/qcom-hv-haptics.c").read_text())
                ufs_txt = (root / "drivers/ufs/host/ufs-qcom.c").read_text()
                self.assertIn("op13 M22: keep UFS perf/def IRQ masks off nohz_full Prime cores", ufs_txt)
                self.assertIn("op13 M22: remap UFS MCQ ESI queues off nohz_full Prime cores", ufs_txt)

                r2 = run_opt("soc_fix.py", root)
                self.assertIn("soc_fix: 0 edits applied", r2.stdout)


class TestWaltChaosGate(unittest.TestCase):
    def test_walt_crlf_and_penalty(self):
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            walt = root / "walt"
            write_tree(walt, {
                "input-boost.c": (
                    "\tif (sched_boost_active) {\r\n\t\tsched_set_boost(0);\r\n\t\tsched_boost_active = false;\r\n\t}\r\n\r\n"
                    "\t/* Set the input_boost_min for all CPUs in the system */\r\n"
                    "static void inputboost_input_event(struct input_handle *handle,\r\n"
                    "\t\tunsigned int type, unsigned int code, int value)\r\n{\r\n\tu64 now;\r\n\tint cpu;\r\n\tint enabled = 0;\r\n\r\n"
                    "\tfor_each_possible_cpu(cpu) {\r\n"
                ),
                "walt_lb.c": (
                    "void walt_lb_tick(struct rq *rq)\n{\n"
                    "\tint prev_cpu = rq->cpu, new_cpu, ret, storage_balance = false;\n"
                    "\tstruct task_struct *p = rq->curr;\n\tunsigned long flags;\n"
                    "\tstruct walt_rq *prev_wrq = &per_cpu(walt_rq, cpu_of(rq));\n"
                    "\tstruct walt_task_struct *wts = (struct walt_task_struct *)android_task_vendor_data(p);\n\n"
                    "#if IS_ENABLED(CONFIG_OPLUS_FEATURE_FRAME_BOOST)\n\tbool need_up_migrate = false;\n#endif\n"
                    "#if IS_ENABLED(CONFIG_OPLUS_FEATURE_LOADBALANCE)\n"
                    "\tif (__oplus_newidle_balance(NULL, this_rq, rf, pulled_task, done))\n\t\treturn;\n#endif\n"
                    "\tif (unlikely(walt_disabled))\n\t\treturn;\n"
                    "static void walt_nohz_balancer_kick(void *unused, struct rq *rq,\n"
                    "\t\t\t\t    unsigned int *flags, int *done)\n{\n"
                    "\tif (unlikely(walt_disabled))\n\t\treturn;\n\t*done = 1;\n}\n"
                ),
                "walt.c": (
                    "static void walt_do_sched_yield(void *unused, struct rq *rq)\n{\n"
                    "\tstruct task_struct *curr = rq->curr;\n"
                    "\tstruct walt_task_struct *wts = (struct walt_task_struct *)android_task_vendor_data(curr);\n\n"
                    "\tif (unlikely(walt_disabled))\n\t\treturn;\n"
                    "\tif (!wrq->window_start || wts->mark_start == wallclock)\n\t\treturn;\n\n"
                    "\tif (unlikely(!raw_spin_is_locked(&rq->__lock))) {\n"
                    "\twalt_lb_tick(rq);\n\n\t/* IPC based smart FMAX */\n"
                ),
                "core_ctl.c": (
                    "void sbt_ctl_check(u32 wakeup_ctr_sum)\n{\n\tstatic int prev_is_sbt_windows;\n"
                    "\tnow_is_sbt = core_ctl_is_sbt(prev_is_sbt_windows, wakeup_ctr_sum);\n\tcpumask_t local_cpus;\n"
                ),
            })
            r1 = run_opt("walt_chaos_gate.py", walt)
            self.assertIn("walt: 9 fixes applied", r1.stdout)
            ib_bytes = (walt / "input-boost.c").read_bytes()
            self.assertIn(b"\r\n\tif (scx_enabled())\r\n", ib_bytes)
            r2 = run_opt("walt_chaos_gate.py", walt)
            self.assertIn("walt: 0 fixes applied", r2.stdout)

            pen = root / "penalty"
            write_tree(pen, {
                "penalty.c": "#include <linux/sched.h>\n\tstruct\ttask_struct *p = current;\n\tframe_time_ns_ = atomic64_read(&frame_time_ns);\n",
            })
            rp1 = run_opt("walt_chaos_gate.py", "--penalty", pen)
            self.assertIn("penalty: 2 fixes applied", rp1.stdout)
            rp2 = run_opt("walt_chaos_gate.py", "--penalty", pen)
            self.assertIn("penalty: 0 fixes applied", rp2.stdout)

            bad = run_opt("walt_chaos_gate.py", check=False)
            self.assertNotEqual(bad.returncode, 0)


class TestCommonFix(unittest.TestCase):
    def _fixture(self, root: pathlib.Path):
        write_tree(root, {
            "arch/arm64/kernel/cpufeature.c": "\t\tMIDR_ALL_VERSIONS(MIDR_AMPERE1A),\n\t\t{}\n\t};\n\n\t/* Does our cpu guarantee to never raise TLB conflict aborts? */\n",
            "mm/Makefile": "# op13 perf: -O3 (tools/perf_tune.py)\n",
            "mm/memcomp.c": "/* memcomp */\n",
            "arch/arm64/mm/Makefile": "# op13 perf: -O3 (tools/perf_tune.py)\n",
            "fs/file_table.c": (
                "\t\t.freeptr_offset = offsetof(struct file, f_freeptr),\n\t};\n\n"
                '\tfilp_cachep = kmem_cache_create("filp", sizeof(struct file), &args,\n'
                "\t\t\t\tSLAB_HWCACHE_ALIGN | SLAB_PANIC |\n\t\t\t\tSLAB_ACCOUNT | SLAB_TYPESAFE_BY_RCU);\n\n"
                "\targs.freeptr_offset = offsetof(struct backing_file, bf_freeptr);\n"
            ),
            "fs/dcache.c": "\tdentry_cache = KMEM_CACHE_USERCOPY(dentry,\n\t\tSLAB_RECLAIM_ACCOUNT|SLAB_PANIC|SLAB_ACCOUNT,\n\t\td_shortname.string);\n",
            "net/core/skbuff.c": (
                '\tnet_hotdata.skbuff_cache = kmem_cache_create_usercopy("skbuff_head_cache",\n'
                "\t\t\t\t\t      sizeof(struct sk_buff),\n\t\t\t\t\t      0,\n"
                "\t\t\t\t\t      SLAB_HWCACHE_ALIGN|SLAB_PANIC|\n\t\t\t\t\t\tFLAG_SKB_NO_MERGE,\n"
                "\t\t\t\t\t      offsetof(struct sk_buff, cb),\n\t\t\t\t\t      sizeof_field(struct sk_buff, cb),\n"
                "\t\t\t\t\t      NULL);\n"
            ),
            "mm/rmap.c": (
                "\tanon_vma_cachep = kmem_cache_create(\"anon_vma\", sizeof(struct anon_vma),\n"
                "\t\t\t0, SLAB_TYPESAFE_BY_RCU|SLAB_PANIC|SLAB_ACCOUNT,\n\t\t\tanon_vma_ctor);\n"
                "\tanon_vma_chain_cachep = KMEM_CACHE(anon_vma_chain,\n\t\t\tSLAB_PANIC|SLAB_ACCOUNT);\n"
            ),
            "mm/zsmalloc.c": (
                "static int create_cache(struct zs_pool *pool)\n{\n\tchar *name;\n\n"
                "\tname = kasprintf(GFP_KERNEL, \"zs_handle-%s\", pool->name);\n\tif (!name)\n\t\treturn -ENOMEM;\n"
                "\tpool->handle_cachep = kmem_cache_create(name, ZS_HANDLE_SIZE,\n\t\t\t\t\t\t0, 0, NULL);\n"
            ),
            "security/security.c": (
                "\t/*\n\t * Create any kmem_caches needed for blobs\n\t */\n\tif (blob_sizes.lbs_file)\n"
                "\t\tlsm_file_cache = kmem_cache_create(\"lsm_file_cache\",\n\t\t\t\t\t\t   blob_sizes.lbs_file, 0,\n\t\t\t\t\t\t   SLAB_PANIC, NULL);\n"
            ),
            "mm/vmalloc.c": (
                "void __init vmalloc_init(void)\n{\n\tstruct shrinker *vmap_node_shrinker;\n\tstruct vmap_area *va;\n"
                "\tstruct vmap_node *vn;\n\tstruct vm_struct *tmp;\n\tint i;\n\n"
                "\t/*\n\t * Create the cache for vmap_area objects.\n\t */\n\tvmap_area_cachep = KMEM_CACHE(vmap_area, SLAB_PANIC);\n"
                "static int __init set_nohugevmalloc(char *str)\n{\n\tvmap_allow_huge = false;\n\treturn 0;\n}\n"
                "early_param(\"nohugevmalloc\", set_nohugevmalloc);\n"
            ),
            "kernel/pid.c": (
                "void __init pid_idr_init(void)\n{\n\t/* Verify no one has done anything silly: */\n"
                "\tBUILD_BUG_ON(PID_MAX_LIMIT >= PIDNS_ADDING);\n\n"
                "\t/* bump default and minimum pid_max based on number of cpus */\n"
                "\tinit_pid_ns.pid_max = min(pid_max_max, max_t(int, init_pid_ns.pid_max,\n"
                "\t\t\t\t  PIDS_PER_CPU_DEFAULT * num_possible_cpus()));\n"
                "\tpid_max_min = max_t(int, pid_max_min,\n\t\t\t\tPIDS_PER_CPU_MIN * num_possible_cpus());\n"
                "\tpr_info(\"pid_max: default: %u minimum: %u\\n\", init_pid_ns.pid_max, pid_max_min);\n\n"
                "\tidr_init(&init_pid_ns.idr);\n\n"
                "\tinit_pid_ns.pid_cachep = kmem_cache_create(\"pid\",\n\t\t\tstruct_size_t(struct pid, numbers, 1),\n"
                "\t\t\t__alignof__(struct pid),\n\t\t\tSLAB_HWCACHE_ALIGN | SLAB_PANIC | SLAB_ACCOUNT,\n\t\t\tNULL);\n"
            ),
            "lib/radix-tree.c": (
                "\tint ret;\n\n\tBUILD_BUG_ON(RADIX_TREE_MAX_TAGS + __GFP_BITS_SHIFT > 32);\n"
                "\tBUILD_BUG_ON(ROOT_IS_IDR & ~GFP_ZONEMASK);\n\tBUILD_BUG_ON(XA_CHUNK_SIZE > 255);\n"
                "\tradix_tree_node_cachep = kmem_cache_create(\"radix_tree_node\",\n"
                "\t\t\tsizeof(struct radix_tree_node), 0,\n\t\t\tSLAB_PANIC | SLAB_RECLAIM_ACCOUNT,\n\t\t\tradix_tree_node_ctor);\n"
            ),
            "lib/stackdepot.c": (
                "static int __init disable_stack_depot(char *str)\n{\n\treturn kstrtobool(str, &stack_depot_disabled);\n}\n"
                "early_param(\"stack_depot_disable\", disable_stack_depot);\n"
            ),
            "include/asm-generic/vmlinux.lds.h": "\t\tTEXT_UNLIKELY\t\t\t\t\t\t\\\n\t\t. = ALIGN(PAGE_SIZE);\t\t\t\t\t\\\n\t\tTEXT_HOT\t\t\t\t\t\t\\\n",
            "drivers/android/binder.c": (
                "static __printf(2, 3) void binder_debug(int mask, const char *format, ...)\n{\n"
                "\tstruct va_format vaf;\n\tva_list args;\n\n\tif (binder_debug_mask & mask) {\n"
                "\t\tva_start(args, format);\n\t\tvaf.va = &args;\n\t\tvaf.fmt = format;\n"
                "\t\tpr_info_ratelimited(\"%pV\", &vaf);\n\t\tva_end(args);\n\t}\n}\n"
            ),
            "drivers/android/binder_alloc.c": (
                "#define binder_alloc_debug(mask, x...) \\\n\tdo { \\\n\t\tif (binder_alloc_debug_mask & mask) \\\n"
                "\t\t\tpr_info_ratelimited(x); \\\n\t} while (0)\n"
            ),
            "Makefile": "KBUILD_RUSTFLAGS += \\\n\t\t    -Zomit-crate-disambiguators=y \\\n\t\t    -Zomit-impl-disambiguators=y \\\n\t\t    -Cpanic=abort\n",
            "arch/arm64/Makefile": (
                "ifeq ($(call rustc-min-version, 108500),y)\n"
                "KBUILD_RUSTFLAGS += --target=aarch64-unknown-none-softfloat\nelse\n"
                "KBUILD_RUSTFLAGS += --target=aarch64-unknown-none -Ctarget-feature=\"-neon\"\nendif\n"
            ),
            "drivers/android/binder/Makefile": "obj-y += rust_binder_main.o\n",
            "rust/Makefile": "obj-y += kernel.o\n",
            "kernel/sched/cputime.c": (
                "\t\tif (vtime->state == VTIME_GUEST)\n\t\t\tgtime += vtime->gtime + vtime_delta(vtime);\n\n"
                "\t} while (read_seqcount_retry(&vtime->seqcount, seq));\n\n\treturn gtime;\n}\n"
                "\t\tif (vtime->state == VTIME_SYS)\n\t\t\t*stime += vtime->stime + delta;\n"
                "\t\telse\n\t\t\t*utime += vtime->utime + delta;\n"
                "\t} while (read_seqcount_retry(&vtime->seqcount, seq));\n\n\treturn ret;\n}\n"
            ),
            "drivers/nvmem/core.c": (
                "static int nvmem_reg_read(struct nvmem_device *nvmem, unsigned int offset, void *val, size_t bytes)\n{\n"
                "\tif (offset > nvmem->size || bytes > nvmem->size - offset)\n\t\treturn -ERANGE;\n\treturn 0;\n}\n"
                "static int nvmem_reg_write(struct nvmem_device *nvmem, unsigned int offset, void *val, size_t bytes)\n{\n"
                "\tif (offset > nvmem->size || bytes > nvmem->size - offset)\n\t\treturn -ERANGE;\n\treturn 0;\n}\n"
                "\t\t\tif (info.bit_offset >= BITS_PER_BYTE * info.bytes ||\n"
                "\t\t\t    info.nbits < 1 ||\n"
                "\t\t\t    info.bit_offset + info.nbits > BITS_PER_BYTE * info.bytes) {\n"
            ),
            "init/Kconfig": (
                "config AUDITSYSCALL\n\tdef_bool y\n\tdepends on AUDIT && HAVE_ARCH_AUDITSYSCALL\n\tselect FSNOTIFY\n"
            ),
        })

    def test_all_edits_and_idempotency(self):
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._fixture(root)
            r1 = run_opt("common_fix.py", root)
            self.assertIn("common_fix: 26 changes", r1.stdout)
            nvmem_txt = (root / "drivers/nvmem/core.c").read_text()
            self.assertIn("op13: bits past reg", nvmem_txt)
            self.assertEqual(nvmem_txt.count("if (nvmem->size && (offset > nvmem->size || bytes > nvmem->size - offset))"), 2)
            self.assertIn('bool "Enable system-call auditing support"', (root / "init/Kconfig").read_text())
            cputime = (root / "kernel/sched/cputime.c").read_text()
            self.assertIn("EXPORT_SYMBOL_GPL(task_cputime);", cputime)
            self.assertIn("EXPORT_SYMBOL_GPL(task_gtime);", cputime)
            self.assertIn("CFLAGS_memcomp.o += -O3 -mno-global-merge", (root / "mm/Makefile").read_text())
            self.assertNotIn("-Zomit-crate-disambiguators=y", (root / "Makefile").read_text())
            self.assertIn("-Ctarget-cpu=oryon-1", (root / "arch/arm64/Makefile").read_text())
            self.assertIn("ALIGN(SZ_2M)", (root / "include/asm-generic/vmlinux.lds.h").read_text())
            r2 = run_opt("common_fix.py", root)
            self.assertIn("common_fix: 0 changes", r2.stdout)


class TestVendorFix(unittest.TestCase):
    def _fixture(self, root: pathlib.Path):
        write_tree(root, {
            "vendor/qcom/opensource/graphics-kernel/governor_msm_adreno_tz.c": (
                "#include \"msm_adreno_devfreq.h\"\n"
                "#define CEILING\t\t\t50000\n"
                "\t/*\n"
                "\t * If there is an extended block of busy processing,\n"
                "\t * increase frequency.  Otherwise run the normal algorithm.\n"
                "\t */\n"
                "\tif (!priv->disable_busy_time_burst &&\n"
                "\t\t\tpriv->bin.busy_time > CEILING) {\n"
                "\tif ((stats->total_time == 0) ||\n\t\t(priv->bin.total_time < FLOOR) ||\n"
                "\t\t(unsigned int) priv->bin.busy_time < MIN_BUSY) {\n\t\treturn 0;\n\t}\n"
                "\tif (val) {\n\t\tlevel += val;\n\t\tlevel = max(level, 0);\n\t\tlevel = min_t(int, level, devfreq->profile->max_state - 1);\n\t}\n"
                "\tpriv->bin.total_time = 0;\n\tpriv->bin.busy_time = 0;\n\treturn 0;\n}\n\n"
                "static int tz_handler(void) { return 0; }\n"
            ),
            "vendor/qcom/opensource/graphics-kernel/adreno_gen8_rpmh.c": (
                "#include \"kgsl_device.h\"\n"
                "\t/* Fill the vlvl tables. GMU power levels are in ascending order */\n"
                "\tfor (i = 1; i < table->gpu_level_num; i++) {\n"
                "\t\tvlvl_tbl[i] = pwr->pwrlevels[pwr->num_pwrlevels - i].voltage_level;\n"
                "\t\tcx_vlvl_tbl[i] = pwr->pwrlevels[pwr->num_pwrlevels - i].cx_level;\n"
                "\t}\n"
                "\t/* Populate DCVS table with all the votes */\n"
                "\tfor (i = 1; i < table->gpu_level_num; i++) {\n"
                "\t\ttable->gx_votes[i].freq = pwr->pwrlevels[pwr->num_pwrlevels - i].gpu_freq / 1000;\n"
                "\t\ttable->gx_votes[i].vote = gx_votes[i];\n"
                "\t\ttable->gx_votes[i].dep_vote = dep_votes[i];\n"
                "\t}\n"
                "\tret = build_bw_table(adreno_dev);\n"
                "\tif (ret)\n"
                "\t\tdev_err(adreno_dev->dev.dev, \"Failed to build bw table\\n\");\n\n"
                "\treturn ret;\n"
                "}\n"
            ),
            "vendor/qcom/opensource/graphics-kernel/adreno_gen8_hfi.c": (
                "int gen8_hfi_send_gpu_perf_table(struct adreno_device *adreno_dev)\n{\n"
                "\t/* Already setup, so just send cmd */\n"
                "\tif (cmd->hdr)\n"
                "\tresult = gen8_hfi_send_gpu_perf_table(adreno_dev);\n"
                "\tif (result)\n"
                "\t\tgoto err;\n"
            ),
            "vendor/qcom/opensource/graphics-kernel/adreno_gen8_hwsched.c": (
                "\treq.freq = gmu->dcvs_table.gpu_level_num - pwr->default_pwrlevel - 1;\n"
                "\tif (gpu_pwrlevel < table->gpu_level_num - 1)\n"
                "\t\treq.freq = table->gpu_level_num - gpu_pwrlevel - 1;\n"
                "\t/*\n"
                "\t * When we reset, we want to coldboot incase any scratch corruption\n"
                "\t * has occurred before we faulted.\n"
                "\t */\n"
                "\tgmu_core_mark_for_coldboot(KGSL_DEVICE(adreno_dev));\n"
            ),
            "vendor/qcom/opensource/graphics-kernel/adreno_gen8_hwsched_hfi.c": (
                "int gen8_hwsched_set_gmu_based_dcvs_value(struct adreno_device *adreno_dev, u32 type,\n"
                "\t\tu32 subtype, u32 val, bool default_vote)\n"
                "{\n"
                "\tint ret;\n"
                "\treturn 0;\n"
                "}\n"
                "void gen8_hwsched_set_tuning_attrs(struct adreno_device *adreno_dev, u32 type,\n"
                "\t\tu32 subtype, u32 val)\n"
                "{\n"
                "\tstruct adreno_hwsched *hwsched = &adreno_dev->hwsched;\n"
                "\tint ret;\n"
                "\tu32 data = GPU_DCVS_TUNING_INVALID_VALUE;\n"
                "}\n"
                "void gen8_hwsched_hfi_get_dcvs_tuning_attrs(struct adreno_device *adreno_dev,\n"
                "\tu32 subtype, u32 *data)\n"
                "{\n"
                "\tstruct hfi_get_value_cmd cmd;\n"
                "\tstruct device *gmu_pdev_dev = GMU_PDEV_DEV(KGSL_DEVICE(adreno_dev));\n"
                "\tstruct gen8_gmu_device *gmu = to_gen8_gmu(adreno_dev);\n"
                "\tstruct gen8_hwsched_hfi *hfi = to_gen8_hwsched_hfi(adreno_dev);\n"
                "\tstruct pending_cmd pending_ack;\n"
                "\tu32 seqnum;\n"
                "\tu32 num_values;\n"
                "\tu32 total_dwords;\n"
                "\tu32 hdr_size_in_dwords = 2;\n"
                "\tint ret;\n"
                "}\n"
            ),
            "vendor/qcom/opensource/graphics-kernel/adreno_gen8_gmu.c": (
                "\tint perf_idx = gmu->dcvs_table.gpu_level_num -\n"
                "\t\t\tpwr->default_pwrlevel - 1;\n"
                "\tif (gpu_pwrlevel < table->gpu_level_num - 1)\n"
                "\t\treq.freq = table->gpu_level_num - gpu_pwrlevel - 1;\n"
                "\t\tWARN(1, \"OOB request %s timed out\\n\", oob_to_str(req));\n"
                "\t\tret = -ETIMEDOUT;\n"
            ),
            "vendor/qcom/opensource/graphics-kernel/kgsl.c": (
                "#include \"kgsl_pool.h\"\n"
                "\ttype = _process_command_input(device, param->flags, param->numcmds,\n"
                "\t\t\tparam->numobjs, param->numsyncs);\n"
                "\tif (!type)\n"
                "\t\treturn -EINVAL;\n\n"
                "\tcontext = kgsl_context_get_owner(dev_priv, param->context_id);\n"
                "\tif (context == NULL)\n"
                "\t\treturn -EINVAL;\n\n"
                "\tif (type & SYNCOBJ_TYPE) {\n"
                "\tINIT_WORK(&device->work_period_ws, _log_gpu_work_events);\n"
                "void kgsl_device_platform_remove(struct kgsl_device *device)\n{\n"
            ),
            "vendor/qcom/opensource/graphics-kernel/adreno_sysfs.c": (
                "static DEVICE_ATTR_RO(gpufault_procs);\n"
                "\t&dev_attr_gpufault_procs.attr,\n"
            ),
            "vendor/qcom/opensource/graphics-kernel/adreno_hwsched.c": (
                "#include <linux/sched/clock.h>\n"
                "static void adreno_hwsched_issuecmds(struct adreno_device *adreno_dev)\n"
                "{\n"
                "\tstruct adreno_hwsched *hwsched = &adreno_dev->hwsched;\n"
                "\tstruct kgsl_device *device = KGSL_DEVICE(adreno_dev);\n\n"
                "\tspin_lock(&device->submit_lock);\n"
                "\t/* If GPU state is not ACTIVE, schedule the work for later */\n"
                "\tif (device->skip_inline_submit) {\n"
                "\t\tspin_unlock(&device->submit_lock);\n"
                "\t\tgoto done;\n"
                "\t}\n"
                "\tdevice->submit_now++;\n"
                "\tspin_unlock(&device->submit_lock);\n\n"
                "\t/* If the dispatcher is busy then schedule the work for later */\n"
                "\tif (!mutex_trylock(&hwsched->mutex)) {\n"
                "\t\t_decrement_submit_now(device);\n"
                "\t\tgoto done;\n"
                "\t}\n\n"
                "\tif (!adreno_gpu_fault(adreno_dev))\n"
                "\t\thwsched_issuecmds(adreno_dev);\n\n"
                "\tif (hwsched->inflight > 0) {\n"
                "\t\tkgsl_mutex_lock(&device->mutex);\n"
                "\t\tkgsl_pwrscale_update(device);\n"
                "\t\tkgsl_start_idle_timer(device);\n"
                "\t\tkgsl_mutex_unlock(&device->mutex);\n"
                "\t}\n\n"
                "\tmutex_unlock(&hwsched->mutex);\n"
                "\t_decrement_submit_now(device);\n"
                "\treturn;\n\n"
                "done:\n"
                "\tadreno_scheduler_queue(adreno_dev);\n"
                "}\n"
                "static ADRENO_SYSFS_BOOL(ft_long_ib_detect);\n"
                "\t&adreno_attr_ft_long_ib_detect.attr.attr,\n"
                "\tif (hwsched->inflight == 0) {\n"
                "\t\thwsched_power_down(adreno_dev);\n"
                "\t} else {\n"
                "\t\tkgsl_mutex_lock(&device->mutex);\n"
                "\t\tkgsl_pwrscale_update(device);\n"
                "\t\tkgsl_start_idle_timer(device);\n"
                "\t\tkgsl_mutex_unlock(&device->mutex);\n"
                "\t}\n"
                "\tsched_set_fifo(adreno_dev->scheduler_worker->task);\n"
            ),
            "vendor/oplus/kernel/synchronize/sched_assist_locking.c": (
                "#include <trace/hooks/sched.h>\n"
                "static void check_preempt_tick_locking(void *unused, struct cfs_rq *cfs_rq, struct sched_entity *curr)\n{\n"
                "\tstruct task_struct *curr_task = entity_is_task(curr) ? task_of(curr) : NULL;\n"
                "\tstruct oplus_task_struct *ots;\n}\n"
                "static void update_locking_time(unsigned long time, bool in_cs)\n{\n\tstruct oplus_task_struct *ots;\n}\n"
                "static int register_dstate_opt_vendor_hooks(void)\n{\n\tint ret = 0;\n\n"
                "\tREGISTER_TRACE(android_vh_record_mutex_lock_starttime, record_mutex_lock_starttime_handler, NULL, out);\n"
                "\tREGISTER_TRACE(android_vh_record_rtmutex_lock_starttime, record_rtmutex_lock_starttime_handler, NULL, out1);\n"
                "\tREGISTER_TRACE(android_vh_record_rwsem_lock_starttime, record_rwsem_lock_starttime_handler, NULL, out2);\n\n"
                "#ifdef CONFIG_PCPU_RWSEM_LOCKING_PROTECT\n"
                "\tREGISTER_TRACE(android_vh_record_pcpu_rwsem_starttime, record_pcprwsem_starttime_handler, NULL, out3);\n"
                "\tREGISTER_TRACE(android_vh_percpu_rwsem_wq_add, percpu_rwsem_wq_add_handler, NULL, out4);\n"
                "#endif\n\n"
                "\tREGISTER_TRACE(android_vh_alter_rwsem_list_add, android_vh_alter_rwsem_list_add_handler, NULL, out5);\n"
                "\tREGISTER_TRACE(android_vh_mutex_wait_start, android_vh_mutex_wait_start_handler, NULL, out5);\n"
                "\tREGISTER_TRACE(android_vh_rtmutex_wait_start, android_vh_rtmutex_wait_start_handler, NULL, out5);\n\n"
                "#ifndef CONFIG_LOCKING_ENTITY_ELIGIBLE\n"
                "\tREGISTER_TRACE(android_rvh_entity_tick, check_preempt_tick_locking, NULL, out6);\n"
                "#endif\n\n"
                "\treturn ret;\n\n"
                "#ifndef CONFIG_LOCKING_ENTITY_ELIGIBLE\n"
                "out6:\n"
                "\tunregister_trace_android_vh_rtmutex_wait_start(\n"
                "\t\t\t\tandroid_vh_rtmutex_wait_start_handler, NULL);\n"
                "\tunregister_trace_android_vh_mutex_wait_start(\n"
                "\t\t\t\t\tandroid_vh_mutex_wait_start_handler, NULL);\n"
                "\tunregister_trace_android_vh_alter_rwsem_list_add(\n"
                "\t\t\t\t\tandroid_vh_alter_rwsem_list_add_handler, NULL);\n"
                "#endif\n"
                "out5:\n"
                "#ifdef CONFIG_PCPU_RWSEM_LOCKING_PROTECT\n"
                "\tunregister_trace_android_vh_percpu_rwsem_wq_add(\n"
                "\t\t\t\t\tpercpu_rwsem_wq_add_handler, NULL);\n"
                "out4:\n"
                "\tunregister_trace_android_vh_record_pcpu_rwsem_starttime(\n"
                "\t\t\t\trecord_pcprwsem_starttime_handler, NULL);\n"
                "out3:\n"
                "#endif\n"
                "\tunregister_trace_android_vh_record_rwsem_lock_starttime(\n"
                "\t\t\t\trecord_rwsem_lock_starttime_handler, NULL);\n"
                "out2:\n"
                "\tunregister_trace_android_vh_record_rtmutex_lock_starttime(\n"
                "\t\t\t\trecord_rtmutex_lock_starttime_handler, NULL);\n"
                "out1:\n"
                "\tunregister_trace_android_vh_record_mutex_lock_starttime(\n"
                "\t\t\t\trecord_mutex_lock_starttime_handler, NULL);\n"
                "out:\n"
                "\treturn ret;\n}\n"
                "int sched_assist_locking_init(void)\n{\n"
                "\tret = register_dstate_opt_vendor_hooks();\n"
                "\tif (ret != 0)\n"
                "\t\treturn ret;\n\n"
                "\tpr_info(\"%s succeed!\\n\", __func__);\n"
                "\treturn 0;\n}\n\n"
                "void sched_assist_locking_exit(void)\n{\n"
                "\tunregister_dstate_opt_vendor_hooks();\n"
                "\tpr_info(\"%s exit init succeed!\\n\", __func__);\n}\n"
            ),
            "vendor/qcom/opensource/mm-drivers/config/kalamammdrivers.conf": (
                "export CONFIG_QTI_HW_FENCE=y\nexport CONFIG_QTI_HFI_CORE=y\n"
            ),
            "vendor/qcom/opensource/mm-drivers/config/kalamammdriversconf.h": (
                "#define CONFIG_QTI_HW_FENCE 1\n#define CONFIG_QTI_HFI_CORE 1\n"
            ),
            "vendor/qcom/opensource/mm-drivers/hw_fence/Kbuild": (
                "msm_hw_fence-$(CONFIG_DEBUG_FS) += src/hw_fence_ioctl.o\n"
            ),
            "vendor/qcom/opensource/mm-drivers/hw_fence/src/hw_fence_drv_utils.c": (
                "\twhile (drv_data->has_soccp) {\n"
                "\t\twait_event(drv_data->soccp_wait_queue,\n"
                "\t\t\tatomic_read(&drv_data->signaled_clients_mask) != 0);\n"
                "\t}\n"
            ),
            "vendor/qcom/opensource/synx-kernel/msm/Kbuild": (
                "ifeq ($(CONFIG_ARCH_SUN), y)\n"
                "$(info within KBUILD file CONFIG_ARCH_PINEAPPLE = $(CONFIG_ARCH_SUN))\n"
                "# include $(SYNX_ROOT)/config/sun.mk\n"
                "KBUILD_CPPFLAGS += -DCONFIG_SYNX_SUN=1\n"
                "ccflags-y += -DCONFIG_SYNX_SUN=1\n"
                "endif\n"
            ),
            "vendor/oplus/kernel/mm/mm_osvelte/lowmem-dbg.c": (
                "static int iter_ashmem(const void *p, struct file *file, unsigned fd)\n{\n"
                "\tstruct files_acct *acct = (struct files_acct*)p;\n\tstruct ashmem_area *asma;\n\n"
                "\tif (!file || !file->private_data || !is_ashmem_file(file))\n\t\treturn 0;\n\n"
                "\tasma = file->private_data;\n\tif (!asma->size || !asma->file)\n\t\treturn 0;\n\n"
                "\tif (acct->show) {\n\t\tosvelte_info(\"inode: %8ld sz: %8zu name: %s\",\n"
                "\t\t\t     file_inode(asma->file)->i_ino, asma->size / SZ_1K,\n"
                "\t\t\t     asma->name[ASHMEM_NAME_PREFIX_LEN] != '\\0' ?\n"
                "\t\t\t     asma->name + ASHMEM_NAME_PREFIX_LEN : ASHMEM_NAME_DEF);\n\t\treturn 0;\n\t}\n\n"
                "\tacct->sz += asma->size;\n\treturn 0;\n}\n"
            ),
            "vendor/oplus/kernel/mm/mm_osvelte/proc-memstat.c": (
                "#ifdef CONFIG_ASHMEM\n\tif (is_ashmem_file(file)) {\n\t\tstruct ashmem_area *ashmem_data = file->private_data;\n\n"
                "\t\tif (ashmem_data->file && ashmem_data->size)\n\t\t\tms->ashmem += SIZE_TO_PAGES(ashmem_data->size);\n\t\treturn 0;\n\t}\n#endif /* CONFIG_ASHMEM */\n"
            ),
            "vendor/oplus/kernel/cpu/cpufreq_bouncing/cpufreq_bouncing.c": (
                "#include <linux/cpufreq_bouncing.h>\n"
                "\tif (unlikely(!cb))\n\t\treturn;\n\n\t/* check isolated status */\n"
                "#if IS_ENABLED(CONFIG_OPLUS_FEATURE_CEILING_FREE)\n\tif (atomic_read(&is_cb_ceiling_free))\n"
                "\t\ttarget = FREQ_QOS_MAX_DEFAULT_VALUE;\n#endif\n\n\tif (freq_qos_update_request(&cb->qos_req, target) < 0)\n"
                "static int __init cb_init(void)\n{\n\tint ret = 0;\n\n\tinit_complete = false;\n"
                "\tret = cpufreq_register_notifier(&cpufreq_bouncing_register_notifier,\n\t\t\t\t\tCPUFREQ_POLICY_NOTIFIER);\n"
                "\tif (ret) {\n\t\tpr_info(\"cpufreq_bouncing register failed!\\n\");\n\t\treturn -EINVAL;\n\t}\n"
                "\tpr_info(\"cpufreq bouncing init\\n\");\n\n\treturn 0;\n}\n\n"
                "static void __exit cb_exit(void)\n{\n\tinit_complete = false;\n"
                "\tcpufreq_unregister_notifier(&cpufreq_bouncing_register_notifier,\n\t\t\t\t\tCPUFREQ_POLICY_NOTIFIER);\n"
                "\tpr_info(\"cpufreq bouncing exit\\n\");\n}\n"
            ),
            "vendor/oplus/kernel/cpu/sched/frame_boost/frame_group.c": (
                "static inline void cpufreq_update_util_wrap(struct rq *rq, unsigned int flags)\n"
                "{\n\tunsigned long lock_flags;\n\n\traw_spin_lock_irqsave(&freq_protect_lock, lock_flags);\n"
                "\tcpufreq_update_util(rq, flags);\n\traw_spin_unlock_irqrestore(&freq_protect_lock, lock_flags);\n}\n"
                "\tint sf_freq_gpu = 0, sf_freq_nongpu = 0, sf_migr_gpu = 0, sf_migr_nongpu = 0;\n\n"
                "\tif (!__frame_boost_enabled())\n\t\treturn false;\n\n#if IS_ENABLED(CONFIG_OPLUS_FEATURE_SCHED_CFBT)\n"
                "\trcu_read_lock();\n\tif (need_update_prev_freq) {\n\t\trq = cpu_rq(prev_cpu);\n"
                "\t\tif (fbg_hook.update_freq)\n\t\t\tfbg_hook.update_freq(rq, SCHED_CPUFREQ_DEF_FRAMEBOOST);\n"
                "\t\telse\n\t\t\tcpufreq_update_util_wrap(rq, SCHED_CPUFREQ_DEF_FRAMEBOOST);\n\t}\n\n"
                "\tif (need_update_next_freq) {\n\t\trq = cpu_rq(next_cpu);\n"
                "\t\tif (fbg_hook.update_freq)\n\t\t\tfbg_hook.update_freq(rq, SCHED_CPUFREQ_DEF_FRAMEBOOST);\n"
                "\t\telse\n\t\t\tcpufreq_update_util_wrap(rq, SCHED_CPUFREQ_DEF_FRAMEBOOST);\n\t}\n\trcu_read_unlock();\n"
                "\tif (need_update) {\n\t\trq = task_rq(tsk);\n\t\tif (fbg_hook.update_freq)\n"
                "\t\t\tfbg_hook.update_freq(rq, SCHED_CPUFREQ_SF_FRAMEBOOST);\n\t\telse\n"
                "\t\t\tcpufreq_update_util_wrap(rq, SCHED_CPUFREQ_SF_FRAMEBOOST);\n\t}\n"
                "\traw_spin_unlock_irqrestore(&grp->lock, flags);\n\n\trq = task_rq(tsk);\n"
                "\tif (fbg_hook.update_freq)\n\t\tfbg_hook.update_freq(rq, SCHED_CPUFREQ_IMS_FRAMEBOOST);\n"
                "\telse\n\t\tcpufreq_update_util_wrap(rq, SCHED_CPUFREQ_IMS_FRAMEBOOST);\n"
                "\tif (unlikely(fbg_hook.update_freq == NULL))\n\t\treturn;\n\n\tif (fbg_is_ed_task(next, fbg_wall_clock)) {\n"
                "int frame_group_init(void)\n{\n\tif (!build_clusters()) {\n\t\tret = -1;\n"
                "\t\tofb_err(\"failed to build sched cluster\\n\");\n\t\tgoto out;\n\t}\n}\n"
            ),
            "vendor/oplus/kernel/cpu/sched/frame_boost/cfbt_boost.c": (
                "inline void notify_update_freq(void)\n{\n\tstruct oplus_sched_cluster *cluster;\n\tint cpu;\n"
                "\tstruct rq *rq = NULL;\n\n\trcu_read_lock();\n"
                "bool cfbt_select_task_rq(struct task_struct *p, int *target_cpu)\n{\n\tstruct oplus_task_struct *ots;\n"
                "\tint orig_cls_id = -1;\n\tint cpu;\n\tstruct oplus_sched_cluster *cluster;\n\tstruct rq *rq;\n\n\tif (!is_cfbt_enabled())\n"
            ),
            "vendor/oplus/kernel/cpu/sched/sched_assist/sa_balance.c": (
                "bool __oplus_tick_balance(void *data, struct rq *rq)\n{\n\tif (unlikely(!lb_enable))\n\t\treturn false;\n"
                "\tif (unlikely(!lb_enable))\n\t\treturn false;\n\t/*\n\t * Do not pull tasks towards unavailable cpus.\n"
            ),
            "vendor/oplus/kernel/cpu/sched/sched_assist/sa_fair.c": (
                "\tif (unlikely(!global_sched_assist_enabled))\n\t\treturn;\n\n\tspin_lock_irqsave(orq->ux_list_lock, irqflag);\n"
                "\t/* this cpu is running in this function, no rcu primitives needed*/\n\tcurr = rq->curr;\n"
                "void android_rvh_can_migrate_task_handler(void *unused, struct task_struct *p, int dst_cpu, int *can_migrate)\n{\n"
                "\tif (should_ux_task_skip_cpu(p, dst_cpu))\n"
            ),
            "vendor/oplus/kernel/cpu/sched/sched_assist/sched_assist.c": (
                "#include \"sa_common.h\"\n\tux_debug(\"sched assist init succeed!\\n\");\n\treturn 0;\n"
            ),
            "vendor/qcom/opensource/wlan/qcacld-3.0/core/hdd/inc/wlan_hdd_main.h": (
                "#else\nstatic inline void hdd_wiphy_lock(struct wiphy *wiphy, struct wireless_dev *dev_ptr)\n"
                "{\n\twiphy_lock(wiphy);\n}\n\n"
                "static inline void hdd_wiphy_unlock(struct wiphy *wiphy, struct wireless_dev *dev_ptr)\n"
                "{\n\twiphy_unlock(wiphy);\n}\n#endif\n"
            ),
            "vendor/qcom/opensource/dataipa/drivers/platform/msm/gsi/gsi.c": (
                "\t\tgsi_dump_ch_info(chan_hdl);\n\t\tGSI_ASSERT();\n\t}\n\n\tGSIDBG(\"GSI Channel=%lu Start success\\n\", chan_hdl);\n"
            ),
            "vendor/oplus/kernel/charger/v2/charger_ic/oplus_hal_adsp.c": (
                "#define MODEL_DEBUG_BOARD\t\"Debug_Board\"\nstatic void handle_message(struct battery_chg_dev *bcdev, void *data,\n"
                "\tcase BC_USB_STATUS_GET:\n\t\tpst = &bcdev->psy_list[PSY_TYPE_USB];\n"
                "\t\tif (validate_message(bcdev, resp_msg, len) &&\n\t\t    resp_msg->property_id < pst->prop_count) {\n"
                "\t\t\tpst->prop[resp_msg->property_id] = resp_msg->value;\n"
                "\tcase OPLUS_OPCODE_GET_REQ:\n\t\tpst = &bcdev->oplus_psy;\n"
                "\t\tif (validate_message(bcdev, resp_msg, len) &&\n\t\t    resp_msg->property_id < pst->prop_count) {\n"
                "\t\t\tpst->prop[resp_msg->property_id] = resp_msg->value;\n"
            ),
            "vendor/qcom/opensource/securemsm-kernel/smcinvoke/compat/smcinvoke.c": (
                "pr_err(\"%s: invalid scenario\\n\", __func__);\n"
            ),
            "vendor/oplus/kernel/synchronize/futex.c": (
                "\tstruct sched_entity *se;\n"
                "\tstruct rq *rq;\n"
                "\tstruct rq_flags rf;\n"
                "\tstruct futex_q *this, *next, *cur;\n"
                "\tstruct task_struct *first_normal_waiter = NULL;\n"
                "\tu64 sleep_start, delta;\n"
                "\tint prio;\n"
                "\tstruct oplus_task_struct *ots;\n"
                "\tstruct sched_statistics *se_stst;\n"
                "\trq = task_rq_lock(first_normal_waiter, &rf);\n"
                "\tse = &first_normal_waiter->se;\n"
                "\tse_stst = __schedstats_from_se(se);\n"
                "\tsleep_start = se_stst->sleep_start;\n\n"
                "\tif (sleep_start) {\n"
                "\t\tupdate_rq_clock(rq);\n"
                "\t\tdelta = rq_clock(rq) - sleep_start;\n\n"
                "\t\tif ((s64)delta < 0)\n"
                "\t\t\tdelta = 0;\n\n"
                "\t\tif (delta > FUTEX_WAITER_TOLERATE_THRESHOLD) {\n"
                "\t\t\tcond_trace_printk(locking_opt_debug(LK_DEBUG_FTRACE),\n"
                "\t\t\t\t\"futex waiter(comm=%-12s pid=%d tgid=%d sleep_start=%llu) has blocked too long(%llu ns), do not rob it, please\\n\",\n"
                "\t\t\t\tfirst_normal_waiter->comm, first_normal_waiter->pid,\n"
                "\t\t\t\tfirst_normal_waiter->tgid, sleep_start, delta);\n"
                "\t\t\ttask_rq_unlock(rq, first_normal_waiter, &rf);\n"
                "\t\t\treturn;\n"
                "\t\t}\n"
                "\t}\n"
                "\ttask_rq_unlock(rq, first_normal_waiter, &rf);\n"
            ),
            "vendor/qcom/opensource/display-drivers/msm/msm_drv.c": (
                "#include <linux/kthread.h>\n"
                "\tparam.sched_priority = 16;\n"
                "\tret = sched_setscheduler(task, SCHED_FIFO, &param);\n"
                "\tif (ret)\n"
                "\t\tpr_warn(\"pid:%d name:%s priority update failed: %d\\n\",\n"
                "\t\t\tcurrent->tgid, task->comm, ret);\n"
                "}\n"
            ),
            "vendor/qcom/opensource/display-drivers/msm/sde/sde_crtc.c": (
                "#include <linux/ktime.h>\n"
                "\tfevent->event = event;\n"
                "\tfevent->ts = ts;\n"
                "\tfevent->crtc = crtc;\n"
                "\tfevent->connector = cb_data->connector;\n"
                "\tkthread_queue_work(&priv->event_thread[crtc_id].worker, &fevent->work);\n"
            ),
            "vendor/qcom/opensource/display-drivers/msm/sde/sde_fence.c": (
                "#include <linux/file.h>\n"
                "\t_sde_fence_trigger(ctx, (fence_event == SDE_FENCE_SIGNAL_ERROR), ts);\n"
                "}\n"
            ),
            "vendor/qcom/opensource/camera-kernel/drivers/oplus/cam_sensor_module/cam_module_utils/cam_trace_custom.c": (
                "#include \"cam_trace_custom.h\"\n"
                "EXPORT_SYMBOL(__traceiter_cam_tracing_mark_write);\n\n"
                "EXPORT_SYMBOL(__tracepoint_cam_tracing_mark_write);\n"
            ),
        })

    def test_all_fixes_only_if_present_and_idempotency(self):
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            self._fixture(root)
            r_only = run_opt("vendor_fix.py", "--only", "smcinvoke", root)
            self.assertIn("vendor_fix: 1 fixes applied", r_only.stdout)
            r1 = run_opt("vendor_fix.py", root)
            self.assertIn("vendor_fix: 80 fixes applied", r1.stdout)
            r2 = run_opt("vendor_fix.py", root)
            self.assertIn("vendor_fix: 0 fixes applied", r2.stdout)
            hwsched_hfi_txt = (root / "vendor/qcom/opensource/graphics-kernel/adreno_gen8_hwsched_hfi.c").read_text()
            self.assertEqual(hwsched_hfi_txt.count("if (KGSL_DEVICE(adreno_dev)->host_based_dcvs)"), 3)
            self.assertIn("SM8750 gen80000_gmu.bin rejects HFI_VALUE_DCVS_TUNING_PARAM", hwsched_hfi_txt)
            self.assertIn("CONFIG_QTI_HW_FENCE_USE_SYNX=y", (root / "vendor/qcom/opensource/mm-drivers/config/kalamammdrivers.conf").read_text())
            self.assertIn("CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT=y", (root / "vendor/qcom/opensource/mm-drivers/config/kalamammdrivers.conf").read_text())
            self.assertIn("CONFIG_QTI_HW_FENCE_USE_SYNX 1", (root / "vendor/qcom/opensource/mm-drivers/config/kalamammdriversconf.h").read_text())
            self.assertIn("CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT 1", (root / "vendor/qcom/opensource/mm-drivers/config/kalamammdriversconf.h").read_text())
            self.assertIn("wait_event_idle(drv_data->soccp_wait_queue", (root / "vendor/qcom/opensource/mm-drivers/hw_fence/src/hw_fence_drv_utils.c").read_text())
            self.assertIn("msm_hw_fence_synx_translation.o", (root / "vendor/qcom/opensource/mm-drivers/hw_fence/Kbuild").read_text())
            self.assertIn("-DCONFIG_QTI_HW_FENCE=1", (root / "vendor/qcom/opensource/synx-kernel/msm/Kbuild").read_text())
            lock_txt = (root / "vendor/oplus/kernel/synchronize/sched_assist_locking.c").read_text()
            self.assertIn("chaos_dstate_hooks_work_fn", lock_txt)
            self.assertIn("chaos-gate: sched_assist_locking tick", lock_txt)
            hw_txt = (root / "vendor/qcom/opensource/graphics-kernel/adreno_hwsched.c").read_text()
            self.assertIn("chaos_hwsched_need_housekeep", hw_txt)
            self.assertIn("op13 M30: pin RT kgsl_hwsched kthread", hw_txt)
            rpmh_txt = (root / "vendor/qcom/opensource/graphics-kernel/adreno_gen8_rpmh.c").read_text()
            self.assertIn("chaos_uv_rebuild_acd_table", rpmh_txt)
            self.assertIn("chaos_gpu_pwrlevel_to_gmu_idx", rpmh_txt)
            self.assertIn("shadow_strict ", rpmh_txt)
            kgsl_txt = (root / "vendor/qcom/opensource/graphics-kernel/kgsl.c").read_text()
            self.assertIn("chaos_causal_on_gpu_submit", kgsl_txt)
            self.assertIn("chaos_kgsl_prewake_fn", kgsl_txt)
            self.assertIn("op13 M22: pin crtc_commit/crtc_event RT kthreads", (root / "vendor/qcom/opensource/display-drivers/msm/msm_drv.c").read_text())
            self.assertIn("op13 M22: zero-BPF-hop DPU frame-done clock", (root / "vendor/qcom/opensource/display-drivers/msm/sde/sde_crtc.c").read_text())
            self.assertIn("op13 M22: hardware-fence retire/release zero-hop", (root / "vendor/qcom/opensource/display-drivers/msm/sde/sde_fence.c").read_text())
            self.assertIn("EXPORT_TRACEPOINT_SYMBOL(cam_tracing_mark_write);", (root / "vendor/qcom/opensource/camera-kernel/drivers/oplus/cam_sensor_module/cam_module_utils/cam_trace_custom.c").read_text())

        with tempfile.TemporaryDirectory() as td_skip:
            root_skip = pathlib.Path(td_skip)
            self._fixture(root_skip)
            hfi_before = (root_skip / "vendor/qcom/opensource/graphics-kernel/adreno_gen8_hfi.c").read_text()
            r_skip = run_opt("vendor_fix.py", "--skip", "graphics-kernel", "--skip", "mm-drivers", "--skip", "synx-kernel", root_skip)
            self.assertIn("vendor_fix: 43 fixes applied", r_skip.stdout)
            self.assertEqual((root_skip / "vendor/qcom/opensource/graphics-kernel/adreno_gen8_hfi.c").read_text(), hfi_before)

        with tempfile.TemporaryDirectory() as empty:
            r_ifp = run_opt("vendor_fix.py", "--if-present", "--only", "smcinvoke", empty)
            self.assertIn("vendor_fix: 0 fixes applied", r_ifp.stdout)
            r_miss = run_opt("vendor_fix.py", "--only", "smcinvoke", empty, check=False)
            self.assertNotEqual(r_miss.returncode, 0)
            r_bad = run_opt("vendor_fix.py", "--bogus", empty, check=False)
            self.assertNotEqual(r_bad.returncode, 0)


class TestPgo(unittest.TestCase):
    def _fixture(self, root: pathlib.Path):
        write_tree(root, {
            "Makefile": (
                "KBUILD_CFLAGS += -O2\n\n"
                "# op13 fork: PGO csgen (opt/pgo.py)\n"
                "ifndef KBUILD_EXTMOD\n"
                "KBUILD_LDFLAGS += --lto-cs-profile-generate\n"
                "endif\n"
            ),
            "scripts/Makefile.pgo": "CFLAGS_PGO_CLANG := -fprofile-generate\n",
            "kernel/pgo/pgo.h": "#define PGO_RAW_VERSION_IR\t(PGO_RAW_VERSION | (1ULL << 56))\n",
            "kernel/pgo/Makefile": "PGO_PROFILE := n\n\nobj-y += instrument.o\n",
            "arch/arm64/kvm/hyp/nvhe/Makefile": "# Clang PGO: EL2 execution environment\nPGO_PROFILE := n\n",
            "arch/arm64/kvm/hyp/vhe/Makefile": "# Clang PGO: EL2 execution environment\nPGO_PROFILE := n\n",
            "arch/arm64/kernel/Makefile": "PGO_PROFILE_head.o := n\nPGO_PROFILE_idreg-override.o := n\nPGO_PROFILE_kaslr.o := n\n",
            "arch/arm64/mm/Makefile": "# Clang PGO: KASAN init runs too early\nPGO_PROFILE_kasan_init.o := n\n",
            "scripts/Makefile.vmlinux_o": "vmlinux-o-ld-args-$(CONFIG_BUILTIN_MODULE_RANGES)\t+= -Map=$@.map\n",
        })

    def test_off_csgen_and_use_modes(self):
        with tempfile.TemporaryDirectory() as td:
            tmp = pathlib.Path(td)
            root = tmp / "common"
            prof = tmp / "kernel.profdata"
            prof.write_text("dummy-profdata\n")
            path_env = make_stub_bin(tmp, {
                "clang": "exit 0\n",
                "ld.lld": 'if [ "$1" = "--help" ]; then echo "--call-graph-profile-sort"; fi; exit 0\n',
                "llvm-profdata": 'echo "Total functions: 42"; exit 0\n',
            })

            self._fixture(root)
            r_off = run_opt("pgo.py", root, env={"OP13_PGO": "off"})
            self.assertIn("nothing to do", r_off.stdout)

            r_cs = run_opt("pgo.py", root, env={"OP13_PGO": "csgen", "OP13_PGO_PROFILE": str(prof), "PATH": path_env})
            self.assertIn("removed legacy top-level Makefile csgen LDFLAGS block", r_cs.stdout)
            self.assertIn("(1ULL << 57)", (root / "kernel/pgo/pgo.h").read_text())
            self.assertIn("--lto-cs-profile-generate", (root / "scripts/Makefile.vmlinux_o").read_text())
            self.assertNotIn("PGO csgen", (root / "Makefile").read_text())
            # idempotent csgen
            r_cs2 = run_opt("pgo.py", root, env={"OP13_PGO": "csgen", "OP13_PGO_PROFILE": str(prof), "PATH": path_env})
            self.assertIn("already carries CS-PGO flags", r_cs2.stdout)

            # use mode (fresh tree)
            root2 = tmp / "common2"
            self._fixture(root2)
            r_use = run_opt("pgo.py", root2, env={
                "OP13_PGO": "use", "OP13_PGO_PROFILE": str(prof),
                "OP13_PGO_DISABLE_VP": "1", "PATH": path_env,
            })
            self.assertIn("value profiling disabled", r_use.stdout)
            self.assertIn("CS-PGO LTO profile enabled", r_use.stdout)
            self.assertIn("-fsplit-machine-functions", (root2 / "Makefile").read_text())
            self.assertIn("--lto-cs-profile-file=" + str(prof), (root2 / "scripts/Makefile.vmlinux_o").read_text())
            r_use2 = run_opt("pgo.py", root2, env={"OP13_PGO": "use", "OP13_PGO_PROFILE": str(prof), "PATH": path_env})
            self.assertIn("already carries the profile-use flags", r_use2.stdout)


class TestPins(unittest.TestCase):
    def test_upstream_and_follow_with_stub_git(self):
        with tempfile.TemporaryDirectory() as td:
            tmp = pathlib.Path(td)
            root = tmp / "repo"
            shutil.copytree(REPO / "scripts", root / "scripts")
            (root / "opt").mkdir()
            shutil.copy2(OPT / "pins.conf", root / "opt/pins.conf")
            summary = tmp / "summary.md"

            r_up = run_opt("pins.py", "--mode", "upstream", root, env={"GITHUB_STEP_SUMMARY": str(summary)})
            self.assertIn("pins: mode upstream:", r_up.stdout)
            self.assertIn("0 past upstream's pin", r_up.stdout)
            self.assertTrue((root / "src/pins.lock").is_file())
            self.assertIn("pins=upstream", summary.read_text(encoding="utf-8"))

            # follow mode with deterministic stub git returning a known SHA for ls-remote
            fake_sha = "1" * 40
            path_env = make_stub_bin(tmp, {
                "git": (
                    'if [ "$1" = "ls-remote" ]; then\n'
                    '  ref="$3"\n'
                    '  case "$ref" in\n'
                    '    refs/tags/*) echo "' + fake_sha + '\trefs/tags/v99.0" ;;\n'
                    '    *) echo "' + fake_sha + '\t$ref" ;;\n'
                    '  esac\n'
                    '  exit 0\n'
                    'fi\n'
                    'exit 1\n'
                ),
            })
            r_fl = run_opt("pins.py", "--mode", "follow", root, env={"PATH": path_env})
            self.assertIn("pins: mode follow:", r_fl.stdout)
            self.assertIn(fake_sha, (root / "scripts/fetch.sh").read_text(encoding="utf-8"))


class TestApplyInjectAndFastRelink(unittest.TestCase):
    def _stage_repo(self, dst: pathlib.Path):
        for d in ("scripts", "tools", "opt"):
            shutil.copytree(REPO / d, dst / d, ignore=shutil.ignore_patterns("chaos", "chaos_xray", "io_prefetch", "scx_oryon", "memcomp", "patches"))
        # keep memcomp/gki.conf and mods-drop.txt if present
        for rel in ("opt/memcomp/mods-drop.txt", "opt/pgo/mods-drop.txt"):
            if (REPO / rel).is_file():
                (dst / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(REPO / rel, dst / rel)
        write_tree(dst, {
            "src/common/usr/Makefile": "obj-$(CONFIG_BLK_DEV_INITRD) := initramfs_data.o\n",
            "src/common/scripts/link-vmlinux.sh": '\tobjs="${objs} init/version-timestamp.o"\n',
            "src/common/scripts/Makefile.vmlinux": (
                "vmlinux.unstripped: scripts/link-vmlinux.sh vmlinux.o .vmlinux.export.o $(KBUILD_LDS) FORCE\n"
                "\t+$(call if_changed_dep,link_vmlinux)\n"
            ),
            "out/gki/include/generated/utsversion.h": '#define UTS_VERSION "#1 SMP PREEMPT Mon Jan 12 03:04:05 UTC 2026"\n',
        })

    def test_fetch_only_full_apply_idempotency_and_syntax(self):
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td) / "repo"
            self._stage_repo(root)

            r_fo = run_opt("apply_inject.py", "--fetch-only", root)
            self.assertIn("src/fgetpriority", r_fo.stdout)
            self.assertIn("src/fgetpriority|", (root / "scripts/fetch.sh").read_text())

            r1 = run_opt("apply_inject.py", root, env={"KBUILD_BUILD_TIMESTAMP": ""})
            self.assertIn("[opt] apply_inject 完成", r1.stdout)
            self.assertEqual((root / "out/.build_timestamp").read_text().strip(), "Mon Jan 12 03:04:05 UTC 2026")
            self.assertIn("OP13_STACKPROT_OFF", (root / "tools/config_gki.sh").read_text())
            self.assertIn("mitigations=off", (root / "tools/config_gki.sh").read_text())
            self.assertIn("mitigations=off", (root / "scripts/build_bootimg.sh").read_text())

            # Verify every patched shell script parses cleanly with bash -n and perf_tune.py compiles
            for sh in (
                "scripts/fetch.sh", "scripts/env.sh", "tools/config_gki.sh",
                "scripts/build_gki.sh", "tools/prep_common.sh", "scripts/build_vendor.sh",
                "scripts/build_tp.sh", "scripts/build_soc.sh", "scripts/build_walt.sh",
                "scripts/build_bootimg.sh",
            ):
                chk = subprocess.run(["bash", "-n", str(root / sh)], capture_output=True, text=True)
                self.assertEqual(chk.returncode, 0, f"bash -n failed for {sh}: {chk.stderr}")
            py_compile.compile(str(root / "tools/perf_tune.py"), doraise=True)

            # Snapshot after pass 1 and verify pass 2 is strictly idempotent byte-for-byte
            tracked = [
                "scripts/fetch.sh", "scripts/env.sh", "tools/config_gki.sh",
                "scripts/build_gki.sh", "tools/prep_common.sh", "tools/perf_tune.py",
                "scripts/build_vendor.sh", "scripts/build_tp.sh", "scripts/build_soc.sh",
                "scripts/build_walt.sh", "scripts/build_bootimg.sh",
                "src/common/usr/Makefile", "src/common/scripts/link-vmlinux.sh",
                "src/common/scripts/Makefile.vmlinux",
            ]
            snap1 = {rel: (root / rel).read_bytes() for rel in tracked}
            run_opt("apply_inject.py", root)
            for rel in tracked:
                self.assertEqual((root / rel).read_bytes(), snap1[rel], f"not idempotent: {rel}")


if __name__ == "__main__":
    unittest.main()
