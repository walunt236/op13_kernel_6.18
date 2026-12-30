#!/usr/bin/env python3
"""Runtime / userland lib v2 (SQLite 32MB mmap + 64KB CONT_PTE + VRS v2 PSO cache) tests."""
import pathlib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
ENV_SH = ROOT / "opt" / "chaos_userland" / "env.sh"
SQLITE_SH = ROOT / "opt" / "chaos_userland" / "build_sqlite_pgo.sh"
VRS_C = ROOT / "opt" / "chaos_vrs" / "libVkLayer_chaos_vrs.c"
VRS_SH = ROOT / "opt" / "chaos_vrs" / "build.sh"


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

    def test_04_pure_lf(self):
        for p in (ENV_SH, SQLITE_SH, VRS_C, VRS_SH):
            self.assertNotIn(b"\r", p.read_bytes(), f"CRLF found in {p}")


if __name__ == "__main__":
    unittest.main()
