#!/usr/bin/env python3
"""SoC 驱动构建期注入（chaos DCVS + 6.18 功耗/Modem/马达上游修复；幂等）。"""
import os
import sys

S = os.path.abspath(sys.argv[1])
applied = 0


def edit_file(rel, old, new, done):
    global applied
    p = os.path.join(S, rel)
    if not os.path.exists(p):
        sys.exit(f"soc_fix: missing {p}")
    with open(p, encoding="utf-8", errors="surrogateescape", newline="") as f:
        s = f.read()
    if done in s:
        return
    if s.count(old) != 1:
        sys.exit(f"soc_fix: {rel}: anchor found {s.count(old)} times: {old.strip()[:70]!r}")
    with open(p, "w", encoding="utf-8", errors="surrogateescape", newline="") as f:
        f.write(s.replace(old, new, 1))
    applied += 1


MARK = "/* op13 fork: chaos-soc dcvs proactive DDR/LLCC boost (opt/soc_fix.py) */"
MARK_V2 = "/* op13 fork: chaos-soc dcvs v2 (opt/soc_fix.py) */"
MARK_V3 = "/* op13 fork: chaos-soc dcvs v3 M18 fast-path + gate (opt/soc_fix.py) */"
DCVS_BODY = f"""
{MARK_V3}
static const char *const chaos_dcvs_voter = "chaos_soc";
static bool chaos_dcvs_reg;
static u32 chaos_ddr_min, chaos_ddr_max;
static u32 chaos_llcc_min, chaos_llcc_max;
static u64 chaos_dcvs_last_ns;
static DEFINE_MUTEX(chaos_dcvs_lock);
static DEFINE_RAW_SPINLOCK(chaos_fp_lock);
static u32 chaos_fp_target[NUM_DCVS_HW_TYPES];
static u32 chaos_memlat_last[NUM_DCVS_HW_TYPES];
static bool chaos_fp_gate_en;
static bool chaos_fp_slow_cleared;

static inline bool chaos_dcvs_gate_active(void)
{{
\treturn READ_ONCE(chaos_fp_gate_en) &&
\t       ktime_get_ns() < READ_ONCE(chaos_soc_ctrl.dcvs_gate_until_ns);
}}

static u32 chaos_dcvs_opp_khz(enum dcvs_hw_type hw_type, u32 idx)
{{
\tstruct dcvs_hw *hw;

\tif (!dcvs_data || hw_type >= NUM_DCVS_HW_TYPES)
\t\treturn 0;
\thw = dcvs_data->hw_devs[hw_type];
\tif (!hw || !hw->freq_table || !hw->table_len)
\t\treturn 0;
\tif (idx >= hw->table_len)
\t\tidx = hw->table_len - 1;
\treturn hw->freq_table[idx];
}}

static inline u32 chaos_dcvs_fp_filter(enum dcvs_hw_type hw_type, u32 memlat_ib)
{{
\tu32 eff = memlat_ib;

\tif (hw_type < NUM_DCVS_HW_TYPES)
\t\tchaos_memlat_last[hw_type] = memlat_ib;
\tif (!chaos_dcvs_gate_active())
\t\treturn eff;
\tif (hw_type == DCVS_DDR || hw_type == DCVS_LLCC) {{
\t\tu32 ceil = (hw_type == DCVS_DDR)
\t\t\t? READ_ONCE(chaos_soc_ctrl.dcvs_ddr_ceil_khz)
\t\t\t: READ_ONCE(chaos_soc_ctrl.dcvs_llcc_ceil_khz);
\t\tu32 floor = chaos_fp_target[hw_type];

\t\tif (ceil && eff > ceil) {{
\t\t\teff = ceil;
\t\t\tatomic64_inc(&chaos_soc_ctrl.memlat_gated);
\t\t}}
\t\tif (floor > eff)
\t\t\teff = floor;
\t}}
\treturn eff;
}}

static void chaos_dcvs_decay_fn(struct work_struct *work)
{{
\tstruct dcvs_freq votes[NUM_DCVS_HW_TYPES] = {{}};

\tmutex_lock(&chaos_dcvs_lock);
\tif (chaos_dcvs_reg) {{
\t\tvotes[DCVS_DDR].hw_type = DCVS_DDR;
\t\tvotes[DCVS_LLCC].hw_type = DCVS_LLCC;
\t\tqcom_dcvs_update_votes(chaos_dcvs_voter, votes,
\t\t\t\t       BIT(DCVS_DDR) | BIT(DCVS_LLCC), DCVS_SLOW_PATH);
\t}}
\tmutex_unlock(&chaos_dcvs_lock);
}}
static DECLARE_DELAYED_WORK(chaos_dcvs_decay_work, chaos_dcvs_decay_fn);

static u32 get_target_freq(struct dcvs_path *path, u32 freq);
static struct dcvs_path *get_dcvs_path(enum dcvs_hw_type hw_type,
\t\t\t\t       enum dcvs_path_type path_type);

static void chaos_dcvs_fp_apply(u32 packed)
{{
\tstruct dcvs_path *p_ddr, *p_llcc, *commit_p = NULL;
\tstruct dcvs_freq new_freqs[NUM_DCVS_HW_TYPES] = {{}};
\tu32 ddr_idx, llcc_idx, ddr_ceil_idx, llcc_ceil_idx;
\tu32 ddr_tgt, llcc_tgt, ddr_ceil, llcc_ceil;
\tu32 eff_ddr, eff_llcc, commit_mask = 0;
\tunsigned long flags;
\tbool gate_en;

\tif (!dcvs_data || !dcvs_data->inited || !(packed & CHAOS_DCVS_PACK_FLAG))
\t\treturn;

\tddr_idx = packed & 0xfU;
\tllcc_idx = (packed >> 4) & 0xfU;
\tddr_ceil_idx = (packed >> 8) & 0xfU;
\tllcc_ceil_idx = (packed >> 12) & 0xfU;
\tgate_en = !!(packed & CHAOS_DCVS_PACK_GATE);

\tddr_tgt = chaos_dcvs_opp_khz(DCVS_DDR, ddr_idx);
\tllcc_tgt = chaos_dcvs_opp_khz(DCVS_LLCC, llcc_idx);
\tddr_ceil = ddr_ceil_idx ? chaos_dcvs_opp_khz(DCVS_DDR, ddr_ceil_idx - 1U) : 0U;
\tllcc_ceil = llcc_ceil_idx ? chaos_dcvs_opp_khz(DCVS_LLCC, llcc_ceil_idx - 1U) : 0U;

\traw_spin_lock_irqsave(&chaos_fp_lock, flags);
\tchaos_fp_target[DCVS_DDR] = ddr_tgt;
\tchaos_fp_target[DCVS_LLCC] = llcc_tgt;
\tWRITE_ONCE(chaos_soc_ctrl.dcvs_ddr_ceil_khz, ddr_ceil);
\tWRITE_ONCE(chaos_soc_ctrl.dcvs_llcc_ceil_khz, llcc_ceil);
\tWRITE_ONCE(chaos_fp_gate_en, gate_en);

\tp_ddr = get_dcvs_path(DCVS_DDR, DCVS_FAST_PATH);
\tp_llcc = get_dcvs_path(DCVS_LLCC, DCVS_FAST_PATH);
\tif (p_ddr && p_ddr->commit_dcvs_freqs) {{
\t\teff_ddr = chaos_memlat_last[DCVS_DDR];
\t\tif (gate_en && ddr_ceil && eff_ddr > ddr_ceil)
\t\t\teff_ddr = ddr_ceil;
\t\tif (ddr_tgt > eff_ddr)
\t\t\teff_ddr = ddr_tgt;
\t\tnew_freqs[DCVS_DDR].hw_type = DCVS_DDR;
\t\tnew_freqs[DCVS_DDR].ib = get_target_freq(p_ddr, eff_ddr);
\t\tif (new_freqs[DCVS_DDR].ib != p_ddr->cur_freq.ib) {{
\t\t\tcommit_mask |= BIT(DCVS_DDR);
\t\t\tcommit_p = p_ddr;
\t\t}}
\t}}
\tif (p_llcc && p_llcc->commit_dcvs_freqs) {{
\t\teff_llcc = chaos_memlat_last[DCVS_LLCC];
\t\tif (gate_en && llcc_ceil && eff_llcc > llcc_ceil)
\t\t\teff_llcc = llcc_ceil;
\t\tif (llcc_tgt > eff_llcc)
\t\t\teff_llcc = llcc_tgt;
\t\tnew_freqs[DCVS_LLCC].hw_type = DCVS_LLCC;
\t\tnew_freqs[DCVS_LLCC].ib = get_target_freq(p_llcc, eff_llcc);
\t\tif (new_freqs[DCVS_LLCC].ib != p_llcc->cur_freq.ib) {{
\t\t\tcommit_mask |= BIT(DCVS_LLCC);
\t\t\tif (!commit_p)
\t\t\t\tcommit_p = p_llcc;
\t\t}}
\t}}
\tif (commit_mask && commit_p) {{
\t\tif (commit_p->commit_dcvs_freqs(commit_p, new_freqs, commit_mask) == 0)
\t\t\tatomic64_inc(&chaos_soc_ctrl.dcvs_fp_kicks);
\t}}
\traw_spin_unlock_irqrestore(&chaos_fp_lock, flags);

\tif (READ_ONCE(chaos_dcvs_reg) && !READ_ONCE(chaos_fp_slow_cleared)) {{
\t\tWRITE_ONCE(chaos_fp_slow_cleared, true);
\t\tmod_delayed_work(system_wq, &chaos_dcvs_decay_work, 0);
\t}}
}}

static void chaos_dcvs_apply_boost(u32 pct)
{{
\tstruct dcvs_freq votes[NUM_DCVS_HW_TYPES] = {{}};
\tu64 now = ktime_get_ns();
\tu32 mask = 0;

\tif (!dcvs_data || !dcvs_data->inited || !pct)
\t\treturn;
\tif (pct & CHAOS_DCVS_PACK_FLAG) {{
\t\tchaos_dcvs_fp_apply(pct);
\t\treturn;
\t}}
\tmutex_lock(&chaos_dcvs_lock);
\tif (now - chaos_dcvs_last_ns < 16000000ULL) {{
\t\tmutex_unlock(&chaos_dcvs_lock);
\t\treturn;
\t}}
\tif (!chaos_dcvs_reg) {{
\t\tif (qcom_dcvs_register_voter(chaos_dcvs_voter, DCVS_DDR, DCVS_SLOW_PATH) == 0)
\t\t\tqcom_dcvs_hw_minmax_get(DCVS_DDR, &chaos_ddr_min, &chaos_ddr_max);
\t\tif (qcom_dcvs_register_voter(chaos_dcvs_voter, DCVS_LLCC, DCVS_SLOW_PATH) == 0)
\t\t\tqcom_dcvs_hw_minmax_get(DCVS_LLCC, &chaos_llcc_min, &chaos_llcc_max);
\t\tchaos_dcvs_reg = true;
\t}}
\tWRITE_ONCE(chaos_fp_slow_cleared, false);
\tif (pct > 85)
\t\tpct = 85;
\tif (chaos_ddr_max > chaos_ddr_min) {{
\t\tvotes[DCVS_DDR].hw_type = DCVS_DDR;
\t\tvotes[DCVS_DDR].ib = chaos_ddr_min +
\t\t\tdiv_u64((u64)(chaos_ddr_max - chaos_ddr_min) * pct, 100);
\t\tmask |= BIT(DCVS_DDR);
\t}}
\tif (chaos_llcc_max > chaos_llcc_min) {{
\t\tvotes[DCVS_LLCC].hw_type = DCVS_LLCC;
\t\tvotes[DCVS_LLCC].ib = chaos_llcc_min +
\t\t\tdiv_u64((u64)(chaos_llcc_max - chaos_llcc_min) * pct, 100);
\t\tmask |= BIT(DCVS_LLCC);
\t}}
\tif (mask) {{
\t\tqcom_dcvs_update_votes(chaos_dcvs_voter, votes, mask, DCVS_SLOW_PATH);
\t\tchaos_dcvs_last_ns = now;
\t\tatomic64_inc(&chaos_soc_ctrl.dcvs_kicks);
\t\tmod_delayed_work(system_wq, &chaos_dcvs_decay_work, msecs_to_jiffies(45));
\t}}
\tmutex_unlock(&chaos_dcvs_lock);
}}
"""

