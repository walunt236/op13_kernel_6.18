import pathlib
import unittest


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
PATCH_0056 = REPO_ROOT / "opt" / "patches" / "0056-arm64-amu-native-dvfs-sched.patch"
CHAOS_BPF = REPO_ROOT / "opt" / "chaos" / "chaos.bpf.c"
BPF_SHIM = REPO_ROOT / "opt" / "chaos" / "bpf_shim.c"
CHAOS_LIB = REPO_ROOT / "opt" / "chaos" / "src" / "lib.rs"
CHAOS_MPAM = REPO_ROOT / "opt" / "chaos" / "src" / "mpam.rs"
CHAOS_SENSORS = REPO_ROOT / "opt" / "chaos" / "src" / "sensors.rs"


CHAOS_AMU_F_VALID = 1 << 0
CHAOS_AMU_F_MEMWALL = 1 << 1
CHAOS_AMU_F_COMPUTE = 1 << 2
CHAOS_AMU_F_CLAMPED = 1 << 3


def amu_pack(mem_pct: int, ipc_x100: int, eff_mhz: int, flags: int, seq: int) -> int:
    return (
        (mem_pct & 0xFF)
        | ((ipc_x100 & 0x3FF) << 8)
        | ((eff_mhz & 0x1FFF) << 18)
        | ((flags & 0xFF) << 32)
        | ((seq & 0xFFFFFF) << 40)
    )


def amu_unpack(packed: int) -> tuple[int, int, int, int, int]:
    return (
        packed & 0xFF,
        (packed >> 8) & 0x3FF,
        (packed >> 18) & 0x1FFF,
        (packed >> 32) & 0xFF,
        (packed >> 40) & 0xFFFFFF,
    )


