#!/usr/bin/env python3
"""Unit & architectural invariant tests for M34 Chaos Superblock Trace-JIT v4.0."""
import pathlib
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
P0030 = ROOT / "opt" / "patches" / "0030-f2fs-verity-large-folio-and-batched-read.patch"
P0054 = ROOT / "opt" / "patches" / "0054-arm64-chaos-synth-v3-declarative-map.patch"
P0060 = ROOT / "opt" / "patches" / "0060-arm64-chaos-superblock-trace-jit-v4.patch"
PGO_SH = ROOT / "opt" / "pgo_collect.sh"
CHAOS_LIB = ROOT / "opt" / "chaos" / "src" / "lib.rs"
CHAOS_ENERGY = ROOT / "opt" / "chaos" / "src" / "energy.rs"
CHAOS_KSU_CUST = ROOT / "opt" / "chaos" / "ksu" / "customize.sh"
XRAY_SHIM = ROOT / "opt" / "chaos_xray" / "bpf_shim.c"
P3_DIR = ROOT / "opt" / "p3_autospec"

sys.path.insert(0, str(P3_DIR))
import allowlist  # noqa: E402


class TestM34SuperblockPatch(unittest.TestCase):
    def setUp(self):
        self.raw = P0060.read_bytes()
        self.text = self.raw.decode("utf-8")

    def test_pure_lf_all_m34_files(self):
        for p in (
            P0030, P0054, P0060, PGO_SH, CHAOS_LIB, CHAOS_ENERGY,
            CHAOS_KSU_CUST, XRAY_SHIM, P3_DIR / "allowlist.py",
        ):
            self.assertNotIn(b"\r", p.read_bytes(), f"CRLF detected in {p}")

    def test_three_layer_verification_and_wx_bti(self):
        # Layer 1: Static Chaos-SIR verifier
        for sym in (
            "csir_verify_program",
            "CSIR_TYPE_PTR",
            "CSIR_TYPE_OUT_PTR",
            "prologue_tmp_mask",
            "CSIR_OP_LOAD_ACQ_U32",
            "CSIR_OP_GUARD_RANGE_U64",
            "CSIR_OP_STORE_OUT_U32",
            "if (*seen_store)",
        ):
            self.assertIn(sym, self.text)

        # Layer 2: ARM64 machine-code whitelist verifier
        for sym in (
            "csb_verify_arm64_insns",
            "CSB_BTI_C_INSN",
            "aarch64_insn_is_load_acq",
            "aarch64_insn_is_str_imm",
            "prog->arg_types[rn] != CSIR_TYPE_OUT_PTR",
            "if (imm19 <= 0 || dst >= (s64)b->nr)",
        ):
            self.assertIn(sym, self.text)

        # Layer 3: Live RCU-protected shadow self-test strictly after Bloom publish
        self.assertIn("csb_self_test(", self.text)
        self.assertIn("csir_interpret_ref(", self.text)
        self.assertIn("void chaos_sb_invalidate_sync(", self.text)
        pub_sec = self.text.rsplit("int chaos_sb_publish(", 1)[1][:5500]
        self.assertLess(
            pub_sec.index("atomic64_or(new_bloom[i], &sb->tracked_bloom[i])"),
            pub_sec.index("rcu_read_lock();"),
        )
        self.assertIn("CHAOS_SB_BLOOM_WORDS", self.text)
        self.assertIn("READ_ONCE(sb->tracked_ptrs[b][i]) == ptr", self.text)
        self.assertIn("#define CHAOS_SB_MAX_TRACES\t32U", self.text)
        self.assertLess(
            pub_sec.index("valid = validate_cb(validate_ctx);"),
            pub_sec.index("tested = csb_self_test(bank_addr, prog, tests, nr_tests);"),
        )
        self.assertLess(
            pub_sec.index("rcu_read_unlock();"),
            pub_sec.index("rcu_assign_pointer(sb->fn, bank_addr);"),
        )
        # Bank overwrite hygiene: pad trailing unused slots with BRK_FAULT across full 4KB bank
        self.assertIn("u32 insns[CSB_BANK_INSNS];", self.text)
        self.assertIn("for (i = buf->nr; i < CSB_BANK_INSNS; i++)", self.text)
        self.assertIn("aarch64_insn_copy(bank_addr, buf->insns, CSB_BANK_BYTES)", self.text)
        p54 = P0054.read_text(encoding="utf-8")
        self.assertIn("u32 insns[CSM_BANK_INSNS];", p54)
        self.assertIn("for (i = buf->nr; i < CSM_BANK_INSNS; i++)", p54)
        self.assertIn("aarch64_insn_copy(bank_addr, buf->insns, CSM_BANK_BYTES)", p54)

    def test_pgo_no_profile_and_boot_param(self):
        self.assertIn("PGO_PROFILE_chaos_synth.o", self.text)
        self.assertIn("PGO_PROFILE_chaos_synth_map.o", self.text)
        self.assertIn("PGO_PROFILE_chaos_superblock.o", self.text)
        self.assertIn('__setup("chaos_superblock.enable=", chaos_sb_boot_param);', self.text)
        self.assertIn("ver=4.0", self.text)
        self.assertIn("w_xor_x=strict", self.text)
        self.assertIn("bti=yes", self.text)

    def test_consumer_1_vma_range_sb(self):
        for sym in (
            "CHAOS_SB_DEFINE(vma_range_sb, CHAOS_SB_DISPATCH_RCU",
            "vma_sb_build_lock",
            "chaos_vma_sb_invalidate_vma",
            "get_task_mm(task)",
            "mmput(cands[i].mm)",
            "vma_sb_validate",
            "BUILD_BUG_ON(sizeof(struct mm_struct) > U16_MAX)",
            "BUILD_BUG_ON(offsetof(struct vm_area_struct, vm_refcnt.refs.counter) & 3)",
            "BUILD_BUG_ON(offsetof(struct mm_struct, mm_lock_seq.sequence) & 3)",
            "bool tried_sb = false;",
            "offsetof(struct vm_area_struct, vm_refcnt.refs.counter)",
            "#define VMA_SB_MAX_TRACES\t8U",
            "(end - start) < SZ_1M",
            "csb_check_low_roi_locked(",
            "CSB_ROI_MIN_CALLS",
            "CSB_ROI_MIN_HIT_PCT",
            "CSB_ROI_MIN_GEN",
            "sb->roi_base_hits",
            "sb->roi_base_deopts",
            "sb->auto_muted",
        ):
            self.assertIn(sym, self.text)

    def test_consumer_2_dcache_rcu_sb(self):
        for sym in (
            "CHAOS_SB_DEFINE(dcache_rcu_sb, CHAOS_SB_DISPATCH_RCU",
            "dc_sb_build_lock",
            "dc_sb_invalidate_dentry(dentry);",
            "offsetof(struct dentry, d_seq.seqcount.sequence)",
            "csir_store_out_u32(CSIR_ARG2, 0, CSIR_TMP2)",
            "dentry_cmp(dentry, str, hashlen_len(hashlen)) == 0",
            "dc_sb_validate",
            "BUILD_BUG_ON(offsetof(struct dentry, d_seq.seqcount.sequence) > 4095)",
        ):
            self.assertIn(sym, self.text)
        # Invalidation hooked in both ___d_drop() and dentry_free()
        self.assertGreaterEqual(self.text.count("dc_sb_invalidate_dentry(dentry);"), 2)

    def test_consumer_3_selinux_inode_sb(self):
        for sym in (
            "DEFINE_STATIC_CALL_RET0(chaos_sb_selinux_inode_sc, selinux_inode_sb_stub);",
            "CHAOS_SB_DEFINE(selinux_inode_sb, CHAOS_SB_DISPATCH_STATIC_CALL",
            "se_sb_build_lock",
            "SE_SB_SAFE_MAY_BITS",
            "MAY_ACCESS | MAY_APPEND",
            "selinux_inode_sb_invalidate();",
            "se_sb_bench_inode",
            "se_sb_bench_isec",
            ".bench_safe = true",
            "avc_has_perm_noaudit(cur.sid, cur.isid,",
            "(perms & ~avd.allowed) == 0",
            "avc_audit_required(perms, &avd, 0,",
        ):
            self.assertIn(sym, self.text)
        perm_sec = self.text.split("static int selinux_inode_permission(", 1)[1][:700]
        self.assertLess(perm_sec.index("rcu_read_lock();"), perm_sec.index("static_call(chaos_sb_selinux_inode_sc)"))
        self.assertLess(perm_sec.index("static_call(chaos_sb_selinux_inode_sc)"), perm_sec.index("rcu_read_unlock();"))

    def test_consumer_4_selinux_getattr_sb(self):
        for sym in (
            "DEFINE_STATIC_CALL_RET0(chaos_sb_selinux_getattr_sc, selinux_getattr_sb_stub);",
            "CHAOS_SB_DEFINE(selinux_getattr_sb, CHAOS_SB_DISPATCH_STATIC_CALL",
            "seg_sb_build_lock",
            "selinux_getattr_sb_invalidate();",
            "FILE__GETATTR, 0, &avd) != 0",
            "(FILE__GETATTR & ~avd.allowed) != 0",
            "seg_sb_bench_isec",
        ):
            self.assertIn(sym, self.text)
        ga_sec = self.text.split("static int selinux_inode_getattr(", 1)[1][:700]
        self.assertLess(ga_sec.index("rcu_read_lock();"), ga_sec.index("static_call(chaos_sb_selinux_getattr_sc)"))
        self.assertLess(ga_sec.index("static_call(chaos_sb_selinux_getattr_sc)"), ga_sec.index("rcu_read_unlock();"))

    def test_consumer_5_futex_hash_sb(self):
        for sym in (
            "CHAOS_SB_DEFINE(futex_hash_sb, CHAOS_SB_DISPATCH_RCU",
            "fh_sb_build_lock",
            "fh_sb_invalidate_fph(fph);",
            "fh_sb_validate",
            "offsetof(struct futex_private_hash, mm)",
            "offsetof(struct futex_private_hash, hash_mask)",
            "BUILD_BUG_ON(sizeof(struct futex_private_hash) > U16_MAX)",
            "bool from_mm = !fph;",
        ):
            self.assertIn(sym, self.text)
        # Invalidation hooked in both __futex_pivot_hash() and futex_hash_free()
        self.assertGreaterEqual(self.text.count("fh_sb_invalidate_fph(fph);"), 2)

    def test_consumer_6_vfs_mnt_sb(self):
        for sym in (
            "CHAOS_SB_DEFINE(vfs_mnt_sb, CHAOS_SB_DISPATCH_RCU",
            "mnt_sb_build_lock",
            "mnt_sb_invalidate_mnt(mnt);",
            "mnt_sb_validate",
            "offsetof(struct mount, mnt_hash.pprev)",
            "offsetof(struct mount, mnt_mountpoint)",
            "offsetof(struct mount, mnt_parent)",
            "BUILD_BUG_ON(sizeof(struct mount) > U16_MAX)",
        ):
            self.assertIn(sym, self.text)
        # Invalidation hooked in __umount_mnt(), mnt_change_mountpoint(), and free_vfsmnt()
        self.assertGreaterEqual(self.text.count("mnt_sb_invalidate_mnt(mnt);"), 3)
        # __lookup_mnt must guard chaos_sb_call_rcu inside explicit rcu_read_lock()
        lm_sec = self.text.split("struct mount *__lookup_mnt(", 1)[1][:500]
        self.assertIn("rcu_read_lock();", lm_sec)
        self.assertIn("rcu_read_unlock();", lm_sec)

    def test_rebalance_cadence_throttled_for_steady_state(self):
        # All 6 consumers must throttle steady-state rebalances via queue_delayed_work_on(2000ms)
        # while preserving fast 50ms/250ms recovery when invalidated / cold-starting.
        self.assertEqual(self.text.count("queue_delayed_work_on("), 6)
        self.assertEqual(self.text.count("queue_delayed_work(system_wq,"), 6)
        self.assertEqual(self.text.count("msecs_to_jiffies(fast ? 50 : 2000)"), 4)
        self.assertEqual(self.text.count("msecs_to_jiffies(fast ? 250 : 2000)"), 2)
        self.assertEqual(self.text.count("(cnt & 4095U) == 0"), 6)


