#!/usr/bin/env python3
"""Runtime / userland lib v2 (SQLite 32MB mmap + 64KB CONT_PTE + VRS v2 PSO cache) tests."""
import pathlib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
ENV_SH = ROOT / "opt" / "chaos_userland" / "env.sh"
SQLITE_SH = ROOT / "opt" / "chaos_userland" / "build_sqlite_pgo.sh"
VRS_C = ROOT / "opt" / "chaos_vrs" / "libVkLayer_chaos_vrs.c"
VRS_H = ROOT / "opt" / "chaos_vrs" / "chaos_vrs_shm.h"
VRS_SH = ROOT / "opt" / "chaos_vrs" / "build.sh"
CACHE_EXTD_C = ROOT / "opt" / "cache_ext" / "cache_extd.c"
RUNTIME_SH = ROOT / "opt" / "chaos_runtime" / "service.sh"
POST_FS_SH = ROOT / "opt" / "chaos_runtime" / "post-fs-data.sh"
OV_ROOT = ROOT / "opt" / "chaos_runtime" / "overlays"


class TestRuntimeLibsV2(unittest.TestCase):
    def test_01_64kb_contpte_alignment(self):
        env_txt = ENV_SH.read_text(encoding="utf-8")
        vrs_sh_txt = VRS_SH.read_text(encoding="utf-8")
        self.assertIn("-Wl,-z,max-page-size=65536", env_txt)
        self.assertIn("-Wl,-z,max-page-size=65536", vrs_sh_txt)

    def test_02_sqlite_v2_mmap_and_lockless_memstatus(self):
        sq_txt = SQLITE_SH.read_text(encoding="utf-8")
        for flag in (
            "-DSQLITE_DEFAULT_MMAP_SIZE=33554432",
            "-DSQLITE_MAX_MMAP_SIZE=134217728",
            "-DSQLITE_DEFAULT_MEMSTATUS=0",
            "-DSQLITE_USE_ALLOCA",
            "-DSQLITE_LIKE_DOESNT_MATCH_BLOBS",
        ):
            self.assertIn(flag, sq_txt)

    def test_03_vrs_v2_rwlock_persistent_pso_cache(self):
        c_txt = VRS_C.read_text(encoding="utf-8")
        for sym in (
            "PSO_CACHE_MAX_BYTES",
            "pthread_rwlock_t cache_rwlock",
            "resolve_pso_cache_path",
            "init_auto_pso_cache",
            "flush_auto_pso_cache_locked",
            "pthread_rwlock_rdlock(&d->cache_rwlock)",
            "pthread_rwlock_trywrlock(&d->cache_rwlock)",
            "pipelineCache == VK_NULL_HANDLE",
            "/data/user/0/%s/cache/chaos_pso_v1.bin",
        ):
            self.assertIn(sym, c_txt)

    def test_04_vrs_v3_spirv_fp16_rewriter(self):
        c_txt = VRS_C.read_text(encoding="utf-8")
        h_txt = VRS_H.read_text(encoding="utf-8")
        self.assertIn("CHAOS_VRS_F_FP16", h_txt)
        self.assertIn("_Static_assert(sizeof(struct chaos_vrs_shm) == 64", h_txt)
        for sym in (
            "SPV_MAGIC_NUM",
            "spv_rewrite_fragment_fp16",
            "spv_is_glsl_fp16_safe",
            "chaos_CreateShaderModule",
            "fp16_opt_enabled",
            'getenv("CHAOS_FP16")',
            'memcmp(s, "GLSL.std.450", 13) == 0',
            "ExecutionModel::Fragment",
            "Decoration::RelaxedPrecision",
            "Fail-safe: retry unmodified original SPIR-V",
        ):
            self.assertIn(sym, c_txt)

    def test_05_cache_extd_no_periodic_pagetypeinfo_stall(self):
        ce_txt = CACHE_EXTD_C.read_text(encoding="utf-8")
        self.assertIn("if (force_now)\n\t\tread_movable_orders(&mov_o2, &mov_o4);", ce_txt)

    def test_06_runtime_dm_iostats_data_ra_and_irq_isolation(self):
        rt_txt = RUNTIME_SH.read_text(encoding="utf-8")
        for sym in (
            "/sys/block/dm-*/queue/iostats",
            'w "/sys/block/$data_dev/queue/read_ahead_kb" 128',
            "pci0_wlan_ce_",
            'w "/proc/irq/$irq/smp_affinity_list" "2-5"',
            "synaptics_tcm_hbp",
            'w "/proc/irq/$irq/smp_affinity_list" "1"',
        ):
            self.assertIn(sym, rt_txt)

    def test_07_bus_dcvs_and_coloros_partition_overlays(self):
        import xml.etree.ElementTree as ET

        rt_txt = RUNTIME_SH.read_text(encoding="utf-8")
        pf_txt = POST_FS_SH.read_text(encoding="utf-8")
        self.assertIn("w /sys/devices/system/cpu/bus_dcvs/memlat_settings/sample_ms 8", rt_txt)
        self.assertIn("bwmon-llcc-*/max_freq", rt_txt)
        self.assertIn("1211000", rt_txt)
        self.assertIn("dri/0/debug/enable", rt_txt)
        self.assertIn('"$RP" dalvik.vm.isa.arm64.features lse,crc,fp16,dotprod', pf_txt)
        self.assertIn('"$NM" rule del "$dst"', pf_txt)

        overlays = [
            "my_product/etc/sys_touch_preload_config.xml",
            "my_product/etc/extension/sys_custom_memory_nirvana_config.xml",
            "my_stock/etc/extension/sys_memory_nirvana_config.xml",
            "odm/etc/temperature_profile/sys_thermal_control_config.xml",
        ]
        for rel in overlays:
            self.assertIn(rel, pf_txt)
            p = OV_ROOT / rel
            raw = p.read_bytes()
            self.assertNotIn(b"\r", raw, f"CRLF in {p}")
            self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), f"BOM in {p}")
            ET.fromstring(raw.decode("utf-8"))

        tp = (OV_ROOT / overlays[0]).read_text(encoding="utf-8")
        self.assertIn('<isBoost timeout="300">1</isBoost>', tp)
        self.assertIn('pkgName="com.tencent.mm"', tp)
        self.assertIn('pkgName="com.kurogame.mingchao"', tp)

        cn = (OV_ROOT / overlays[1]).read_text(encoding="utf-8")
        self.assertIn('name="ThermalStrategyThreshold" type="int" value="46000"', cn)

        mn = (OV_ROOT / overlays[2]).read_text(encoding="utf-8")
        self.assertIn('name="ThermalEnterThres" type="int" value="46000"', mn)
        self.assertIn('value="8-12|12-16|16-24|24-32"', mn)

        tc = (OV_ROOT / overlays[3]).read_text(encoding="utf-8")
        self.assertIn('<aging_thermal_control_enable_item booleanVal="false" />', tc)
        self.assertIn('maxCpuFreq="3532800,4320000"', tc)
        self.assertIn('boostCeiling="3532800,4320000"', tc)
        self.assertIn('maxGpuFreq="980000000"', tc)

    def test_08_abyssal_silicon_wq_debug_and_udp_quic_tuning(self):
        rt_txt = RUNTIME_SH.read_text(encoding="utf-8")
        pfs_txt = POST_FS_SH.read_text(encoding="utf-8")
        for sym in (
            "w /sys/devices/system/cpu/cpufreq/boost 1",
            "w /sys/class/devfreq/kgsl-busmon/sampling_interval 10000",
            'w "$llcc_p/use_sched_boost" 1',
            'w "$llcc_p/sched_boost_freq" 933000',
            "chaos superblock enable selinux_inode_sb",
            "/sys/devices/virtual/workqueue/writeback/cpumask",
            "/sys/devices/virtual/workqueue/ipa*/cpumask",
            "/sys/devices/virtual/workqueue/rmnet_*/cpumask",
            "w /proc/sys/net/ipv4/tcp_no_metrics_save 1",
            "w /proc/sys/net/ipv4/udp_rmem_min 16384",
            "w /proc/sys/net/core/gro_normal_batch 16",
            "w /proc/sys/net/core/rmem_default 524288",
            "w /sys/module/qca_cld3_peach_v2/parameters/qdf_log_dump_at_kernel_enable N",
            "w /sys/module/rust_binder/parameters/debug_mask 0",
            "w /sys/module/msm_video/parameters/msm_fw_debug 0x0",
            "w /sys/module/msm_video/parameters/msm_vidc_debug 0x0",
            "w /sys/module/oplus_chg_v2/parameters/oplus_log_level 0",
            "w /sys/module/ufcs_class/parameters/ufcs_log_level 0",
            "w /sys/module/oplus_wireless_pen/parameters/wls_pen_log_level 0",
        ):
            self.assertIn(sym, rt_txt)
        for sf_sym in (
            "debug.sf.early.app.duration 9500000",
            "debug.sf.early.sf.duration 6000000",
            "debug.sf.predict_hwc_composition_strategy 1",
        ):
            self.assertIn(sf_sym, pfs_txt)

    def test_09_pure_lf(self):
        for p in (ENV_SH, SQLITE_SH, VRS_C, VRS_H, VRS_SH, CACHE_EXTD_C, RUNTIME_SH, POST_FS_SH):
            self.assertNotIn(b"\r", p.read_bytes(), f"CRLF found in {p}")


if __name__ == "__main__":
    unittest.main()