class AmuModel:
    """Reference mirror of kernel/sched/chaos_amu.c fixed-point classification."""

    def __init__(self, stall_th: int = 28, ipc_th: int = 120, dwell: int = 3):
        self.stall_th = stall_th
        self.ipc_th = ipc_th
        self.dwell = dwell
        self.ewma_ipc = 0
        self.ewma_mem = 0
        self.samples = 0
        self.mw_streak = 0
        self.cmp_streak = 0
        self.flags = 0

    def step(self, d_core: int, d_const: int, d_inst: int, d_mem: int, ref_khz: int = 19200):
        if d_core < 150000 or d_const < 1000:
            self.mw_streak = max(0, self.mw_streak - 1)
            self.cmp_streak = max(0, self.cmp_streak - 1)
            return self.flags
        ipc = min((d_inst * 100) // d_core, 800)
        mem = min((d_mem * 100) // d_core, 100)
        eff_mhz = min(((d_core // 1000) * ref_khz) // d_const, 6000)
        if self.samples > 0:
            self.ewma_ipc = (self.ewma_ipc + ipc) >> 1
            self.ewma_mem = (self.ewma_mem + mem) >> 1
        else:
            self.ewma_ipc = ipc
            self.ewma_mem = mem
        self.samples += 1

        exit_stall = max(self.stall_th - 10, 8)
        exit_ipc = self.ipc_th + 30
        flags = (self.flags & CHAOS_AMU_F_CLAMPED) | CHAOS_AMU_F_VALID

        if self.ewma_mem >= self.stall_th and self.ewma_ipc <= self.ipc_th:
            self.mw_streak = min(64, self.mw_streak + 1)
            if self.mw_streak >= self.dwell:
                flags |= CHAOS_AMU_F_MEMWALL
        elif self.ewma_mem < exit_stall or self.ewma_ipc > exit_ipc:
            self.mw_streak = 0
            flags &= ~CHAOS_AMU_F_CLAMPED
        elif self.mw_streak >= self.dwell:
            flags |= CHAOS_AMU_F_MEMWALL

        if self.ewma_ipc >= 180 and self.ewma_mem <= 18:
            self.cmp_streak = min(64, self.cmp_streak + 1)
            if self.cmp_streak >= 2:
                flags |= CHAOS_AMU_F_COMPUTE
        elif self.ewma_ipc < 150 or self.ewma_mem > 25:
            self.cmp_streak = 0
        elif self.cmp_streak >= 2:
            flags |= CHAOS_AMU_F_COMPUTE

        self.flags = flags
        return amu_pack(self.ewma_mem, self.ewma_ipc, eff_mhz, flags, self.samples)


class TestM28AmuNative(unittest.TestCase):
    def test_patch_0056_exists_pure_lf_and_safe_sysregs(self):
        self.assertTrue(PATCH_0056.is_file(), "0056 patch must exist")
        raw = PATCH_0056.read_bytes()
        self.assertNotIn(b"\r\n", raw, "0056 patch must use pure LF line endings")
        text = raw.decode("utf-8")

        # Must read ONLY the 4 architected Group-0 fixed counters (proven trap-free on SM8750 Gunyah)
        for reg in (
            "SYS_AMEVCNTR0_CORE_EL0",
            "SYS_AMEVCNTR0_CONST_EL0",
            "SYS_AMEVCNTR0_INST_RET_EL0",
            "SYS_AMEVCNTR0_MEM_STALL",
        ):
            self.assertIn(reg, text)

        # Must NEVER touch Group-1 or control AMU sysregs that trap under Gunyah EL2
        for forbidden in (
            "SYS_AMCNTENSET1",
            "SYS_AMCNTENCLR1",
            "SYS_AMUSERENR",
            "SYS_AMCFGR",
            "SYS_AMCGCR",
            "SYS_AMEVCNTR1",
        ):
            self.assertNotIn(forbidden, text)

        # Must NOT touch include/ or arch/arm64/include/ so gki_only ABI HDR_HASH stays identical
        self.assertNotIn("a/include/", text)
        self.assertNotIn("b/include/", text)
        self.assertNotIn("a/arch/arm64/include/", text)
        self.assertNotIn("b/arch/arm64/include/", text)

        # Core safety & architecture invariants
        for token in (
            "kernel/sched/chaos_amu.h",
            "kernel/sched/chaos_amu.c",
            "cpu_has_amu_feat(",
            "ktime_get_mono_fast_ns()",
            "local_irq_save(",
            "uclamp_rq_get(",
            "WRITE_ONCE(dom_st->clamped, 0);",
            "CHAOS_CPUFREQ_DL",
            "CPUFREQ_RELATION_LE",
            "CHAOS_AMU_F_COMPUTE",
            "__bpf_kfunc u64 scx_bpf_chaos_amu_cpu(s32 cpu)",
            "BTF_ID_FLAGS(func, scx_bpf_chaos_amu_cpu)",
            'proc_create("chaos_amu"',
        ):
            self.assertIn(token, text, f"Missing expected token: {token}")

    def test_pack_unpack_roundtrip_bounds(self):
        packed = amu_pack(mem_pct=83, ipc_x100=561, eff_mhz=4090, flags=CHAOS_AMU_F_VALID | CHAOS_AMU_F_MEMWALL, seq=123456)
        mem, ipc, mhz, flags, seq = amu_unpack(packed)
        self.assertEqual((mem, ipc, mhz, flags, seq), (83, 561, 4090, CHAOS_AMU_F_VALID | CHAOS_AMU_F_MEMWALL, 123456))

    def test_silicon_calibrated_alu_vs_memwall_hysteresis(self):
        m = AmuModel()
        # Real SM8750 C0 pure ALU 1ms scaled sample (IPC=1.85, mem_stall=0.11%, ~1555 MHz)
        for _ in range(3):
            p = m.step(d_core=1_626_000, d_const=20_034, d_inst=3_000_000, d_mem=1_869)
        mem, ipc, mhz, flags, _ = amu_unpack(p)
        self.assertTrue(flags & CHAOS_AMU_F_VALID)
        self.assertTrue(flags & CHAOS_AMU_F_COMPUTE)
        self.assertFalse(flags & CHAOS_AMU_F_MEMWALL)
        self.assertGreaterEqual(ipc, 180)
        self.assertEqual(mem, 0)
        self.assertGreater(mhz, 1400)

        # Single transient 1ms memwall spike must NOT trigger MEMWALL (dwell=3)
        p1 = m.step(d_core=1_605_000, d_const=21_315, d_inst=130_000, d_mem=869_000)
        self.assertFalse(amu_unpack(p1)[3] & CHAOS_AMU_F_MEMWALL)

        # Sustained 32MB pointer-chase MemWall (real SM8750 C0 ratios: IPC=0.08, stall=54%)
        for _ in range(4):
            pm = m.step(d_core=1_605_000, d_const=21_315, d_inst=130_000, d_mem=869_000)
        mem, ipc, _, flags, _ = amu_unpack(pm)
        self.assertTrue(flags & CHAOS_AMU_F_MEMWALL)
        self.assertFalse(flags & CHAOS_AMU_F_COMPUTE)
        self.assertGreaterEqual(mem, 45)
        self.assertLessEqual(ipc, 30)

        # Immediate recovery when workload returns to ALU
        for _ in range(2):
            pr = m.step(d_core=1_626_000, d_const=20_034, d_inst=3_000_000, d_mem=1_869)
        self.assertFalse(amu_unpack(pr)[3] & CHAOS_AMU_F_MEMWALL)

    def test_chaos_bpf_and_rust_wiring(self):
        bpf = CHAOS_BPF.read_text(encoding="utf-8")
        shim = BPF_SHIM.read_text(encoding="utf-8")
        lib = CHAOS_LIB.read_text(encoding="utf-8")
        mpam = CHAOS_MPAM.read_text(encoding="utf-8")
        sensors = CHAOS_SENSORS.read_text(encoding="utf-8")

        self.assertIn("extern u64 scx_bpf_chaos_amu_cpu(s32 cpu) __ksym __weak;", bpf)
        self.assertIn("bpf_ksym_exists(scx_bpf_chaos_amu_cpu)", bpf)
        self.assertIn("sample_native_amu_task(cpu, cctx, tctx, now, dur >= 300000ULL);", bpf)
        self.assertIn("sample_native_amu_task(cpu, cctx, tctx, now, run_ns >= 300000ULL);", bpf)
        self.assertIn("bpf_map__pin(skel->maps.pmu_state, CHAOS_PIN_PMU);", shim)
        self.assertIn("fn kernel_has_native_amu()", lib)
        self.assertIn("m28_native_amu", lib)
        self.assertIn("amu_memwall_cpus", mpam)
        self.assertIn("read_chaos_amu_counts", sensors)


if __name__ == "__main__":
    unittest.main()