# Self-heal legacy v1/v2 DCVS injection if src/soc was not reset
_dcvs_p = os.path.join(S, "drivers/soc/qcom/dcvs/dcvs.c")
if os.path.exists(_dcvs_p):
    with open(_dcvs_p, encoding="utf-8", errors="surrogateescape", newline="") as _f:
        _ds = _f.read()
    for _old_mark in (MARK, MARK_V2):
        if _old_mark in _ds and MARK_V3 not in _ds:
            _i0 = _ds.index(_old_mark)
            _end = "\t\tmod_delayed_work(system_wq, &chaos_dcvs_decay_work, msecs_to_jiffies(45));\n\t}\n\tmutex_unlock(&chaos_dcvs_lock);\n}\n"
            _ds = _ds[:_i0] + _ds[_ds.index(_end, _i0) + len(_end):]
            with open(_dcvs_p, "w", encoding="utf-8", errors="surrogateescape", newline="") as _f:
                _f.write(_ds)
            break

_PAS_HEAD = '\t\tif (!node) {\n\t\t\tdev_err(adsp->dev, "missing shareable memory-region %d\\n", offset);\n\t\t\treturn -EINVAL;\n\t\t}\n\n'
_PAS_TAIL = "\t\tret = of_address_to_resource(node, 0, &r);\n"
_PAS_FOR = "\tfor (offset = 0; offset < adsp->region_assign_count; ++offset) {\n"
_GDSC = "\tif (sc->flags & ALWAYS_ON)\n\t\tsc->pd.flags |= GENPD_FLAG_ALWAYS_ON;\n"

