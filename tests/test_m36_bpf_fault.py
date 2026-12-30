#!/usr/bin/env python3
"""M36 bpf_fault (SOSP '26) + ART CMC GC userfaultfd fast-path + CounterPoint mTHP unit tests."""
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
P0061 = ROOT / "opt" / "patches" / "0061-mm-bpf-fault-and-uffd-fastpath.patch"
BPF_POL = ROOT / "opt" / "bpf_fault" / "chaos_fault.bpf.c"
RUNTIME_SH = ROOT / "opt" / "chaos_runtime" / "service.sh"
CACHE_EXTD = ROOT / "opt" / "cache_ext" / "cache_extd.c"
COUNTERPOINT = ROOT / "opt" / "chaos_counterpoint.sh"
CHAOS_LIB = ROOT / "opt" / "chaos" / "src" / "lib.rs"


class TestM36BpfFault(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.p61 = P0061.read_text(encoding="utf-8")
        cls.bpf = BPF_POL.read_text(encoding="utf-8")
        cls.rt = RUNTIME_SH.read_text(encoding="utf-8")
        cls.ce = CACHE_EXTD.read_text(encoding="utf-8")
        cls.cp = COUNTERPOINT.read_text(encoding="utf-8")
        cls.lib = CHAOS_LIB.read_text(encoding="utf-8")

    def test_01_struct_ops_and_static_keys_zero_overhead(self):
        self.assertIn("register_bpf_struct_ops(&bpf_chaos_fault_ops, bpf_fault_ops)", self.p61)
        self.assertIn('name = "bpf_fault_ops"', self.p61)
        self.assertIn("DEFINE_STATIC_KEY_FALSE(bpf_fault_ops_uffd_key);", self.p61)
        self.assertIn("DEFINE_STATIC_KEY_FALSE(bpf_fault_ops_fa_key);", self.p61)
        self.assertIn("DEFINE_STATIC_KEY_FALSE(bpf_fault_ops_mthp_key);", self.p61)
        self.assertIn("if (prog->sleepable)", self.p61)
        self.assertIn("preempt_disable();", self.p61)
        self.assertIn("__this_cpu_read(bf_pcpu.in_hook)", self.p61)
        self.assertIn("DEFINE_PER_CPU(struct bpf_fault_pcpu, bf_pcpu);", self.p61)
        self.assertNotIn("atomic64_t", self.p61)

    def test_02_art_uffd_write_skip_alloc_and_sigbus_fast_wake(self):
        # Early write-fault skip before vmf_anon_prepare/alloc_anon_folio
        idx_skip = self.p61.index("bpf_fault_uffd_skip_alloc_enabled()")
        idx_prep = self.p61.index("ret = vmf_anon_prepare(vmf);")
        self.assertLess(idx_skip, idx_prep)
        self.assertIn("if (vmf_pte_changed(vmf))", self.p61)
        self.assertIn("check_stable_address_space(vma->vm_mm)", self.p61)
        self.assertIn("bpf_fault_note_uffd_skip_alloc();", self.p61)

        # UFFD_FEATURE_SIGBUS fast bypass in wake_userfault()
        self.assertIn("unlikely(ctx->features & UFFD_FEATURE_SIGBUS)", self.p61)
        self.assertIn("bpf_fault_uffd_sigbus_wake_enabled()", self.p61)
        self.assertIn("bpf_fault_note_uffd_sigbus_wake();", self.p61)

    def test_03_no_double_eval_on_anon_read_missing_uffd(self):
        self.assertIn("!vma_is_anonymous(vma) || (vmf->flags & FAULT_FLAG_WRITE)", self.p61)
        self.assertIn("if (bf_act == BPF_FAULT_ZEROPAGE)", self.p61)
        self.assertIn("if (bf_act == BPF_FAULT_SIGBUS)", self.p61)

    def test_04_fault_around_pow2_clamp_and_exec_boost(self):
        self.assertIn("rounddown_pow_of_two(clamped)", self.p61)
        self.assertIn("BPF_FAULT_EXEC_BOOST_PAGES", self.p61)
        self.assertIn("bpf_fault_adjust_fault_around(vmf, &nr_pages);", self.p61)
        self.assertIn("bpf_fault_filter_mthp_orders(vmf, &orders);", self.p61)
        self.assertIn('proc_create("chaos_bpf_fault", 0644, NULL, &bpf_fault_proc_ops);', self.p61)

    def test_05_companion_bpf_policy_pac_safe_and_complete(self):
        self.assertIn('SEC("struct_ops/on_userfault")', self.bpf)
        self.assertIn('SEC("struct_ops/fault_around_pages")', self.bpf)
        self.assertIn('SEC("struct_ops/mthp_order_filter")', self.bpf)
        self.assertIn('SEC(".struct_ops.link")', self.bpf)
        self.assertIn("ORDER_16K_MASK", self.bpf)
        # Ensure helper is always_inline (ARM64 PAC redline: .text == 0)
        self.assertIn("static __always_inline void bump_stat", self.bpf)

    def test_06_counterpoint_mthp_16kb_disabled_everywhere(self):
        self.assertIn("16:never 64:always 2048:madvise", self.rt)
        self.assertNotIn("16:always", self.rt)
        self.assertIn('write_str_file(PATH_MTHP16_EN, "never");', self.ce)
        self.assertIn("raw-itlb-walk", self.cp)
        self.assertIn("raw-dtlb-walk", self.cp)
        self.assertIn("/proc/chaos_bpf_fault", self.cp)

    def test_07_chaos_cli_and_audit_m36_wired(self):
        self.assertIn('"bpf-fault" => cmd_bpf_fault(&args[2..])', self.lib)
        self.assertIn('"m36_bpf_fault"', self.lib)

    def test_08_pure_lf_all_m36_files(self):
        for p in (P0061, BPF_POL, RUNTIME_SH, CACHE_EXTD, COUNTERPOINT, CHAOS_LIB):
            self.assertNotIn(b"\r", p.read_bytes(), f"CRLF found in {p}")


if __name__ == "__main__":
    unittest.main()
