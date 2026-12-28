#!/usr/bin/env python3
"""M19 v2.0 Synthesis-ARM64 Extreme patch contract & ARM64 ISA bit-exact verification."""
import pathlib
import unittest

REPO = pathlib.Path(__file__).resolve().parent.parent
PATCH_0051 = REPO / "opt/patches/0051-arm64-chaos-synth-v2-heavyweight-jit.patch"

# Exact ARM64 encodings mirroring Linux 6.18 arch/arm64/lib/insn.c
BTI_C = 0xD503245F
RET_LR = 0xD65F03C0
NOP = 0xD503201F
BRK_FAULT = 0xD4200000

COND_EQ, COND_NE, COND_CS, COND_CC, COND_HI, COND_LS = 0x0, 0x1, 0x2, 0x3, 0x8, 0x9
ZR = 31


def enc_movz(rd: int, imm16: int, shift: int, is64: bool) -> int:
    sf = 1 if is64 else 0
    hw = shift // 16
    return (sf << 31) | (0b10 << 29) | (0b100101 << 23) | (hw << 21) | ((imm16 & 0xFFFF) << 5) | (rd & 31)


def enc_movk(rd: int, imm16: int, shift: int, is64: bool) -> int:
    sf = 1 if is64 else 0
    hw = shift // 16
    return (sf << 31) | (0b11 << 29) | (0b100101 << 23) | (hw << 21) | ((imm16 & 0xFFFF) << 5) | (rd & 31)


def enc_movn(rd: int, imm16: int, shift: int, is64: bool) -> int:
    sf = 1 if is64 else 0
    hw = shift // 16
    return (sf << 31) | (0b00 << 29) | (0b100101 << 23) | (hw << 21) | ((imm16 & 0xFFFF) << 5) | (rd & 31)


def enc_subs_imm(rd: int, rn: int, imm12: int, is64: bool) -> int:
    sf = 1 if is64 else 0
    return (sf << 31) | (0b11 << 29) | (0b100010 << 23) | ((imm12 & 0xFFF) << 10) | ((rn & 31) << 5) | (rd & 31)


def enc_subs_reg(rd: int, rn: int, rm: int, is64: bool) -> int:
    sf = 1 if is64 else 0
    return (sf << 31) | (0b11 << 29) | (0b01011 << 24) | ((rm & 31) << 16) | ((rn & 31) << 5) | (rd & 31)


def enc_ands_reg(rd: int, rn: int, rm: int, is64: bool) -> int:
    sf = 1 if is64 else 0
    return (sf << 31) | (0b11 << 29) | (0b01010 << 24) | ((rm & 31) << 16) | ((rn & 31) << 5) | (rd & 31)


def enc_ubfx32(rd: int, rn: int, lsb: int, width: int) -> int:
    immr = lsb & 31
    imms = (lsb + width - 1) & 31
    return (0b10 << 29) | (0b100110 << 23) | (immr << 16) | (imms << 10) | ((rn & 31) << 5) | (rd & 31)


def enc_b(at: int, dst: int) -> int:
    imm26 = (dst - at) & 0x3FFFFFF
    return (0b000101 << 26) | imm26


def enc_bcond(at: int, dst: int, cond: int) -> int:
    imm19 = (dst - at) & 0x7FFFF
    return (0b01010100 << 24) | (imm19 << 5) | (cond & 0xF)


def enc_cbnz32(at: int, dst: int, rt: int) -> int:
    imm19 = (dst - at) & 0x7FFFF
    return (0b00110101 << 24) | (imm19 << 5) | (rt & 31)


def emit_mov_u32(buf: list[int], rd: int, val: int) -> None:
    buf.append(enc_movz(rd, val & 0xFFFF, 0, False))
    if val >> 16:
        buf.append(enc_movk(rd, (val >> 16) & 0xFFFF, 16, False))


def emit_mov_u64(buf: list[int], rd: int, val: int) -> None:
    buf.append(enc_movz(rd, val & 0xFFFF, 0, True))
    for sh in (16, 32, 48):
        chunk = (val >> sh) & 0xFFFF
        if chunk:
            buf.append(enc_movk(rd, chunk, sh, True))