LLCC_MARK = "/* op13 fork: chaos-soc llcc_heuristics SCID boost (opt/soc_fix.py) */"
LLCC_BODY = f"""
{LLCC_MARK}
static struct scid_heuristics_params chaos_llcc_def;
static bool chaos_llcc_ready;
static u32 chaos_llcc_boosted;
static u64 chaos_llcc_last_ns;
static DEFINE_MUTEX(chaos_llcc_lock);

static void chaos_llcc_decay_fn(struct work_struct *work)
{{
\tmutex_lock(&chaos_llcc_lock);
\tif (chaos_llcc_ready && chaos_llcc_boosted && ops && ph) {{
\t\tqcom_llcc_set_params(&chaos_llcc_def, HEURISTICS_INIT);
\t\tchaos_llcc_boosted = 0;
\t}}
\tmutex_unlock(&chaos_llcc_lock);
}}
static DECLARE_DELAYED_WORK(chaos_llcc_decay_work, chaos_llcc_decay_fn);

static void chaos_llcc_apply_boost(u32 level)
{{
\tstruct scid_heuristics_params p;
\tu64 now = ktime_get_ns();
\tint i, doms;

\tif (!level)
\t\treturn;
\tmutex_lock(&chaos_llcc_lock);
\tif (!chaos_llcc_ready || !ops || !ph || !chaos_llcc_def.scid_heuristics_enabled) {{
\t\tmutex_unlock(&chaos_llcc_lock);
\t\treturn;
\t}}
\tif (chaos_llcc_boosted >= level && now - chaos_llcc_last_ns < 16000000ULL) {{
\t\tmod_delayed_work(system_wq, &chaos_llcc_decay_work, msecs_to_jiffies(120));
\t\tmutex_unlock(&chaos_llcc_lock);
\t\treturn;
\t}}
\tp = chaos_llcc_def;
\tdoms = min_t(int, number_of_domains, CD_MAX);
\tfor (i = 0; i < doms; i++) {{
\t\tu32 tgt_idx = (level >= 2U) ? 2U : (i == 0 ? 4U : 2U);

\t\tif (p.freq_idx[i] > tgt_idx)
\t\t\tp.freq_idx[i] = tgt_idx;
\t\tif (p.freq_idx_residency[i] > 500U)
\t\t\tp.freq_idx_residency[i] = 500U;
\t}}
\tif (qcom_llcc_set_params(&p, HEURISTICS_INIT) == 0) {{
\t\tchaos_llcc_boosted = level;
\t\tchaos_llcc_last_ns = now;
\t\tatomic64_inc(&chaos_soc_ctrl.llcc_kicks);
\t\tmod_delayed_work(system_wq, &chaos_llcc_decay_work, msecs_to_jiffies(120));
\t}}
\tmutex_unlock(&chaos_llcc_lock);
}}
"""

