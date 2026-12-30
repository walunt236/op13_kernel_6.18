import pathlib
import re
import unittest


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
PATCH_0058 = REPO_ROOT / "opt" / "patches" / "0058-m30-net-blk-inplace-direct.patch"
VENDOR_FIX = REPO_ROOT / "opt" / "vendor_fix.py"
CHAOS_LIB = REPO_ROOT / "opt" / "chaos" / "src" / "lib.rs"


def _s32(val: int) -> int:
    val &= 0xFFFFFFFF
    return val - 0x100000000 if (val & 0x80000000) else val


def net_rps_should_inplace(
    cur_cpu: int,
    target_cpu: int,
    *,
    nohz_cpus: set[int],
    l2_groups: list[set[int]],
    local_head: int,
    local_tail: int,
    target_head: int,
    target_tail: int,
    matched_rflow: bool,
    rflow_last_qtail: int = 0,
) -> tuple[bool, str]:
    """Exact mirror of net/core/dev.c M30 get_rps_cpu in-place eligibility & order check."""
    if target_cpu < 0 or target_cpu == cur_cpu:
        return False, "already_inplace"
    if cur_cpu in nohz_cpus:
        return False, "cur_nohz_steer_away"
    target_nohz = target_cpu in nohz_cpus
    same_l2 = any(
        cur_cpu in grp and target_cpu in grp for grp in l2_groups
    )
    if not (same_l2 or target_nohz):
        return False, "cross_cluster_allowed"
    if local_head != local_tail:
        return False, "local_backlog_nonempty"
    if matched_rflow:
        drained = _s32(target_head - rflow_last_qtail) >= 0
    else:
        drained = target_head == target_tail
    if not drained:
        return False, "target_backlog_pending"
    return True, ("nohz_saved" if target_nohz else "l2_saved")


def kgsl_need_housekeep(
    *,
    now_ns: int,
    next_gov_ns: int,
    pwrscale_en: bool,
    now_j: int,
    idle_j: int,
    timeout_j: int,
    timer_pending: bool,
) -> tuple[bool, bool]:
    """Exact mirror of adreno_hwsched.c M30 chaos_hwsched_need_housekeep."""
    half_idle = timeout_j >> 1
    pwr_due = pwrscale_en and (now_ns >= next_gov_ns)
    # time_before(a, b) == ((signed long)(a - b) < 0)
    timer_due = (idle_j == 0) or (not timer_pending) or ((now_j + half_idle - idle_j) >= 0)
    return (pwr_due or timer_due), timer_due