class TestM34CoexistenceAndDaemon(unittest.TestCase):
    def test_pgo_collect_pauses_jit_and_restores_on_exit(self):
        txt = PGO_SH.read_text(encoding="utf-8")
        self.assertIn("--keep-jit", txt)
        self.assertIn("PAUSE_JIT=1", txt)
        self.assertIn("/proc/chaos_superblock /proc/chaos_synth /proc/chaos_synth_maps", txt)
        self.assertIn("trap ", txt)
        self.assertIn("chaos_superblock (M34 v4.0)", txt)

    def test_p3_allowlist_blocks_superblock_engine_symbols(self):
        for sym in ("chaos_sb_publish", "chaos_superblock_init", "__SCT__chaos_sb_selinux_inode_sc"):
            ok, why = allowlist.is_symbol_allowlisted(sym)
            self.assertFalse(ok, f"{sym} must be blocked from P3 IR rewrite")
            self.assertIn("forbidden", why)

    def test_chaos_daemon_exposes_m34_audit_status_and_cli(self):
        txt = CHAOS_LIB.read_text(encoding="utf-8")
        for sym in (
            "/proc/chaos_superblock",
            '"m34_superblock_jit"',
            "fn parse_superblock_summary(",
            "fn cmd_superblock(",
            '"superblock" => cmd_superblock(',
            "fn rls_pinned_flags(",
        ):
            self.assertIn(sym, txt)

    def test_f2fs_verity_inlinecrypt_and_ksu_permissions_and_xray_cleanup(self):
        p30 = P0030.read_text(encoding="utf-8")
        self.assertIn("run = fscrypt_limit_io_blocks(inode, index, run);", p30)
        cust = CHAOS_KSU_CUST.read_text(encoding="utf-8")
        for perm_target in (
            "$MODPATH/bin/cache_extd",
            "$MODPATH/bin/io_prefetch",
            "$MODPATH/bin/libVkLayer_chaos_vrs.so",
            "$MODPATH/trim_profiles.sh",
        ):
            self.assertIn(perm_target, cust)
        shim = XRAY_SHIM.read_text(encoding="utf-8")
        rb_fail_sec = shim.split("ring_buffer__new(", 1)[1][:200]
        self.assertIn("xray_ffi_close(h);", rb_fail_sec)


if __name__ == "__main__":
    unittest.main()