for _edit in (
    ("drivers/firmware/arm_scmi/qcom_scmi_vendor.c",
     "#define\tSCMI_MAX_TX_RX_SIZE\t\t128\n",
     "#define\tSCMI_MAX_TX_RX_SIZE\t\t0\t/* op13: 6.18 shmem max_msg_size=104; 0 uses transport max (opt/soc_fix.py) */\n",
     "6.18 shmem max_msg_size=104"),
    ("drivers/soc/qcom/dcvs/dcvs.c", "#include <soc/qcom/dcvs.h>\n",
     "#include <soc/qcom/dcvs.h>\n#include <linux/workqueue.h>\n#include <linux/jiffies.h>\n#include <linux/chaos_soc.h>\n",
     "#include <linux/chaos_soc.h>"),
    ("drivers/soc/qcom/dcvs/dcvs.c", "static struct qcom_dcvs_data\t*dcvs_data;\n",
     "static struct qcom_dcvs_data\t*dcvs_data;\n" + DCVS_BODY, MARK_V3),
    ("drivers/soc/qcom/dcvs/dcvs.c",
     "\t\tlist_for_each_entry(voter, &path->voter_list, node) {\n"
     "\t\t\tif (!strcmp(voter->name, name)) {\n"
     "\t\t\t\tfound = true;\n"
     "\t\t\t\tvoter->freq.ib = votes[i].ib;\n"
     "\t\t\t\tvoter->freq.ab = votes[i].ab;\n"
     "\t\t\t}\n"
     "\t\t\tnew_freq.ib = max(voter->freq.ib, new_freq.ib);\n"
     "\t\t\tnew_freq.ab += voter->freq.ab;\n"
     "\t\t}\n",
     "\t\tlist_for_each_entry(voter, &path->voter_list, node) {\n"
     "\t\t\tu32 vib;\n\n"
     "\t\t\tif (!strcmp(voter->name, name)) {\n"
     "\t\t\t\tfound = true;\n"
     "\t\t\t\tvoter->freq.ib = votes[i].ib;\n"
     "\t\t\t\tvoter->freq.ab = votes[i].ab;\n"
     "\t\t\t}\n"
     "\t\t\tvib = voter->freq.ib;\n"
     "\t\t\t/* op13 M18: cap bwmon secondary DDR spike under chaos 4-rail gate (opt/soc_fix.py) */\n"
     "\t\t\tif (hw_type == DCVS_DDR && chaos_dcvs_gate_active() &&\n"
     "\t\t\t    strstr(voter->name, \"bwmon\")) {\n"
     "\t\t\t\tu32 ceil = READ_ONCE(chaos_soc_ctrl.dcvs_ddr_ceil_khz);\n\n"
     "\t\t\t\tif (ceil && vib > ceil) {\n"
     "\t\t\t\t\tvib = ceil;\n"
     "\t\t\t\t\tatomic64_inc(&chaos_soc_ctrl.bwmon_gated);\n"
     "\t\t\t\t}\n"
     "\t\t\t}\n"
     "\t\t\tnew_freq.ib = max(vib, new_freq.ib);\n"
     "\t\t\tnew_freq.ab += voter->freq.ab;\n"
     "\t\t}\n",
     "op13 M18: cap bwmon secondary DDR spike"),
    ("drivers/soc/qcom/dcvs/dcvs.c",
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
     "}\n",
     "static int qcom_dcvs_fp_update(const char *name, struct dcvs_freq *votes,\n"
     "\t\t\t\t\t\tu32 update_mask)\n"
     "{\n"
     "\tint i, ret = 0;\n"
     "\tu32 commit_mask = 0;\n"
     "\tstruct dcvs_voter *voter;\n"
     "\tstruct dcvs_path *path = NULL;\n"
     "\tstruct dcvs_freq new_freqs[NUM_DCVS_HW_TYPES];\n"
     "\tenum dcvs_hw_type hw_type;\n"
     "\tunsigned long fp_flags;\n\n"
     "\tif (!name || !votes || !update_mask)\n"
     "\t\treturn -EINVAL;\n\n"
     "\t/* op13 M18: serialize DCVS_FAST_PATH + chaos 4-rail memlat gate (opt/soc_fix.py) */\n"
     "\traw_spin_lock_irqsave(&chaos_fp_lock, fp_flags);\n"
     "\tfor (i = 0; i < NUM_DCVS_HW_TYPES; i++) {\n"
     "\t\tu32 eff_ib;\n\n"
     "\t\tif (!(update_mask & BIT(i)))\n"
     "\t\t\tcontinue;\n"
     "\t\thw_type = votes[i].hw_type;\n"
     "\t\tpath = get_dcvs_path(hw_type, DCVS_FAST_PATH);\n"
     "\t\t/* fast path requires votes be passed in correct order */\n"
     "\t\tif (!path || i != hw_type) {\n"
     "\t\t\traw_spin_unlock_irqrestore(&chaos_fp_lock, fp_flags);\n"
     "\t\t\treturn -EINVAL;\n"
     "\t\t}\n\n"
     "\t\t/* should match one and only voter in list */\n"
     "\t\tvoter = list_first_entry(&path->voter_list, struct dcvs_voter,\n"
     "\t\t\t\t\t\t\t\t\tnode);\n"
     "\t\tif (!voter || strcmp(voter->name, name)) {\n"
     "\t\t\traw_spin_unlock_irqrestore(&chaos_fp_lock, fp_flags);\n"
     "\t\t\treturn -EINVAL;\n"
     "\t\t}\n\n"
     "\t\t/* no aggregation required since only single client allowed */\n"
     "\t\teff_ib = chaos_dcvs_fp_filter(hw_type, votes[i].ib);\n"
     "\t\tnew_freqs[i].ib = get_target_freq(path, eff_ib);\n"
     "\t\tif (new_freqs[i].ib != path->cur_freq.ib)\n"
     "\t\t\tcommit_mask |= BIT(i);\n"
     "\t\ttrace_qcom_dcvs_update(name, hw_type, path->type, eff_ib,\n"
     "\t\t\t\t\tnew_freqs[i].ib, 0, 0, 0);\n"
     "\t}\n\n"
     "\tif (commit_mask && path)\n"
     "\t\tret = path->commit_dcvs_freqs(path, new_freqs, commit_mask);\n"
     "\traw_spin_unlock_irqrestore(&chaos_fp_lock, fp_flags);\n\n"
     "\treturn ret;\n"
     "}\n",
     "op13 M18: serialize DCVS_FAST_PATH"),
    ("drivers/soc/qcom/dcvs/dcvs.c", "\tdcvs_data->inited = true;\n",
     "\tdcvs_data->inited = true;\n"
     "\tWRITE_ONCE(chaos_dcvs_kick_fn, chaos_dcvs_apply_boost);\n"
     "\tWRITE_ONCE(chaos_dcvs_fp_kick_fn, chaos_dcvs_fp_apply);\n",
     "WRITE_ONCE(chaos_dcvs_fp_kick_fn, chaos_dcvs_fp_apply);"),
    ("drivers/soc/qcom/llcc_heuristics.c", "#include <linux/of.h>\n",
     "#include <linux/of.h>\n#include <linux/mutex.h>\n#include <linux/workqueue.h>\n#include <linux/jiffies.h>\n#include <linux/ktime.h>\n#include <linux/chaos_soc.h>\n",
     "#include <linux/chaos_soc.h>"),
    ("drivers/soc/qcom/llcc_heuristics.c",
     "static int qcom_llcc_set_params(struct scid_heuristics_params *param, u32 param_id)\n{\n\treturn ops->set_param(ph, param, SCID_HEURISTICS_SCMI_STR, param_id,\n\t\t\t\tsizeof(struct scid_heuristics_params));\n}\n",
     "static int qcom_llcc_set_params(struct scid_heuristics_params *param, u32 param_id)\n{\n\treturn ops->set_param(ph, param, SCID_HEURISTICS_SCMI_STR, param_id,\n\t\t\t\tsizeof(struct scid_heuristics_params));\n}\n" + LLCC_BODY,
     LLCC_MARK),
    ("drivers/soc/qcom/llcc_heuristics.c",
     "\tplatform_set_drvdata(pdev, heuristics_data);\n\n\treturn 0;\n}\n\nstatic int heuristics_set_param_v2(",
     "\tplatform_set_drvdata(pdev, heuristics_data);\n"
     "\tmutex_lock(&chaos_llcc_lock);\n"
     "\tchaos_llcc_def = *heuristics_param;\n"
     "\tchaos_llcc_boosted = 0;\n"
     "\tchaos_llcc_ready = true;\n"
     "\tmutex_unlock(&chaos_llcc_lock);\n"
     "\tWRITE_ONCE(chaos_llcc_kick_fn, chaos_llcc_apply_boost);\n\n"
     "\treturn 0;\n}\n\nstatic int heuristics_set_param_v2(",
     "WRITE_ONCE(chaos_llcc_kick_fn, chaos_llcc_apply_boost);"),
    ("drivers/soc/qcom/llcc_heuristics.c",
     "static void heuristics_scid_remove(struct platform_device *pdev)\n{\n\tbool flag = false;\n",
     "static void heuristics_scid_remove(struct platform_device *pdev)\n{\n\tbool flag = false;\n\n"
     "\tchaos_llcc_unregister();\n"
     "\tmutex_lock(&chaos_llcc_lock);\n"
     "\tchaos_llcc_ready = false;\n"
     "\tmutex_unlock(&chaos_llcc_lock);\n"
     "\tcancel_delayed_work_sync(&chaos_llcc_decay_work);\n",
     "chaos_llcc_unregister();"),
    ("drivers/clk/qcom/gdsc.c", _GDSC,
     "\tsc->pd.flags |= GENPD_FLAG_NO_STAY_ON;\t/* op13: 6.18 stay_on fix */\n" + _GDSC,
     "GENPD_FLAG_NO_STAY_ON"),
    # upstream/dev 219eae2 + op13 s2idle fix: avoid double qdss clock disable on AMBA CoreSight
    # funnel/replicator/stm AND prevent PM core smart_suspend from marking 10963000.funnel active
    # during s2idle resume without re-enabling AMBA pcdev->pclk (fixes 900+ qdss WARN floods).
    ("drivers/hwtracing/coresight/coresight-funnel.c",
     "\tdrvdata->pclk = coresight_get_enable_apb_pclk(dev);\n"
     "\tif (IS_ERR(drvdata->pclk))\n"
     "\t\treturn -ENODEV;\n",
     "\tif (dev_is_platform(dev)) {\t/* op13: AMBA bus already manages pcdev->pclk (qdss) */\n"
     "\t\tdrvdata->pclk = coresight_get_enable_apb_pclk(dev);\n"
     "\t\tif (IS_ERR(drvdata->pclk))\n"
     "\t\t\treturn -ENODEV;\n"
     "\t}\n",
     "AMBA bus already manages pcdev->pclk"),
    ("drivers/hwtracing/coresight/coresight-funnel.c",
     "static const struct dev_pm_ops funnel_dev_pm_ops = {\n"
     "\tSET_RUNTIME_PM_OPS(funnel_runtime_suspend, funnel_runtime_resume, NULL)\n"
     "};\n",
     "static const struct dev_pm_ops funnel_dev_pm_ops = {\n"
     "\tSET_RUNTIME_PM_OPS(funnel_runtime_suspend, funnel_runtime_resume, NULL)\n"
     "\t/* op13: keep suspended AMBA funnel suspended across s2idle (no unmatched qdss disable) */\n"
     "\tSET_NOIRQ_SYSTEM_SLEEP_PM_OPS(pm_runtime_force_suspend, pm_runtime_force_resume)\n"
     "};\n",
     "pm_runtime_force_suspend"),
    ("drivers/hwtracing/coresight/coresight-replicator.c",
     "\tdrvdata->pclk = coresight_get_enable_apb_pclk(dev);\n"
     "\tif (IS_ERR(drvdata->pclk))\n"
     "\t\treturn -ENODEV;\n",
     "\tif (dev_is_platform(dev)) {\t/* op13: AMBA bus already manages pcdev->pclk (qdss) */\n"
     "\t\tdrvdata->pclk = coresight_get_enable_apb_pclk(dev);\n"
     "\t\tif (IS_ERR(drvdata->pclk))\n"
     "\t\t\treturn -ENODEV;\n"
     "\t}\n",
     "AMBA bus already manages pcdev->pclk"),
    ("drivers/hwtracing/coresight/coresight-stm.c",
     "\tdrvdata->pclk = coresight_get_enable_apb_pclk(dev);\n"
     "\tif (IS_ERR(drvdata->pclk))\n"
     "\t\treturn -ENODEV;\n",
     "\tif (dev_is_platform(dev)) {\t/* op13: AMBA bus already manages pcdev->pclk (qdss) */\n"
     "\t\tdrvdata->pclk = coresight_get_enable_apb_pclk(dev);\n"
     "\t\tif (IS_ERR(drvdata->pclk))\n"
     "\t\t\treturn -ENODEV;\n"
     "\t}\n",
     "AMBA bus already manages pcdev->pclk"),
    # upstream/dev e554cce: release PMIC rail boot votes (except gfx.lvl, mxc.lvl, ldob11)
    ("drivers/regulator/rpmh-regulator.c",
     "static struct platform_driver rpmh_regulator_driver = {\n",
     "/* op13: three rails keep their boot vote (opt/soc_fix.py) */\n"
     "static void op13_rpmh_regulator_sync_state(struct device *dev)\n"
     "{\n"
     "\tstatic const char * const keep[] = { \"gfx.lvl\", \"mxc.lvl\", \"ldob11\" };\n"
     "\tconst char *name;\n\n"
     "\tif (!of_property_read_string(dev->of_node, \"qcom,resource-name\", &name) &&\n"
     "\t    match_string(keep, ARRAY_SIZE(keep), name) >= 0)\n"
     "\t\treturn;\n\n"
     "\tregulator_proxy_consumer_sync_state(dev);\n"
     "}\n\n"
     "static struct platform_driver rpmh_regulator_driver = {\n",
     "op13_rpmh_regulator_sync_state"),
    ("drivers/regulator/rpmh-regulator.c",
     "\t\t.sync_state\t= regulator_proxy_consumer_sync_state,\n",
     "\t\t.sync_state\t= op13_rpmh_regulator_sync_state,\n",
     ".sync_state\t= op13_rpmh_regulator_sync_state"),
    ("drivers/remoteproc/qcom_q6v5_pas.c", _PAS_HEAD + _PAS_TAIL,
     _PAS_HEAD + "\t\tif (!of_device_is_available(node)) {\n\t\t\tof_node_put(node);\n\t\t\tcontinue;\n\t\t}\n\n" + _PAS_TAIL,
     "of_device_is_available(node)"),
    ("drivers/remoteproc/qcom_q6v5_pas.c", _PAS_FOR + "\t\tperm.vmid = QCOM_SCM_VMID_HLOS;\n",
     _PAS_FOR + "\t\tif (!adsp->region_assign_size[offset])\n\t\t\tcontinue;\n\t\tperm.vmid = QCOM_SCM_VMID_HLOS;\n",
     "if (!adsp->region_assign_size[offset])"),
    ("drivers/input/misc/qcom-hv-haptics.c",
     "#ifdef OPLUS_FEATURE_CHG_BASIC\n#undef dev_dbg\n#define dev_dbg dev_err\n#endif",
     "/* op13: dev_dbg stays debug (opt/soc_fix.py) */", "dev_dbg stays debug"),
    ("drivers/input/misc/qcom-hv-haptics.c",
     '\t\tdev_err(chip->dev, "aac fill time %d\\n", fill);',
     '\t\tdev_dbg(chip->dev, "aac fill time %d\\n", fill);',
     'dev_dbg(chip->dev, "aac fill time %d\\n", fill);'),
    # M22: keep UFS main IRQ & MCQ ESI queues off nohz_full Prime sanctuary (CPU 6-7 -> clean C0 2-5)
    ("drivers/ufs/host/ufs-qcom.c",
     "#include <linux/cpu.h>\n",
     "#include <linux/cpu.h>\n#include <linux/sched/isolation.h>\n",
     "#include <linux/sched/isolation.h>"),
    ("drivers/ufs/host/ufs-qcom.c",
     "\t/* If device includes perf mask, enable dynamic irq affinity feature */\n"
     "\tif (host->perf_mask.bits[0])\n"
     "\t\thost->irq_affinity_support = true;\n",
     "\t/* op13 M22: keep UFS perf/def IRQ masks off nohz_full Prime cores (opt/soc_fix.py) */\n"
     "\tif (housekeeping_enabled(HK_TYPE_TICK)) {\n"
     "\t\tconst struct cpumask *hk = housekeeping_cpumask(HK_TYPE_TICK);\n"
     "\t\tcpumask_t clean_c0;\n"
     "\t\tint c;\n\n"
     "\t\tcpumask_clear(&clean_c0);\n"
     "\t\tfor_each_cpu(c, hk) {\n"
     "\t\t\tif (c >= 2)\n"
     "\t\t\t\tcpumask_set_cpu(c, &clean_c0);\n"
     "\t\t}\n"
     "\t\tcpumask_and(&host->perf_mask, &host->perf_mask, hk);\n"
     "\t\tif (cpumask_empty(&host->perf_mask))\n"
     "\t\t\tcpumask_copy(&host->perf_mask,\n"
     "\t\t\t\t     cpumask_empty(&clean_c0) ? hk : &clean_c0);\n"
     "\t\tcpumask_and(&host->def_mask, &host->def_mask, hk);\n"
     "\t\tif (cpumask_empty(&host->def_mask))\n"
     "\t\t\tcpumask_copy(&host->def_mask, hk);\n"
     "\t}\n\n"
     "\t/* If device includes perf mask, enable dynamic irq affinity feature */\n"
     "\tif (host->perf_mask.bits[0])\n"
     "\t\thost->irq_affinity_support = true;\n",
     "op13 M22: keep UFS perf/def IRQ masks off nohz_full Prime cores"),
    ("drivers/ufs/host/ufs-qcom.c",
     "\t\tif (ufs_qcom_partial_cpu_found(host))\n"
     "\t\t\tufs_qcom_update_esi_affinity_mask(host, num_cqs);\n\n"
     "\t\t/* Ensure the esi-mask only includes possible CPUs. */\n",
     "\t\tif (ufs_qcom_partial_cpu_found(host))\n"
     "\t\t\tufs_qcom_update_esi_affinity_mask(host, num_cqs);\n\n"
     "\t\t/* op13 M22: remap UFS MCQ ESI queues off nohz_full Prime cores (7 -> 5) (opt/soc_fix.py) */\n"
     "\t\tif (housekeeping_enabled(HK_TYPE_TICK)) {\n"
     "\t\t\tconst struct cpumask *hk = housekeeping_cpumask(HK_TYPE_TICK);\n"
     "\t\t\tunsigned int repl = cpumask_last(hk);\n\n"
     "\t\t\tif (repl < nr_cpu_ids) {\n"
     "\t\t\t\tcpumask_clear(&host->esi_mask);\n"
     "\t\t\t\tfor (i = 0; i < num_cqs; i++) {\n"
     "\t\t\t\t\tif (!housekeeping_test_cpu(host->esi_affinity_mask[i],\n"
     "\t\t\t\t\t\t\t\t   HK_TYPE_TICK))\n"
     "\t\t\t\t\t\thost->esi_affinity_mask[i] = repl;\n"
     "\t\t\t\t\tcpumask_set_cpu(host->esi_affinity_mask[i],\n"
     "\t\t\t\t\t\t\t&host->esi_mask);\n"
     "\t\t\t\t}\n"
     "\t\t\t}\n"
     "\t\t}\n\n"
     "\t\t/* Ensure the esi-mask only includes possible CPUs. */\n",
     "op13 M22: remap UFS MCQ ESI queues off nohz_full Prime cores"),
    # M27: WALT-free ARMv8.4+ CPU MPAM (L2_0/L2_1 + SLC PARTID switching)
    # Decouple cpu_mpam.c from sched-walt via task->android_vendor_data1[0],
    # add per-CPU PARTID cache (invalidated on idle wakeup AND CPU_PM_EXIT),
    # preserve/restore MPAM1_EL1.MPAMEN, and guard find_task_by_vpid with rcu_read_lock().
    ("drivers/soc/qcom/mpam/cpu_mpam.c",
     "#include <linux/sched/walt.h>\n",
     "#include <linux/cpu_pm.h>\n#include <linux/percpu.h>\n#include <linux/sched/signal.h>\n"
     "#include <asm/cpufeature.h>\n"
     "/* op13 M27: WALT-free cpu_mpam via task->android_vendor_data1[0] (opt/soc_fix.py) */\n"
     "static DEFINE_PER_CPU(u8, cpu_mpam_last_partid) = 0xff;\n"
     "static u64 cpu_mpam1_en_bit;\n\n"
     "static int cpu_mpam_pm_notify(struct notifier_block *nb, unsigned long cmd, void *v)\n"
     "{\n"
     "\tif (cmd == CPU_PM_EXIT || cmd == CPU_CLUSTER_PM_EXIT)\n"
     "\t\t__this_cpu_write(cpu_mpam_last_partid, 0xff);\n"
     "\treturn NOTIFY_OK;\n"
     "}\n\n"
     "static struct notifier_block cpu_mpam_pm_nb = {\n"
     "\t.notifier_call = cpu_mpam_pm_notify,\n"
     "};\n\n"
     "static inline u8 chaos_mpam_get_partid(const struct task_struct *p)\n"
     "{\n"
     "\treturn (u8)(READ_ONCE(p->android_vendor_data1[0]) & 0xffULL);\n"
     "}\n\n"
     "static inline void chaos_mpam_set_partid(struct task_struct *p, u8 part_id)\n"
     "{\n"
     "\tWRITE_ONCE(p->android_vendor_data1[0],\n"
     "\t\t   (READ_ONCE(p->android_vendor_data1[0]) & ~0xffULL) | (u64)part_id);\n"
     "}\n",
     "op13 M27: WALT-free cpu_mpam"),
    ("drivers/soc/qcom/mpam/cpu_mpam.c",
     "static void cpu_mpam_partition_transfer(int old, int new)\n"
     "{\n"
     "\tstruct task_struct *p, *t;\n"
     "\tstruct walt_task_struct *wts;\n\n"
     "\tif (old == new)\n"
     "\t\treturn;\n\n"
     "\trcu_read_lock();\n"
     "\tfor_each_process_thread(p, t) {\n"
     "\t\twts = (struct walt_task_struct *)android_task_vendor_data(t);\n"
     "\t\tif (wts->mpam_part_id == old)\n"
     "\t\t\twts->mpam_part_id = new;\n"
     "\t}\n"
     "\trcu_read_unlock();\n"
     "}\n",
     "static void cpu_mpam_partition_transfer(int old, int new)\n"
     "{\n"
     "\tstruct task_struct *p, *t;\n\n"
     "\tif (old == new)\n"
     "\t\treturn;\n\n"
     "\trcu_read_lock();\n"
     "\tfor_each_process_thread(p, t) {\n"
     "\t\tif (chaos_mpam_get_partid(t) == old)\n"
     "\t\t\tchaos_mpam_set_partid(t, (u8)new);\n"
     "\t}\n"
     "\trcu_read_unlock();\n"
     "}\n",
     "if (chaos_mpam_get_partid(t) == old)"),
    ("drivers/soc/qcom/mpam/cpu_mpam.c",
     "static ssize_t cpu_mpam_tasks_show(struct config_item *item, char *page)\n"
     "{\n"
     "\tint part_id;\n"
     "\tssize_t len = 0;\n"
     "\tstruct task_struct *p, *t;\n"
     "\tstruct walt_task_struct *wts;\n\n"
     "\tpart_id = get_part_id(item);\n"
     "\trcu_read_lock();\n"
     "\tfor_each_process_thread(p, t) {\n"
     "\t\twts = (struct walt_task_struct *)android_task_vendor_data(t);\n"
     "\t\tif (wts->mpam_part_id == part_id)\n"
     "\t\t\tlen += scnprintf(page + len, PAGE_SIZE - len, \"%d \", t->pid);\n"
     "\t}\n"
     "\trcu_read_unlock();\n",
     "static ssize_t cpu_mpam_tasks_show(struct config_item *item, char *page)\n"
     "{\n"
     "\tint part_id;\n"
     "\tssize_t len = 0;\n"
     "\tstruct task_struct *p, *t;\n\n"
     "\tpart_id = get_part_id(item);\n"
     "\trcu_read_lock();\n"
     "\tfor_each_process_thread(p, t) {\n"
     "\t\tif (chaos_mpam_get_partid(t) == part_id)\n"
     "\t\t\tlen += scnprintf(page + len, PAGE_SIZE - len, \"%d \", t->pid);\n"
     "\t}\n"
     "\trcu_read_unlock();\n",
     "if (chaos_mpam_get_partid(t) == part_id)"),
    ("drivers/soc/qcom/mpam/cpu_mpam.c",
     "\tstruct task_struct *p;\n"
     "\tstruct walt_task_struct *wts;\n\n"
     "\tpart_id = get_part_id(item);\n"
     "\tkbuf = (char *)page;\n"
     "\twhile ((token = strsep(&kbuf, \" \")) != NULL) {\n"
     "\t\tret = kstrtouint(token, 10, &pid_input);\n"
     "\t\tif (ret < 0) {\n"
     "\t\t\tpr_err(\"invalid argument\\n\");\n"
     "\t\t\tgoto err;\n"
     "\t\t}\n\n"
     "\t\tp = find_task_by_vpid(pid_input);\n"
     "\t\tif (IS_ERR_OR_NULL(p)) {\n"
     "\t\t\tpr_err(\"pid %d not exist\\n\", pid_input);\n"
     "\t\t\tcontinue;\n"
     "\t\t}\n\n"
     "\t\twts = (struct walt_task_struct *)android_task_vendor_data(p);\n"
     "\t\twts->mpam_part_id = part_id;\n"
     "\t}\n",
     "\tstruct task_struct *p;\n\n"
     "\tpart_id = get_part_id(item);\n"
     "\tkbuf = (char *)page;\n"
     "\twhile ((token = strsep(&kbuf, \" \")) != NULL) {\n"
     "\t\tif (!*token)\n"
     "\t\t\tcontinue;\n"
     "\t\tret = kstrtouint(token, 10, &pid_input);\n"
     "\t\tif (ret < 0) {\n"
     "\t\t\tpr_err(\"invalid argument\\n\");\n"
     "\t\t\tgoto err;\n"
     "\t\t}\n\n"
     "\t\trcu_read_lock();\n"
     "\t\tp = find_task_by_vpid(pid_input);\n"
     "\t\tif (!IS_ERR_OR_NULL(p))\n"
     "\t\t\tchaos_mpam_set_partid(p, (u8)part_id);\n"
     "\t\trcu_read_unlock();\n"
     "\t}\n",
     "chaos_mpam_set_partid(p, (u8)part_id);"),
    ("drivers/soc/qcom/mpam/cpu_mpam.c",
     "static void cpu_mpam_write_partid(u8 part_id)\n"
     "{\n"
     "\tu64 reg;\n\n"
     "\tpart_id += PARTID_RESERVED;\n"
     "\treg = (part_id << PARTID_I_SHIFT) | (part_id << PARTID_D_SHIFT);\n\n"
     "\twrite_sysreg_s(reg, SYS_MPAM0_EL1);\n"
     "\twrite_sysreg_s(reg, SYS_MPAM1_EL1);\n"
     "}\n\n"
     "static void cpu_mpam_switch_task(void *unused, struct task_struct *prev,\n"
     "\t\t\t\t\t\t\tstruct task_struct *next)\n"
     "{\n"
     "\tstruct walt_task_struct *wts;\n\n"
     "\twts = (struct walt_task_struct *)android_task_vendor_data(next);\n"
     "\tcpu_mpam_write_partid(wts->mpam_part_id);\n"
     "}\n",
     "static void cpu_mpam_write_partid(u8 part_id)\n"
     "{\n"
     "\tu64 reg;\n\n"
     "\tif (unlikely(part_id >= PARTID_AVAILABLE))\n"
     "\t\tpart_id = PARTID_DEFAULT;\n"
     "\tif (__this_cpu_read(cpu_mpam_last_partid) == part_id)\n"
     "\t\treturn;\n"
     "\t__this_cpu_write(cpu_mpam_last_partid, part_id);\n\n"
     "\tpart_id += PARTID_RESERVED;\n"
     "\treg = ((u64)part_id << PARTID_I_SHIFT) | ((u64)part_id << PARTID_D_SHIFT);\n\n"
     "\twrite_sysreg_s(reg, SYS_MPAM0_EL1);\n"
     "\twrite_sysreg_s(reg | cpu_mpam1_en_bit, SYS_MPAM1_EL1);\n"
     "}\n\n"
     "static void cpu_mpam_switch_task(void *unused, struct task_struct *prev,\n"
     "\t\t\t\t\t\t\tstruct task_struct *next)\n"
     "{\n"
     "\t/* Invalidate per-CPU PARTID cache on idle wakeup (C-state PC resets MPAM0/1_EL1). */\n"
     "\tif (prev->pid == 0)\n"
     "\t\t__this_cpu_write(cpu_mpam_last_partid, 0xff);\n"
     "\tcpu_mpam_write_partid(chaos_mpam_get_partid(next));\n"
     "}\n",
     "__this_cpu_read(cpu_mpam_last_partid)"),
    ("drivers/soc/qcom/mpam/cpu_mpam.c",
     "\tregister_trace_android_vh_mpam_set(cpu_mpam_switch_task, NULL);\n",
     "\tcpu_pm_register_notifier(&cpu_mpam_pm_nb);\n"
     "\tregister_trace_android_vh_mpam_set(cpu_mpam_switch_task, NULL);\n",
     "cpu_pm_register_notifier(&cpu_mpam_pm_nb);"),
    ("drivers/soc/qcom/mpam/cpu_mpam.c",
     "\tunregister_trace_android_vh_mpam_set(cpu_mpam_switch_task, NULL);\n",
     "\tunregister_trace_android_vh_mpam_set(cpu_mpam_switch_task, NULL);\n"
     "\tcpu_pm_unregister_notifier(&cpu_mpam_pm_nb);\n",
     "cpu_pm_unregister_notifier(&cpu_mpam_pm_nb);"),
    ("drivers/soc/qcom/mpam/cpu_mpam.c",
     "\tif (!is_mpam_available()) {\n"
     "\t\tdev_err(&pdev->dev, \"MPAM feature is not available\\n\");\n"
     "\t\treturn -ENODEV;\n"
     "\t}\n",
     "\tif (!is_mpam_available()) {\n"
     "\t\tdev_err(&pdev->dev, \"MPAM feature is not available\\n\");\n"
     "\t\treturn -ENODEV;\n"
     "\t}\n"
     "\tcpu_mpam1_en_bit = read_sysreg_s(SYS_MPAM1_EL1) & BIT_ULL(63);\n"
     "\tif (!cpu_mpam1_en_bit && cpus_have_final_cap(ARM64_MPAM))\n"
     "\t\tcpu_mpam1_en_bit = BIT_ULL(63);\n",
     "cpu_mpam1_en_bit = read_sysreg_s"),
):
    edit_file(*_edit)

print(f"soc_fix: {applied} edits applied to {S}")