class TestM30DirectExt(unittest.TestCase):
    def test_patch_0058_pure_lf_and_zero_include_abi(self):
        self.assertTrue(PATCH_0058.is_file(), "0058 patch must exist")
        raw = PATCH_0058.read_bytes()
        self.assertNotIn(b"\r\n", raw, "0058 patch must use pure LF line endings")
        text = raw.decode("utf-8")

        # Hard invariant: zero include/ or arch/arm64/include/ changes (gki_only ABI guard)
        self.assertNotIn("a/include/", text)
        self.assertNotIn("b/include/", text)
        self.assertNotIn("a/arch/arm64/include/", text)
        self.assertNotIn("b/arch/arm64/include/", text)

        for token in (
            "chaos_direct_net_inplace_enabled()",
            "chaos_direct_record_net_l2()",
            "chaos_direct_record_net_nohz()",
            "chaos_direct_blk_prime_enabled()",
            "chaos_direct_record_blk_prime()",
            "struct rps_dev_flow *matched_rflow = NULL;",
            "local_head == READ_ONCE(local_sd->input_queue_tail)",
            "target_head == READ_ONCE(target_sd->input_queue_tail)",
            "rps_input_queue_tail_save(&matched_rflow->last_qtail,",
            "WRITE_ONCE(matched_rflow->cpu, cur_cpu);",
            "blk_mq_map_queue_type(hctx->queue, hctx->type, cpu) == hctx",
            "net_inplace=%u blk_prime=%u net_l2=%lld net_nohz=%lld blk_prime_hits=%lld",
            "cpu != cur_cpu && !tick_nohz_full_cpu(cur_cpu)",
            "this_cpu_inc(cd_pcpu.net_l2)",
            "this_cpu_inc(cd_pcpu.blk_prime)",
            'strcmp(tok, "net_inplace")',
            'strcmp(tok, "blk_prime")',
        ):
            self.assertIn(token, text, f"Missing expected M30 GKI token: {token}")

    def test_net_rps_l2_and_nohz_strict_order_model(self):
        l2 = [{0, 1, 2, 3, 4, 5}, {6, 7}]
        nohz = {6, 7}

        # wlan0 rx on CPU0/1 with rps_cpus=0x3c -> CPU2-5 (same L2, drained) => in-place!
        ok, why = net_rps_should_inplace(
            1, 3, nohz_cpus=nohz, l2_groups=l2,
            local_head=10, local_tail=10, target_head=50, target_tail=50,
            matched_rflow=False,
        )
        self.assertTrue(ok)
        self.assertEqual(why, "l2_saved")

        # Pure RPS mid-splice in process_queue (head != tail even though input_pkt_queue empty!) => MUST NOT bypass!
        ok, why = net_rps_should_inplace(
            1, 3, nohz_cpus=nohz, l2_groups=l2,
            local_head=10, local_tail=10, target_head=50, target_tail=51,
            matched_rflow=False,
        )
        self.assertFalse(ok)
        self.assertEqual(why, "target_backlog_pending")

        # RFS trying to slam isolated nohz_full Prime CPU6 => kept in-place on CPU1!
        ok, why = net_rps_should_inplace(
            1, 6, nohz_cpus=nohz, l2_groups=l2,
            local_head=10, local_tail=10, target_head=100, target_tail=100,
            matched_rflow=True, rflow_last_qtail=100,
        )
        self.assertTrue(ok)
        self.assertEqual(why, "nohz_saved")

        # Strict TCP ordering: RFS flow still has undrained packet on target CPU => MUST NOT bypass!
        ok, why = net_rps_should_inplace(
            1, 3, nohz_cpus=nohz, l2_groups=l2,
            local_head=10, local_tail=10, target_head=99, target_tail=100,
            matched_rflow=True, rflow_last_qtail=100,
        )
        self.assertFalse(ok)
        self.assertEqual(why, "target_backlog_pending")

        # Signed 32-bit wrap-around on RFS head/qtail (head wrapped past 0xFFFFFFFF -> 0)
        ok, why = net_rps_should_inplace(
            0, 2, nohz_cpus=nohz, l2_groups=l2,
            local_head=0, local_tail=0, target_head=0, target_tail=0,
            matched_rflow=True, rflow_last_qtail=0xFFFFFFFF,
        )
        self.assertTrue(ok)
        self.assertEqual(why, "l2_saved")

        # Local backlog / process_queue non-empty => MUST NOT jump ahead of local packets!
        ok, why = net_rps_should_inplace(
            0, 2, nohz_cpus=nohz, l2_groups=l2,
            local_head=10, local_tail=11, target_head=50, target_tail=50,
            matched_rflow=False,
        )
        self.assertFalse(ok)
        self.assertEqual(why, "local_backlog_nonempty")

        # Already targeting cur_cpu -> skip redundant local_sd check & net_l2 counter inflation
        ok, why = net_rps_should_inplace(
            2, 2, nohz_cpus=nohz, l2_groups=l2,
            local_head=10, local_tail=10, target_head=10, target_tail=10,
            matched_rflow=False,
        )
        self.assertFalse(ok)
        self.assertEqual(why, "already_inplace")

        # Packet originating on nohz_full Prime CPU6 => steer away normally!
        ok, why = net_rps_should_inplace(
            6, 2, nohz_cpus=nohz, l2_groups=l2,
            local_head=0, local_tail=0, target_head=0, target_tail=0,
            matched_rflow=False,
        )
        self.assertFalse(ok)
        self.assertEqual(why, "cur_nohz_steer_away")

    def test_kgsl_hwsched_housekeep_and_vendor_fix_invariants(self):
        # 64ms idle timer @ 250Hz = 16 jiffies (half_idle = 8 jiffies), 10ms gov interval
        # Right after submit at t=0: neither pwr nor timer due -> skip device->mutex!
        need, tdue = kgsl_need_housekeep(
            now_ns=5_000_000, next_gov_ns=10_000_000, pwrscale_en=True,
            now_j=1000, idle_j=1016, timeout_j=16, timer_pending=True,
        )
        self.assertFalse(need)
        self.assertFalse(tdue)

        # At 10ms gov boundary (t=10ms, j=1003): pwr due, timer NOT due -> trylock only, no defer if busy
        need, tdue = kgsl_need_housekeep(
            now_ns=10_000_000, next_gov_ns=10_000_000, pwrscale_en=True,
            now_j=1003, idle_j=1016, timeout_j=16, timer_pending=True,
        )
        self.assertTrue(need)
        self.assertFalse(tdue)

        # At half_idle elapsed (t=32ms, j=1008): timer due -> refresh or defer to worker!
        need, tdue = kgsl_need_housekeep(
            now_ns=5_000_000, next_gov_ns=10_000_000, pwrscale_en=True,
            now_j=1008, idle_j=1016, timeout_j=16, timer_pending=True,
        )
        self.assertTrue(need)
        self.assertTrue(tdue)

        # Timer unarmed -> immediately timer_due!
        need, tdue = kgsl_need_housekeep(
            now_ns=5_000_000, next_gov_ns=10_000_000, pwrscale_en=True,
            now_j=1000, idle_j=1016, timeout_j=16, timer_pending=False,
        )
        self.assertTrue(need)
        self.assertTrue(tdue)

        vf = VENDOR_FIX.read_text(encoding="utf-8")
        for token in (
            "**/graphics-kernel/adreno_hwsched.c",
            "chaos M30 HWSCHED lock-free inline GMU submit fastpath",
            "kgsl_mutex_trylock(&device->mutex)",
            "!timer_pending(&device->idle_timer)",
            "static DEVICE_ATTR_RW(chaos_hwsched);",
            "&dev_attr_chaos_hwsched.attr,",
            "this_cpu_inc(chaos_hwsched_stats.work_skip);",
            "DEFINE_PER_CPU(struct chaos_hwsched_pcpu, chaos_hwsched_stats);",
            "op13 M30: pin RT kgsl_hwsched kthread",
            "housekeeping_cpumask(HK_TYPE_TICK)",
        ):
            self.assertIn(token, vf, f"Missing expected M30 vendor_fix token: {token}")

        # M30 adreno_hwsched block must use kgsl_mutex_trylock (RT-mutex safe), not raw mutex_trylock
        m30_idx = vf.index("chaos M30 HWSCHED lock-free inline GMU submit fastpath")
        m30_end = vf.index("# M17: CONFIG_SCHEDSTATS=n", m30_idx)
        self.assertIsNone(re.search(r"(?<!kgsl_)mutex_trylock\(&device->mutex\)", vf[m30_idx:m30_end]))

    def test_chaos_lib_wired_for_m30(self):
        lib = CHAOS_LIB.read_text(encoding="utf-8")
        self.assertIn("/sys/class/kgsl/kgsl-3d0/chaos_hwsched", lib)
        self.assertIn("m30_gpu_hwsched", lib)
        self.assertIn('hdr.contains("net_inplace=1")', lib)
        self.assertIn('hdr.contains("blk_prime=1")', lib)


if __name__ == "__main__":
    unittest.main()