def emit_cmp_u32(buf: list[int], rn: int, val: int, scratch: int) -> None:
    if val <= 0xFFF:
        buf.append(enc_subs_imm(ZR, rn, val, False))
    else:
        emit_mov_u32(buf, scratch, val)
        buf.append(enc_subs_reg(ZR, rn, scratch, False))


def emit_tst_mask16(buf: list[int], rn: int, mask: int, scratch: int) -> None:
    buf.append(enc_movz(scratch, mask, 0, False))
    buf.append(enc_ands_reg(ZR, rn, scratch, False))


def exec_arm64_leaf(code: list[int], x0=0, x1=0, x2=0, max_insns: int = 254) -> int:
    """Bit-exact ARM64 leaf-function interpreter validating BTI c, RET, and every emitted opcode."""
    assert len(code) <= max_insns, f"slot overflow: {len(code)} insns (max {max_insns})"
    assert code[0] == BTI_C, "missing BTI c entry"
    assert code[-1] == RET_LR, "missing RET terminator"
    assert BRK_FAULT not in code, "invalid BRK_FAULT opcode present"

    regs = [0] * 32
    regs[0] = x0 & 0xFFFFFFFFFFFFFFFF
    regs[1] = x1 & 0xFFFFFFFFFFFFFFFF
    regs[2] = x2 & 0xFFFFFFFFFFFFFFFF
    nzcv = [0, 0, 0, 0]  # N, Z, C, V

    def sext(v: int, bits: int) -> int:
        return v - (1 << bits) if (v & (1 << (bits - 1))) else v

    pc = 0
    for _ in range(1024):
        ins = code[pc]
        if ins == BTI_C or ins == NOP:
            pc += 1
            continue
        if ins == RET_LR:
            return regs[0]
        # B imm26
        if (ins >> 26) == 0b000101:
            pc += sext(ins & 0x3FFFFFF, 26)
            continue
        # B.cond imm19
        if (ins >> 24) == 0b01010100:
            cond = ins & 0xF
            N, Z, C, V = nzcv
            taken = {
                COND_EQ: Z == 1,
                COND_NE: Z == 0,
                COND_CS: C == 1,
                COND_CC: C == 0,
                COND_HI: C == 1 and Z == 0,
                COND_LS: not (C == 1 and Z == 0),
            }[cond]
            pc += sext((ins >> 5) & 0x7FFFF, 19) if taken else 1
            continue
        # CBNZ Wrt
        if (ins >> 24) == 0b00110101:
            rt = ins & 31
            pc += sext((ins >> 5) & 0x7FFFF, 19) if (regs[rt] & 0xFFFFFFFF) != 0 else 1
            continue
        # MOVZ / MOVK / MOVN
        if ((ins >> 23) & 0x3F) == 0b100101:
            sf = (ins >> 31) & 1
            opc = (ins >> 29) & 3
            hw = (ins >> 21) & 3
            imm16 = (ins >> 5) & 0xFFFF
            rd = ins & 31
            mask = 0xFFFFFFFFFFFFFFFF if sf else 0xFFFFFFFF
            if opc == 0b10:  # MOVZ
                val = (imm16 << (hw * 16)) & mask
            elif opc == 0b11:  # MOVK
                cur = regs[rd] & mask
                val = (cur & ~(0xFFFF << (hw * 16))) | (imm16 << (hw * 16))
            elif opc == 0b00:  # MOVN
                val = (~(imm16 << (hw * 16))) & mask
            else:
                raise AssertionError(f"unsupported movewide opc={opc}")
            if rd != ZR:
                regs[rd] = val & mask
            pc += 1
            continue
        # SUBS imm (CMP imm)
        if ((ins >> 23) & 0x7F) == 0b1100010 and ((ins >> 29) & 3) == 0b11:
            sf = (ins >> 31) & 1
            bits = 64 if sf else 32
            mask = (1 << bits) - 1
            imm12 = (ins >> 10) & 0xFFF
            rn = (ins >> 5) & 31
            rd = ins & 31
            a = regs[rn] & mask
            res = (a - imm12) & mask
            nzcv = [(res >> (bits - 1)) & 1, int(res == 0), int(a >= imm12), 0]
            if rd != ZR:
                regs[rd] = res
            pc += 1
            continue
        # SUBS shifted reg (CMP reg)
        if ((ins >> 24) & 0x7F) == 0b1101011:
            sf = (ins >> 31) & 1
            bits = 64 if sf else 32
            mask = (1 << bits) - 1
            rm = (ins >> 16) & 31
            rn = (ins >> 5) & 31
            rd = ins & 31
            a, b = regs[rn] & mask, regs[rm] & mask
            res = (a - b) & mask
            nzcv = [(res >> (bits - 1)) & 1, int(res == 0), int(a >= b), 0]
            if rd != ZR:
                regs[rd] = res
            pc += 1
            continue
        # ANDS shifted reg (TST reg)
        if ((ins >> 24) & 0x7F) == 0b1101010:
            sf = (ins >> 31) & 1
            bits = 64 if sf else 32
            mask = (1 << bits) - 1
            rm = (ins >> 16) & 31
            rn = (ins >> 5) & 31
            rd = ins & 31
            res = (regs[rn] & regs[rm]) & mask
            nzcv = [(res >> (bits - 1)) & 1, int(res == 0), 0, 0]
            if rd != ZR:
                regs[rd] = res
            pc += 1
            continue
        # UBFM 32-bit (UBFX)
        if ((ins >> 22) & 0x3FF) == 0b0101001100:
            immr = (ins >> 16) & 0x3F
            imms = (ins >> 10) & 0x3F
            rn = (ins >> 5) & 31
            rd = ins & 31
            width = imms - immr + 1
            res = ((regs[rn] & 0xFFFFFFFF) >> immr) & ((1 << width) - 1)
            if rd != ZR:
                regs[rd] = res
            pc += 1
            continue
        raise AssertionError(f"unexpected opcode 0x{ins:08x} at pc={pc}")
    raise AssertionError("instruction limit exceeded")


