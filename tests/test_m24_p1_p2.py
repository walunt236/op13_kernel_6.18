#!/usr/bin/env python3
"""M24 P1+P2 contract & ARM64 HAVE_STATIC_CALL trampoline verification."""
import pathlib
import unittest

REPO = pathlib.Path(__file__).resolve().parent.parent
GKI_CONF = REPO / "opt/gki.conf"
PATCH_0052 = REPO / "opt/patches/0052-arm64-static-call-preempt-rwonce.patch"

SZ_128M = 128 * 1024 * 1024
ARM64_SCT_RET = 4
ARM64_SCT_RET0 = 8
ARM64_SCT_LONG = 16


def enc_b_imm26(pc: int, target: int) -> int | None:
    off = target - pc
    if (off & 3) != 0 or off < -SZ_128M or off >= SZ_128M:
        return None
    return (0b000101 << 26) | ((off >> 2) & 0x3FFFFFF)


def decode_b_target(pc: int, insn: int) -> int:
    assert (insn >> 26) == 0b000101, f"not B <imm26>: 0x{insn:08x}"
    imm26 = insn & 0x3FFFFFF
    if imm26 & (1 << 25):
        imm26 -= 1 << 26
    return pc + (imm26 << 2)


class TestM24P1P2(unittest.TestCase):
    def test_gki_conf_p1_switches_and_preserved_base(self):
        raw = GKI_CONF.read_bytes()
        self.assertNotIn(b"\r", raw, "opt/gki.conf must be pure LF")
        lines = [l.strip() for l in raw.decode("utf-8").splitlines() if l.strip() and not l.strip().startswith("#")]
        for expected in (
            "--set-val NR_CPUS 8",
            "-d ARM64_PSEUDO_NMI",
            "-d ARM64_MTE",
            "-d PARAVIRT_TIME_ACCOUNTING",
            "-d PARAVIRT",
            "-d VIRTUALIZATION",
            "-d KVM",
            "-d SECURITY_LANDLOCK",
            "-d SECURITY_SAFESETID",
            "-d ARM64_ERRATUM_2738461",
            "-d ARM64_ERRATUM_3821522",
            "-d ARM64_PTR_AUTH_KERNEL",
            "-d STACKPROTECTOR",
            "-d AUDITSYSCALL",
            "-d PAGE_OWNER",
        ):
            self.assertIn(expected, lines)
        # Critical Android/eBPF bases must never be disabled in opt/gki.conf
        for forbidden in ("-d ARM64_PTR_AUTH", "-d ARM64_BTI", "-d AUDIT", "-d SECURITY_SELINUX",
                          "-d KPROBES", "-d UPROBES", "-d TRACEPOINTS", "-d INIT_STACK_ALL_ZERO"):
            self.assertNotIn(forbidden, lines)

    def test_patch_0052_structure_and_lf(self):
        raw = PATCH_0052.read_bytes()
        self.assertNotIn(b"\r", raw, "0052 patch must be pure LF")
        txt = raw.decode("utf-8")
        for expected in (
            "diff --git a/arch/arm64/Kconfig b/arch/arm64/Kconfig",
            "select HAVE_STATIC_CALL if !CFI_CLANG",
            "diff --git a/arch/arm64/include/asm/static_call.h b/arch/arm64/include/asm/static_call.h",
            "diff --git a/arch/arm64/kernel/static_call.c b/arch/arm64/kernel/static_call.c",
            "diff --git a/arch/arm64/kernel/Makefile b/arch/arm64/kernel/Makefile",
            "diff --git a/arch/arm64/include/asm/preempt.h b/arch/arm64/include/asm/preempt.h",
            "diff --git a/arch/arm64/include/asm/rwonce.h b/arch/arm64/include/asm/rwonce.h",
            "__preempt_read_once",
            "ldapr",
            "arch_static_call_transform",
            "__ADDRESSABLE(STATIC_CALL_KEY(name))",
            "BUILD_BUG_ON(offsetof(struct static_call_key, func) != 0)",
            "#include <linux/sizes.h>",
            "offset >= -(long)SZ_128M && offset < (long)SZ_128M",
            "aarch64_insn_read(tramp, &old_insn) && old_insn == insn",
        ):
            self.assertIn(expected, txt)

    def test_arm64_static_call_branch_range_and_offsets(self):
        tramp = 0xFFFFFFC080100000
        # NULL -> +4 (ret), RET0 -> +8 (mov w0,#0; ret), LONG -> +16 (adrp/ldr/cbz/br)
        for off in (ARM64_SCT_RET, ARM64_SCT_RET0, ARM64_SCT_LONG):
            ins = enc_b_imm26(tramp, tramp + off)
            self.assertIsNotNone(ins)
            self.assertEqual(decode_b_target(tramp, ins), tramp + off)

        # Built-in vmlinux target (+/-24 MiB << 128 MiB) -> direct B
        for delta in (-24 * 1024 * 1024, -4, 4, 24 * 1024 * 1024, SZ_128M - 4, -SZ_128M):
            ins = enc_b_imm26(tramp, tramp + delta)
            self.assertIsNotNone(ins)
            self.assertEqual(decode_b_target(tramp, ins), tramp + delta)

        # Out-of-range module target (>= +128 MiB or < -128 MiB) -> must reject and route via +16
        for delta in (SZ_128M, -SZ_128M - 4, 0x20000000, -0x20000000):
            self.assertIsNone(enc_b_imm26(tramp, tramp + delta))


if __name__ == "__main__":
    unittest.main()
