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

    def test_07_pure_lf(self):
        for p in (ENV_SH, SQLITE_SH, VRS_C, VRS_H, VRS_SH, CACHE_EXTD_C, RUNTIME_SH):
            self.assertNotIn(b"\r", p.read_bytes(), f"CRLF found in {p}")


if __name__ == "__main__":
    unittest.main()