class TestM19SynthV2(unittest.TestCase):
    def test_patch_0051_structure_and_lf(self):
        raw = PATCH_0051.read_bytes()
        self.assertNotIn(b"\r", raw, "0051 patch must be pure LF")
        txt = raw.decode("utf-8")
        for expected in (
            "diff --git a/arch/arm64/kernel/chaos_synth.c b/arch/arm64/kernel/chaos_synth.c",
            "diff --git a/include/linux/chaos_synth.h b/include/linux/chaos_synth.h",
            "diff --git a/kernel/sched/cpufreq_chaos.c b/kernel/sched/cpufreq_chaos.c",
            "diff --git a/mm/cache_ext.c b/mm/cache_ext.c",
            "diff --git a/kernel/chaos_causal.c b/kernel/chaos_causal.c",
            "diff --git a/security/selinux/avc.c b/security/selinux/avc.c",
            "CHAOS_SYNTH_SLOT_DVFS",
            "CHAOS_SYNTH_SLOT_CE_EVICT",
            "CHAOS_SYNTH_SLOT_AVC",
            "CHAOS_SYNTH_MAX_AVC_ENTRIES\t64U",
            "CS_BIG_SLOT_BYTES\t3072U",
            "CS_ARENA_PAGES",
            "ver=2.2",
            "DEFINE_PER_CPU(struct cs_pcpu_stats, cs_pcpu_stats)",
            "AVC_SYNTH_SETS",
            "AVC_SYNTH_WAYS",
            "avc_synth_maybe_sample(ssid, tsid, tclass);",
            "!memcmp(&cs_dvfs_snap.cls[i], tbl, sizeof(*tbl))",
            "OPTIMIZER_HIDE_VAR(ap);",
            "chaos_synth_update_limits(cg_policy);",
            "READ_ONCE(cg_policy->synth_limits)",
            "policy->cpuinfo.min_freq",
        ):
            self.assertIn(expected, txt)
        # Verify empirically disproven mk_pred hook is retired from 0051
        self.assertNotIn("diff --git a/mm/markov_prefault.c", txt)
        self.assertNotIn("CHAOS_SYNTH_SLOT_MARKOV", txt)
        # Verify unbiased AVC sampling on BOTH JIT hit and miss paths
        self.assertEqual(txt.count("avc_synth_maybe_sample(ssid, tsid, tclass);"), 2)
        # Verify chaos_limits() updates packed synth_limits instead of triggering JIT recompile
        self.assertEqual(txt.count("chaos_synth_publish_policy(cg_policy);"), 2)

    def test_dvfs_opp_bst_exhaustive_0_to_1024(self):
        # Mirror SM8750 C0 (16 OPPs) + C1 (16 OPPs) compressed step tables
        c0_steps = [(90 + i * 50, 384000 + i * 209000) for i in range(15)] + [(1024, 3532800)]
        c1_steps = [(241 + i * 52, 1017600 + i * 220000) for i in range(15)] + [(1024, 4320000)]
        clusters = [(0, c0_steps), (6, c1_steps)]

        buf = [BTI_C]
        ne_patches = []
        for pcpu, steps in clusters:
            emit_cmp_u32(buf, 0, pcpu, 9)
            br = len(buf)
            buf.append(NOP)

            def emit_bst(lo: int, hi: int) -> None:
                if lo == hi:
                    emit_mov_u32(buf, 0, steps[lo][1])
                    buf.append(RET_LR)
                    return
                mid = (lo + hi) >> 1
                emit_cmp_u32(buf, 1, steps[mid][0], 9)
                hi_br = len(buf)
                buf.append(NOP)
                emit_bst(lo, mid)
                right_lbl = len(buf)
                emit_bst(mid + 1, hi)
                buf[hi_br] = enc_bcond(hi_br, right_lbl, COND_HI)

            emit_bst(0, len(steps) - 1)
            ne_patches.append((br, len(buf)))

        emit_mov_u32(buf, 0, 0)
        buf.append(RET_LR)
        for br, dst in ne_patches:
            buf[br] = enc_bcond(br, dst, COND_NE)

        self.assertLessEqual(len(buf), 200)
        self.assertEqual(exec_arm64_leaf(buf, 3, 500), 0)
        for pcpu, steps in clusters:
            for u in list(range(1025)) + [1500]:
                want = next((f for th, f in steps if u <= th), steps[-1][1])
                got = exec_arm64_leaf(buf, pcpu, u)
                self.assertEqual(got, want, f"cpu={pcpu} util={u}")

    def test_ce_evict_bit_exact_with_baked_fg_uids(self):
        F_EXEC, F_MAP, F_WS, F_DIRTY, F_EROFS, F_F2FS, F_CS = 1, 2, 4, 8, 64, 128, 256
        F_NO_EVICT = F_EXEC | F_MAP | F_DIRTY | F_EROFS
        fg_uids = [10123, 10250, 10412, 10888]

        def ref_ce(packed: int, uid: int, pages: int) -> int:
            fl = packed & 0x1FF
            pr = (packed >> 12) & 0xFF
            tr = (packed >> 20) & 0xFF
            if (fl & F_F2FS) and not (fl & F_NO_EVICT):
                return 0xFFFFFFFF
            if fl & F_CS:
                return 1
            if pr >= 7 and uid in fg_uids:
                return 1 if (fl & (F_MAP | F_EXEC)) else 0xFFFFFFFF
            if pr < 9:
                return 0
            if (fl & F_MAP) and (fl & (F_EXEC | F_EROFS)) and ((fl & F_WS) or tr != 0):
                return 1
            if pages > 16384:
                return 0
            return 0xFFFFFFFF

        buf = [BTI_C]
        emit_tst_mask16(buf, 0, F_F2FS, 9)
        br_no_ev = len(buf); buf.append(NOP)
        emit_tst_mask16(buf, 0, F_NO_EVICT, 9)
        br_def_f2fs = len(buf); buf.append(NOP)
        lbl_no_ev = len(buf)
        emit_tst_mask16(buf, 0, F_CS, 9)
        br_prot_cs = len(buf); buf.append(NOP)
        buf.append(enc_ubfx32(10, 0, 12, 8))
        emit_cmp_u32(buf, 10, 7, 9)
        br_fg_skip = len(buf); buf.append(NOP)
        br_fg_eq = []
        for u in fg_uids:
            emit_cmp_u32(buf, 1, u, 9)
            br_fg_eq.append(len(buf)); buf.append(NOP)
        lbl_fg_skip = len(buf)
        emit_cmp_u32(buf, 10, 9, 9)
        br_def_prio = len(buf); buf.append(NOP)
        emit_tst_mask16(buf, 0, F_MAP, 9)
        br_cl1 = len(buf); buf.append(NOP)
        emit_tst_mask16(buf, 0, F_EXEC | F_EROFS, 9)
        br_cl2 = len(buf); buf.append(NOP)
        emit_tst_mask16(buf, 0, F_WS, 9)
        br_pws = len(buf); buf.append(NOP)
        buf.append(enc_ubfx32(11, 0, 20, 8))
        br_ptr = len(buf); buf.append(NOP)
        lbl_cl = len(buf)
        emit_cmp_u32(buf, 2, 16384, 9)
        br_dl = len(buf); buf.append(NOP)
        lbl_defer = len(buf)
        buf.append(enc_movn(0, 0, 0, False)); buf.append(RET_LR)
        lbl_fg_hit = len(buf)
        emit_tst_mask16(buf, 0, F_MAP | F_EXEC, 9)
        br_fg_p = len(buf); buf.append(NOP)
        br_fg_d = len(buf); buf.append(NOP)
        lbl_def = len(buf)
        emit_mov_u32(buf, 0, 0); buf.append(RET_LR)
        lbl_prot = len(buf)
        emit_mov_u32(buf, 0, 1); buf.append(RET_LR)

        buf[br_no_ev] = enc_bcond(br_no_ev, lbl_no_ev, COND_EQ)
        buf[br_def_f2fs] = enc_bcond(br_def_f2fs, lbl_defer, COND_EQ)
        buf[br_prot_cs] = enc_bcond(br_prot_cs, lbl_prot, COND_NE)
        buf[br_fg_skip] = enc_bcond(br_fg_skip, lbl_fg_skip, COND_CC)
        for b_i in br_fg_eq:
            buf[b_i] = enc_bcond(b_i, lbl_fg_hit, COND_EQ)
        buf[br_fg_p] = enc_bcond(br_fg_p, lbl_prot, COND_NE)
        buf[br_fg_d] = enc_b(br_fg_d, lbl_defer)
        buf[br_def_prio] = enc_bcond(br_def_prio, lbl_def, COND_CC)
        buf[br_cl1] = enc_bcond(br_cl1, lbl_cl, COND_EQ)
        buf[br_cl2] = enc_bcond(br_cl2, lbl_cl, COND_EQ)
        buf[br_pws] = enc_bcond(br_pws, lbl_prot, COND_NE)
        buf[br_ptr] = enc_cbnz32(br_ptr, lbl_prot, 11)
        buf[br_dl] = enc_bcond(br_dl, lbl_def, COND_HI)

        for fl in (0, F_F2FS, F_F2FS | F_MAP, F_F2FS | F_DIRTY, F_EROFS, F_EROFS | F_MAP,
                   F_EROFS | F_MAP | F_WS, F_EXEC | F_MAP, F_EROFS | F_CS, F_F2FS | F_CS):
            for pr in (5, 6, 7, 8, 9, 12):
                for tier, refs in ((0, 0), (1, 0), (0, 2)):
                    packed = fl | (pr << 12) | (tier << 20) | (refs << 24)
                    for uid in (0, 10123, 10888, 10999):
                        for pages in (100, 16384, 16385):
                            self.assertEqual(
                                exec_arm64_leaf(buf, packed, uid, pages),
                                ref_ce(packed, uid, pages),
                            )

    def test_heavy_hitter_4way_sampler_resists_cold_eviction(self):
        """Verify 4-way decrement-before-replace Heavy-Hitter retains hot keys under cold flood."""
        sets, ways = 64, 4
        tbl = [[[0, 0] for _ in range(ways)] for _ in range(sets)]

        def sample(k: int) -> None:
            s = (((k * 0x9E3779B97F4A7C15) & 0xFFFFFFFFFFFFFFFF) >> 58) & (sets - 1)
            row = tbl[s]
            min_w, min_h = 0, 1 << 32
            for w in range(ways):
                if row[w][0] == k:
                    row[w][1] += 1
                    return
                if row[w][1] < min_h:
                    min_h, min_w = row[w][1], w
            if min_h <= 1:
                row[min_w][0] = k
                row[min_w][1] = 2
            else:
                row[min_w][1] = min_h - 1

        hot_keys = [(100 + i) << 32 | (200 + i) << 16 | (1 + (i % 16)) for i in range(64)]
        # Interleave heavy traffic on 64 hot keys with 5000 unique 1-hit cold keys
        for round_idx in range(40):
            for hk in hot_keys:
                sample(hk)
            for c in range(125):
                cold_k = (0x8000 | round_idx) << 32 | (c + 1) << 16 | 7
                sample(cold_k)

        retained = {k for row in tbl for k, h in row if h >= 2}
        hot_retained = sum(1 for hk in hot_keys if hk in retained)
        self.assertGreaterEqual(hot_retained, 60, f"Expected >=60/64 hot keys retained, got {hot_retained}")

    def test_selinux_avc_64_entry_48bit_bst(self):
        # 64-entry 48-bit key ((u64)ssid << 32) | ((u64)tsid << 16) | tclass -> allowed (u32, 0=miss)
        entries = []
        for i in range(64):
            ssid = 100 + i * 17
            tsid = 500 + ((i * 31) & 0x7FF)
            tclass = 1 + (i % 64)
            key48 = (ssid << 32) | (tsid << 16) | tclass
            allowed = (0x00010001 | ((i + 1) << 4)) & 0xFFFFFFFF
            entries.append((key48, allowed))
        entries.sort(key=lambda x: x[0])

        buf = [BTI_C]
        miss_patches = []

        def emit_avc(lo: int, hi: int) -> None:
            mid = (lo + hi) >> 1
            if lo == hi:
                emit_mov_u64(buf, 9, entries[lo][0])
                buf.append(enc_subs_reg(ZR, 0, 9, True))
                miss_patches.append(len(buf)); buf.append(NOP)
                emit_mov_u32(buf, 0, entries[lo][1])
                buf.append(RET_LR)
                return
            emit_mov_u64(buf, 9, entries[mid][0])
            buf.append(enc_subs_reg(ZR, 0, 9, True))
            hi_br = len(buf); buf.append(NOP)
            if mid == lo:
                miss_patches.append(len(buf)); buf.append(NOP)
                emit_mov_u32(buf, 0, entries[mid][1])
                buf.append(RET_LR)
            else:
                eq_br = len(buf); buf.append(NOP)
                emit_avc(lo, mid - 1)
                hit_lbl = len(buf)
                emit_mov_u32(buf, 0, entries[mid][1])
                buf.append(RET_LR)
                buf[eq_br] = enc_bcond(eq_br, hit_lbl, COND_EQ)
            right_lbl = len(buf)
            emit_avc(mid + 1, hi)
            buf[hi_br] = enc_bcond(hi_br, right_lbl, COND_HI)

        emit_avc(0, len(entries) - 1)
        miss_lbl = len(buf)
        emit_mov_u32(buf, 0, 0)
        buf.append(RET_LR)
        for m in miss_patches:
            buf[m] = enc_bcond(m, miss_lbl, COND_NE)

        # Fits comfortably inside the 3072-byte (768-insn) slot[5] bank with >180 insns margin
        self.assertLessEqual(len(buf), 580)
        for k, allowed in entries:
            self.assertEqual(exec_arm64_leaf(buf, k, max_insns=766), allowed)
            # Neighboring keys (different tclass / tsid / ssid) must return 0 (miss -> slow path)
            self.assertEqual(exec_arm64_leaf(buf, k ^ 1, max_insns=766), 0)
            self.assertEqual(exec_arm64_leaf(buf, k ^ (1 << 16), max_insns=766), 0)
            self.assertEqual(exec_arm64_leaf(buf, k ^ (1 << 32), max_insns=766), 0)
        self.assertEqual(exec_arm64_leaf(buf, 0, max_insns=766), 0)
        self.assertEqual(exec_arm64_leaf(buf, 0x0000FFFFFFFFFFFF, max_insns=766), 0)


if __name__ == "__main__":
    unittest.main()
