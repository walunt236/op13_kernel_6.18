#!/usr/bin/env python3
"""Fork 专属 vendor 驱动源码修复（Rust ashmem 兼容、chaos 原生门控与传感器桥接；幂等）。"""
import os
import pathlib
import sys

args = sys.argv[1:]
IF_PRESENT, ONLY, SKIPS = False, None, []
while args and args[0].startswith("--"):
    if args[0] == "--if-present":
        IF_PRESENT, args = True, args[1:]
    elif args[0] == "--only":
        ONLY, args = args[1], args[2:]
    elif args[0] == "--skip":
        SKIPS.append(args[1])
        args = args[2:]
    else:
        sys.exit(f"vendor_fix: unknown option {args[0]}")
T = os.path.abspath(args[0])


def _ins(p, head, tail, mid, done): return (p, head + tail, head + mid + tail, done)
def _gate(p, head, tail, tag, ret="return;", post=""):
    mark = f"chaos-gate: {tag}"
    return _ins(p, head, tail, f"\t/* op13 fork: {mark} (opt/vendor_fix.py) */\n\tif (scx_enabled())\n\t\t{ret}\n{post}", mark)


_KGSL = "**/graphics-kernel/governor_msm_adreno_tz.c"
_LOCK = "**/synchronize/sched_assist_locking.c"
_CB = "**/cpufreq_bouncing/cpufreq_bouncing.c"
_FG = "**/frame_boost/frame_group.c"
_CFBT = "**/frame_boost/cfbt_boost.c"
_SAB = "**/sched_assist/sa_balance.c"
_SAF = "**/sched_assist/sa_fair.c"
_SA = "**/sched_assist/sched_assist.c"
_ADSP = "**/v2/charger_ic/oplus_hal_adsp.c"
_MSM_DRV = "**/display-drivers/msm/msm_drv.c"
_SDE_CRTC = "**/display-drivers/msm/sde/sde_crtc.c"
_SDE_FENCE = "**/display-drivers/msm/sde/sde_fence.c"
_CAM_TRACE = "**/camera-kernel/drivers/oplus/cam_sensor_module/cam_module_utils/cam_trace_custom.c"
_HWF_KBUILD = "**/mm-drivers/hw_fence/Kbuild"
_HWF_CONF = "**/mm-drivers/config/kalamammdrivers.conf"
_HWF_CONF_H = "**/mm-drivers/config/kalamammdriversconf.h"
_HWF_UTILS = "**/mm-drivers/hw_fence/src/hw_fence_drv_utils.c"
_SYNX_KBUILD = "**/synx-kernel/msm/Kbuild"

_KGSL_COND = (
    "static_branch_unlikely(&__scx_enabled) &&\n"
    "\t    (READ_ONCE(chaos_soc_ctrl.enable_mask) & CHAOS_SOC_EN_KGSL) &&\n"
    "\t    ktime_get_ns() < READ_ONCE(chaos_soc_ctrl.gpu_boost_until_ns)"
)
_KGSL_ZEROTZ_HELPER = (
    "/* op13 fork: chaos-soc kgsl zero-tz race-to-pace gov (opt/vendor_fix.py) */\n"
    "static u32 chaos_gpu_util_ewma;\n"
    "static u64 chaos_gpu_last_up_ns;\n"
    "static u32 chaos_gpu_down_hold;\n\n"
    "static int chaos_gpu_gov_level(struct devfreq *devfreq, int cur_level,\n"
    "\t\t\t       u64 total_us, u64 busy_us, int context_count,\n"
    "\t\t\t       bool allow_burst)\n"
    "{\n"
    "\tu64 now = ktime_get_ns();\n"
    "\tu32 util_pm = total_us ? (u32)min_t(u64, 1000ULL, div64_u64(busy_us * 1000ULL, total_us)) : 0U;\n"
    "\tu32 ewma = chaos_gpu_util_ewma, eff_util;\n"
    "\tu32 min_mhz = 0, max_mhz = 0, hr_pct = 114U, bonus = 0;\n"
    "\tu64 cur_hz, req_hz, eff_max_hz = 0, vp, vl;\n"
    "\tint max_lv = (int)devfreq->profile->max_state - 1;\n"
    "\tint target = max_lv, i;\n"
    "\tbool spike, deadline_urgent = false, high_cliff;\n\n"
    "\tif (max_lv < 0 || cur_level < 0 || cur_level > max_lv)\n"
    "\t\treturn cur_level;\n"
    "\tewma = (util_pm > ewma) ? ((ewma + util_pm) >> 1) : ((ewma * 3U + util_pm) >> 2);\n"
    "\tchaos_gpu_util_ewma = ewma;\n"
    "\tcur_hz = devfreq->profile->freq_table[cur_level];\n"
    "\thigh_cliff = cur_hz >= 650000000ULL;\n"
    "\tspike = (util_pm >= 920U) || (allow_burst && busy_us > CEILING);\n\n"
    "\tif (now < READ_ONCE(chaos_soc_ctrl.gpu_mpc_until_ns)) {\n"
    "\t\tsmp_rmb();\n"
    "\t\tmin_mhz = READ_ONCE(chaos_soc_ctrl.gpu_mpc_min_mhz);\n"
    "\t\tmax_mhz = READ_ONCE(chaos_soc_ctrl.gpu_mpc_max_mhz);\n"
    "\t\thr_pct = READ_ONCE(chaos_soc_ctrl.gpu_mpc_headroom_pct);\n"
    "\t\tif (hr_pct < 100U || hr_pct > 150U)\n"
    "\t\t\thr_pct = 114U;\n"
    "\t}\n"
    "\tvp = READ_ONCE(chaos_soc_ctrl.vsync_period_ns);\n"
    "\tvl = READ_ONCE(chaos_soc_ctrl.vsync_last_ns);\n"
    "\tif (vp >= 4000000ULL && vp <= 35000000ULL && vl && now > vl && (now - vl) < vp) {\n"
    "\t\tif ((now - vl) * 100ULL >= vp * 72ULL && max(ewma, util_pm) >= 680U) {\n"
    "\t\t\tdeadline_urgent = true;\n"
    "\t\t\tbonus = 8U;\n"
    "\t\t}\n"
    "\t}\n"
    "\tif (context_count > 1 && max(ewma, util_pm) >= 500U && bonus < 4U)\n"
    "\t\tbonus = 4U;\n"
    "\tif ((READ_ONCE(chaos_soc_ctrl.enable_mask) & CHAOS_SOC_EN_KGSL) &&\n"
    "\t    now < READ_ONCE(chaos_soc_ctrl.gpu_boost_until_ns)) {\n"
    "\t\tif (!high_cliff && bonus < 4U)\n"
    "\t\t\tbonus = 4U;\n"
    "\t\tif (!high_cliff || spike || deadline_urgent)\n"
    "\t\t\tchaos_gpu_down_hold = 0;\n"
    "\t}\n"
    "\t/* M11 Race-to-Pace: single dominant bonus (no 145% triple-stacking). */\n"
    "\thr_pct = min_t(u32, 128U, hr_pct + bonus);\n"
    "\tif (high_cliff && !spike && !deadline_urgent) {\n"
    "\t\tu32 cliff_cap = (cur_hz >= 850000000ULL) ? 114U : 118U;\n\n"
    "\t\tif (hr_pct > cliff_cap)\n"
    "\t\t\thr_pct = cliff_cap;\n"
    "\t\teff_util = ewma;\n"
    "\t} else {\n"
    "\t\teff_util = max(ewma, util_pm);\n"
    "\t}\n\n"
    "\tif (allow_burst && busy_us > CEILING) {\n"
    "\t\treq_hz = devfreq->profile->freq_table[0];\n"
    "\t} else {\n"
    "\t\treq_hz = div64_u64(cur_hz * (u64)eff_util * (u64)hr_pct, 100000ULL);\n"
    "\t\t/* 5ms emergency escape valve (and cold-start <450MHz instant ramp). */\n"
    "\t\tif (util_pm >= 950U)\n"
    "\t\t\treq_hz = max_t(u64, req_hz, cur_hz + (cur_hz >> 1));\n"
    "\t\telse if (util_pm >= 920U || deadline_urgent ||\n"
    "\t\t\t (!high_cliff && cur_hz < 450000000ULL && util_pm >= 850U))\n"
    "\t\t\treq_hz = max_t(u64, req_hz, cur_hz + (cur_hz >> 2));\n"
    "\t}\n"
    "\tif (min_mhz)\n"
    "\t\treq_hz = max_t(u64, req_hz, (u64)min_mhz * 1000000ULL);\n"
    "\t/* Odd max_mhz = soft Race-to-Pace ceiling (bypassed on 5ms spike); even = hard thermal cap. */\n"
    "\tif (max_mhz >= 160U && (!(max_mhz & 1U) || (!spike && !deadline_urgent))) {\n"
    "\t\teff_max_hz = (u64)(max_mhz & ~1U) * 1000000ULL;\n"
    "\t\treq_hz = min_t(u64, req_hz, eff_max_hz);\n"
    "\t}\n\n"
    "\t/* freq_table is descending: index 0 = max OPP (1100 MHz), max_lv = min OPP (160 MHz). */\n"
    "\tfor (i = max_lv; i >= 0; i--) {\n"
    "\t\tif (devfreq->profile->freq_table[i] >= req_hz) {\n"
    "\t\t\ttarget = i;\n"
    "\t\t\tbreak;\n"
    "\t\t}\n"
    "\t\tif (i == 0)\n"
    "\t\t\ttarget = 0;\n"
    "\t}\n\n"
    "\tif (target < cur_level) {\n"
    "\t\tchaos_gpu_last_up_ns = now;\n"
    "\t\tchaos_gpu_down_hold = 0;\n"
    "\t} else if (target > cur_level) {\n"
    "\t\tbool cliff_relax = high_cliff && ewma < 750U &&\n"
    "\t\t\t(now <= chaos_gpu_last_up_ns ||\n"
    "\t\t\t (now - chaos_gpu_last_up_ns) >= 16000000ULL);\n\n"
    "\t\t/* Schmitt-trigger step-down hysteresis eliminates 832<->900 / 607<->660 limit cycles. */\n"
    "\t\tif (ewma >= 180U && (!eff_max_hz || cur_hz <= eff_max_hz)) {\n"
    "\t\t\tu32 down_hr = hr_pct + 5U;\n"
    "\t\t\tu64 stay_hz;\n\n"
    "\t\t\tif (high_cliff &&\n"
    "\t\t\t    devfreq->profile->freq_table[target] < 650000000ULL &&\n"
    "\t\t\t    down_hr < 122U)\n"
    "\t\t\t\tdown_hr = 122U;\n"
    "\t\t\tstay_hz = div64_u64(cur_hz * (u64)ewma * (u64)down_hr, 100000ULL);\n"
    "\t\t\twhile (target > cur_level &&\n"
    "\t\t\t       devfreq->profile->freq_table[target] < stay_hz)\n"
    "\t\t\t\ttarget--;\n"
    "\t\t}\n"
    "\t\tif (target > cur_level) {\n"
    "\t\t\tif (ewma >= 180U && ++chaos_gpu_down_hold < 2U &&\n"
    "\t\t\t    !cliff_relax && now > chaos_gpu_last_up_ns &&\n"
    "\t\t\t    (now - chaos_gpu_last_up_ns) < 24000000ULL) {\n"
    "\t\t\t\ttarget = cur_level;\n"
    "\t\t\t} else {\n"
    "\t\t\t\tchaos_gpu_down_hold = 0;\n"
    "\t\t\t\tif (ewma >= 180U && target > cur_level + 2)\n"
    "\t\t\t\t\ttarget = cur_level + 2;\n"
    "\t\t\t}\n"
    "\t\t} else {\n"
    "\t\t\tchaos_gpu_down_hold = 0;\n"
    "\t\t}\n"
    "\t} else {\n"
    "\t\tchaos_gpu_down_hold = 0;\n"
    "\t}\n"
    "\tif (high_cliff && !spike && !deadline_urgent &&\n"
    "\t    (target >= cur_level) &&\n"
    "\t    div64_u64(cur_hz * (u64)max(ewma, util_pm) * 135ULL, 100000ULL) >\n"
    "\t    devfreq->profile->freq_table[target])\n"
    "\t\tatomic64_inc(&chaos_soc_ctrl.gpu_pace_saves);\n"
    "\tatomic64_inc(&chaos_soc_ctrl.gpu_smc_saved);\n"
    "\treturn target;\n"
    "}\n"
)
_CB_INIT_BODY = (
    "static int __init cb_init(void)\n{\n\tint ret = 0;\n\n\tinit_complete = false;\n"
    "\tret = cpufreq_register_notifier(&cpufreq_bouncing_register_notifier,\n\t\t\t\t\tCPUFREQ_POLICY_NOTIFIER);\n"
    "\tif (ret) {\n\t\tpr_info(\"cpufreq_bouncing register failed!\\n\");\n\t\treturn -EINVAL;\n\t}\n"
)
_CB_INIT_END = "\tpr_info(\"cpufreq bouncing init\\n\");\n\n\treturn 0;\n}\n\nstatic void __exit cb_exit(void)\n{\n\tinit_complete = false;\n"
_CB_EXIT_END = "\tcpufreq_unregister_notifier(&cpufreq_bouncing_register_notifier,\n\t\t\t\t\tCPUFREQ_POLICY_NOTIFIER);\n\tpr_info(\"cpufreq bouncing exit\\n\");\n}\n"

_FG_DEF_UPD = (
    "\trcu_read_lock();\n"
    "\tif (need_update_prev_freq) {\n\t\trq = cpu_rq(prev_cpu);\n\t\tif (fbg_hook.update_freq)\n"
    "\t\t\tfbg_hook.update_freq(rq, SCHED_CPUFREQ_DEF_FRAMEBOOST);\n\t\telse\n"
    "\t\t\tcpufreq_update_util_wrap(rq, SCHED_CPUFREQ_DEF_FRAMEBOOST);\n\t}\n\n"
    "\tif (need_update_next_freq) {\n\t\trq = cpu_rq(next_cpu);\n\t\tif (fbg_hook.update_freq)\n"
    "\t\t\tfbg_hook.update_freq(rq, SCHED_CPUFREQ_DEF_FRAMEBOOST);\n\t\telse\n"
    "\t\t\tcpufreq_update_util_wrap(rq, SCHED_CPUFREQ_DEF_FRAMEBOOST);\n\t}\n"
    "\trcu_read_unlock();\n"
)
_FG_SF_BODY = (
    "\t\trq = task_rq(tsk);\n\t\tif (fbg_hook.update_freq)\n"
    "\t\t\tfbg_hook.update_freq(rq, SCHED_CPUFREQ_SF_FRAMEBOOST);\n\t\telse\n"
    "\t\t\tcpufreq_update_util_wrap(rq, SCHED_CPUFREQ_SF_FRAMEBOOST);\n\t}\n"
)
_ADSP_CHECK = (
    "\t\tif (validate_message(bcdev, resp_msg, len) &&\n"
    "\t\t    resp_msg->property_id < pst->prop_count) {\n"
    "\t\t\tpst->prop[resp_msg->property_id] = "
)

FIXES = [
    # Adreno 830 governor_msm_adreno_tz
    _ins(_KGSL, '#include "msm_adreno_devfreq.h"\n', "",
         "#include <linux/ktime.h>\n#include <linux/static_key.h>\n#include <linux/chaos_soc.h>\n"
         "/* op13 fork: chaos-soc kgsl header (opt/vendor_fix.py) */\n"
         "extern struct static_key_false __scx_enabled;\n",
         "chaos-soc kgsl header"),
    _ins(_KGSL, "#define CEILING\t\t\t50000\n", "",
         _KGSL_ZEROTZ_HELPER,
         "chaos-soc kgsl zero-tz race-to-pace gov"),
    _ins(_KGSL, "",
         "\t/*\n\t * If there is an extended block of busy processing,\n"
         "\t * increase frequency.  Otherwise run the normal algorithm.\n\t */\n"
         "\tif (!priv->disable_busy_time_burst &&\n\t\t\tpriv->bin.busy_time > CEILING) {\n",
         "\t/* op13 fork: chaos-soc kgsl zero-tz bypass (opt/vendor_fix.py) */\n"
         "\tif (static_branch_unlikely(&__scx_enabled) &&\n"
         "\t    (READ_ONCE(chaos_soc_ctrl.enable_mask) & CHAOS_SOC_EN_GPU_GOV)) {\n"
         "\t\tlevel = chaos_gpu_gov_level(devfreq, level, priv->bin.total_time,\n"
         "\t\t\t\t\t    priv->bin.busy_time, context_count,\n"
         "\t\t\t\t\t    !priv->disable_busy_time_burst);\n"
         "\t\tpriv->bin.total_time = 0;\n"
         "\t\tpriv->bin.busy_time = 0;\n"
         "\t\t*freq = devfreq->profile->freq_table[level];\n"
         "\t\treturn 0;\n"
         "\t}\n\n",
         "chaos-soc kgsl zero-tz bypass"),
    _ins(_KGSL, "",
         "\tpriv->bin.total_time = 0;\n\tpriv->bin.busy_time = 0;\n\treturn 0;\n}\n\nstatic int tz_handler(",
         "\tchaos_gpu_util_ewma = 0;\n\tchaos_gpu_down_hold = 0;\n",
         "chaos_gpu_util_ewma = 0;"),
    _ins(_KGSL, "",
         "\tif (val) {\n\t\tlevel += val;\n\t\tlevel = max(level, 0);\n"
         "\t\tlevel = min_t(int, level, devfreq->profile->max_state - 1);\n\t}\n",
         "\t/* op13 fork: chaos-soc kgsl lookahead+hold v2 (opt/vendor_fix.py) */\n"
         f"\tif ({_KGSL_COND}) {{\n"
         "\t\tif (val > 0) {\n"
         "\t\t\tval = 0;\n"
         "\t\t\tatomic64_inc(&chaos_soc_ctrl.kgsl_boosts);\n"
         "\t\t} else if (val == 0) {\n"
         "\t\t\tu32 step = READ_ONCE(chaos_soc_ctrl.gpu_min_boost);\n"
         "\t\t\tint mid_lv = (int)(devfreq->profile->max_state >> 1);\n"
         "\t\t\tif (step && level > mid_lv) {\n"
         "\t\t\t\tval = -min_t(int, (int)step, level - mid_lv);\n"
         "\t\t\t\tatomic64_inc(&chaos_soc_ctrl.kgsl_boosts);\n"
         "\t\t\t}\n\t\t}\n\t}\n",
         "chaos-soc kgsl lookahead+hold v2"),
    # sched_assist_locking
    _ins(_LOCK, "#include <trace/hooks/sched.h>\n", "",
         "#include <linux/static_key.h>\n#include <linux/workqueue.h>\n\n"
         "/* op13 fork: chaos-gate: sched_assist_locking header (opt/vendor_fix.py) */\n"
         "extern struct static_key_false __scx_enabled;\n",
         "chaos-gate: sched_assist_locking header"),
    _ins(_LOCK,
         "static void check_preempt_tick_locking(void *unused, struct cfs_rq *cfs_rq, struct sched_entity *curr)\n{\n"
         "\tstruct task_struct *curr_task = entity_is_task(curr) ? task_of(curr) : NULL;\n"
         "\tstruct oplus_task_struct *ots;\n", "",
         "\n\t/* op13 M32: chaos-gate: sched_assist_locking tick (opt/vendor_fix.py) */\n"
         "\tif (static_branch_unlikely(&__scx_enabled))\n\t\treturn;\n",
         "chaos-gate: sched_assist_locking tick"),
    _ins(_LOCK,
         "static void update_locking_time(unsigned long time, bool in_cs)\n{\n\tstruct oplus_task_struct *ots;\n", "",
         "\n\t/* op13 fork: chaos-gate: sched_assist_locking time (opt/vendor_fix.py) */\n"
         "\tif (static_branch_unlikely(&__scx_enabled))\n\t\treturn;\n",
         "chaos-gate: sched_assist_locking time"),
    (_LOCK,
     "static int register_dstate_opt_vendor_hooks(void)\n{\n\tint ret = 0;\n\n"
     "\tREGISTER_TRACE(android_vh_record_mutex_lock_starttime, record_mutex_lock_starttime_handler, NULL, out);\n"
     "\tREGISTER_TRACE(android_vh_record_rtmutex_lock_starttime, record_rtmutex_lock_starttime_handler, NULL, out1);\n"
     "\tREGISTER_TRACE(android_vh_record_rwsem_lock_starttime, record_rwsem_lock_starttime_handler, NULL, out2);\n\n"
     "#ifdef CONFIG_PCPU_RWSEM_LOCKING_PROTECT\n"
     "\tREGISTER_TRACE(android_vh_record_pcpu_rwsem_starttime, record_pcprwsem_starttime_handler, NULL, out3);\n"
     "\tREGISTER_TRACE(android_vh_percpu_rwsem_wq_add, percpu_rwsem_wq_add_handler, NULL, out4);\n"
     "#endif\n\n"
     "\tREGISTER_TRACE(android_vh_alter_rwsem_list_add, android_vh_alter_rwsem_list_add_handler, NULL, out5);\n"
     "\tREGISTER_TRACE(android_vh_mutex_wait_start, android_vh_mutex_wait_start_handler, NULL, out5);\n"
     "\tREGISTER_TRACE(android_vh_rtmutex_wait_start, android_vh_rtmutex_wait_start_handler, NULL, out5);\n\n"
     "#ifndef CONFIG_LOCKING_ENTITY_ELIGIBLE\n"
     "\tREGISTER_TRACE(android_rvh_entity_tick, check_preempt_tick_locking, NULL, out6);\n"
     "#endif\n\n"
     "\treturn ret;\n\n"
     "#ifndef CONFIG_LOCKING_ENTITY_ELIGIBLE\n"
     "out6:\n"
     "\tunregister_trace_android_vh_rtmutex_wait_start(\n"
     "\t\t\t\tandroid_vh_rtmutex_wait_start_handler, NULL);\n"
     "\tunregister_trace_android_vh_mutex_wait_start(\n"
     "\t\t\t\t\tandroid_vh_mutex_wait_start_handler, NULL);\n"
     "\tunregister_trace_android_vh_alter_rwsem_list_add(\n"
     "\t\t\t\t\tandroid_vh_alter_rwsem_list_add_handler, NULL);\n"
     "#endif\n"
     "out5:\n"
     "#ifdef CONFIG_PCPU_RWSEM_LOCKING_PROTECT\n"
     "\tunregister_trace_android_vh_percpu_rwsem_wq_add(\n"
     "\t\t\t\t\tpercpu_rwsem_wq_add_handler, NULL);\n"
     "out4:\n"
     "\tunregister_trace_android_vh_record_pcpu_rwsem_starttime(\n"
     "\t\t\t\trecord_pcprwsem_starttime_handler, NULL);\n"
     "out3:\n"
     "#endif\n"
     "\tunregister_trace_android_vh_record_rwsem_lock_starttime(\n"
     "\t\t\t\trecord_rwsem_lock_starttime_handler, NULL);\n"
     "out2:\n"
     "\tunregister_trace_android_vh_record_rtmutex_lock_starttime(\n"
     "\t\t\t\trecord_rtmutex_lock_starttime_handler, NULL);\n"
     "out1:\n"
     "\tunregister_trace_android_vh_record_mutex_lock_starttime(\n"
     "\t\t\t\trecord_mutex_lock_starttime_handler, NULL);\n"
     "out:\n"
     "\treturn ret;\n}\n",
     "/* op13 M32: chaos-gate: sched_assist_locking scx dyn-unreg (opt/vendor_fix.py) */\n"
     "static void unregister_dstate_opt_vendor_hooks(void);\n\n"
     "static int chaos_register_dstate_vh(void)\n{\n\tint ret = 0;\n\n"
     "\tREGISTER_TRACE(android_vh_record_mutex_lock_starttime, record_mutex_lock_starttime_handler, NULL, out);\n"
     "\tREGISTER_TRACE(android_vh_record_rtmutex_lock_starttime, record_rtmutex_lock_starttime_handler, NULL, out1);\n"
     "\tREGISTER_TRACE(android_vh_record_rwsem_lock_starttime, record_rwsem_lock_starttime_handler, NULL, out2);\n\n"
     "#ifdef CONFIG_PCPU_RWSEM_LOCKING_PROTECT\n"
     "\tREGISTER_TRACE(android_vh_record_pcpu_rwsem_starttime, record_pcprwsem_starttime_handler, NULL, out3);\n"
     "\tREGISTER_TRACE(android_vh_percpu_rwsem_wq_add, percpu_rwsem_wq_add_handler, NULL, out4);\n"
     "#endif\n\n"
     "\tREGISTER_TRACE(android_vh_alter_rwsem_list_add, android_vh_alter_rwsem_list_add_handler, NULL, out5);\n"
     "\tREGISTER_TRACE(android_vh_mutex_wait_start, android_vh_mutex_wait_start_handler, NULL, out_rwsem);\n"
     "\tREGISTER_TRACE(android_vh_rtmutex_wait_start, android_vh_rtmutex_wait_start_handler, NULL, out_mutex);\n\n"
     "\treturn 0;\n\n"
     "out_mutex:\n"
     "\tunregister_trace_android_vh_mutex_wait_start(\n"
     "\t\t\t\t\tandroid_vh_mutex_wait_start_handler, NULL);\n"
     "out_rwsem:\n"
     "\tunregister_trace_android_vh_alter_rwsem_list_add(\n"
     "\t\t\t\t\tandroid_vh_alter_rwsem_list_add_handler, NULL);\n"
     "out5:\n"
     "#ifdef CONFIG_PCPU_RWSEM_LOCKING_PROTECT\n"
     "\tunregister_trace_android_vh_percpu_rwsem_wq_add(\n"
     "\t\t\t\t\tpercpu_rwsem_wq_add_handler, NULL);\n"
     "out4:\n"
     "\tunregister_trace_android_vh_record_pcpu_rwsem_starttime(\n"
     "\t\t\t\trecord_pcprwsem_starttime_handler, NULL);\n"
     "out3:\n"
     "#endif\n"
     "\tunregister_trace_android_vh_record_rwsem_lock_starttime(\n"
     "\t\t\t\trecord_rwsem_lock_starttime_handler, NULL);\n"
     "out2:\n"
     "\tunregister_trace_android_vh_record_rtmutex_lock_starttime(\n"
     "\t\t\t\trecord_rtmutex_lock_starttime_handler, NULL);\n"
     "out1:\n"
     "\tunregister_trace_android_vh_record_mutex_lock_starttime(\n"
     "\t\t\t\trecord_mutex_lock_starttime_handler, NULL);\n"
     "out:\n"
     "\treturn ret;\n}\n\n"
     "static DEFINE_MUTEX(chaos_dstate_hooks_lock);\n"
     "static bool chaos_dstate_hooks_active;\n\n"
     "static void chaos_dstate_hooks_work_fn(struct work_struct *work)\n{\n"
     "\tmutex_lock(&chaos_dstate_hooks_lock);\n"
     "\tfor (;;) {\n"
     "\t\tbool want = !static_branch_unlikely(&__scx_enabled);\n\n"
     "\t\tif (want == chaos_dstate_hooks_active)\n"
     "\t\t\tbreak;\n"
     "\t\tif (want) {\n"
     "\t\t\tif (chaos_register_dstate_vh() != 0)\n"
     "\t\t\t\tbreak;\n"
     "\t\t\tchaos_dstate_hooks_active = true;\n"
     "\t\t} else {\n"
     "\t\t\tunregister_dstate_opt_vendor_hooks();\n"
     "\t\t\tchaos_dstate_hooks_active = false;\n"
     "\t\t}\n"
     "\t}\n"
     "\tmutex_unlock(&chaos_dstate_hooks_lock);\n}\n"
     "static DECLARE_WORK(chaos_dstate_hooks_work, chaos_dstate_hooks_work_fn);\n\n"
     "static void chaos_locking_scx_cb(void *unused, int enabled)\n{\n"
     "\tschedule_work(&chaos_dstate_hooks_work);\n}\n\n"
     "static int register_dstate_opt_vendor_hooks(void)\n{\n"
     "\tint ret = chaos_register_dstate_vh();\n\n"
     "\tif (ret)\n"
     "\t\treturn ret;\n\n"
     "#ifndef CONFIG_LOCKING_ENTITY_ELIGIBLE\n"
     "\tREGISTER_TRACE(android_rvh_entity_tick, check_preempt_tick_locking, NULL, out6);\n"
     "#endif\n"
     "\treturn 0;\n\n"
     "#ifndef CONFIG_LOCKING_ENTITY_ELIGIBLE\n"
     "out6:\n"
     "\tunregister_dstate_opt_vendor_hooks();\n"
     "\treturn ret;\n"
     "#endif\n}\n",
     "chaos-gate: sched_assist_locking scx dyn-unreg"),
    (_LOCK,
     "\tret = register_dstate_opt_vendor_hooks();\n"
     "\tif (ret != 0)\n"
     "\t\treturn ret;\n\n"
     "\tpr_info(\"%s succeed!\\n\", __func__);\n"
     "\treturn 0;\n}\n\n"
     "void sched_assist_locking_exit(void)\n{\n"
     "\tunregister_dstate_opt_vendor_hooks();\n"
     "\tpr_info(\"%s exit init succeed!\\n\", __func__);\n}\n",
     "\tret = register_dstate_opt_vendor_hooks();\n"
     "\tif (ret != 0)\n"
     "\t\treturn ret;\n"
     "\t/* op13 M32: chaos-gate: sched_assist_locking scx init/exit (opt/vendor_fix.py) */\n"
     "\tchaos_dstate_hooks_active = true;\n"
     "\tregister_trace_android_vh_scx_enabled(chaos_locking_scx_cb, NULL);\n"
     "\tif (static_branch_unlikely(&__scx_enabled))\n"
     "\t\tschedule_work(&chaos_dstate_hooks_work);\n\n"
     "\tpr_info(\"%s succeed!\\n\", __func__);\n"
     "\treturn 0;\n}\n\n"
     "void sched_assist_locking_exit(void)\n{\n"
     "\tunregister_trace_android_vh_scx_enabled(chaos_locking_scx_cb, NULL);\n"
     "\tcancel_work_sync(&chaos_dstate_hooks_work);\n"
     "\tmutex_lock(&chaos_dstate_hooks_lock);\n"
     "\tif (chaos_dstate_hooks_active) {\n"
     "\t\tunregister_dstate_opt_vendor_hooks();\n"
     "\t\tchaos_dstate_hooks_active = false;\n"
     "\t}\n"
     "\tmutex_unlock(&chaos_dstate_hooks_lock);\n"
     "\tpr_info(\"%s exit init succeed!\\n\", __func__);\n}\n",
     "chaos-gate: sched_assist_locking scx init/exit"),
    # 6.18 Rust ashmem private_data guard
    ("**/mm_osvelte/lowmem-dbg.c",
     "static int iter_ashmem(const void *p, struct file *file, unsigned fd)\n{\n"
     "\tstruct files_acct *acct = (struct files_acct*)p;\n\tstruct ashmem_area *asma;\n\n"
     "\tif (!file || !file->private_data || !is_ashmem_file(file))\n\t\treturn 0;\n\n"
     "\tasma = file->private_data;\n\tif (!asma->size || !asma->file)\n\t\treturn 0;\n\n"
     "\tif (acct->show) {\n\t\tosvelte_info(\"inode: %8ld sz: %8zu name: %s\",\n"
     "\t\t\t     file_inode(asma->file)->i_ino, asma->size / SZ_1K,\n"
     "\t\t\t     asma->name[ASHMEM_NAME_PREFIX_LEN] != '\\0' ?\n"
     "\t\t\t     asma->name + ASHMEM_NAME_PREFIX_LEN : ASHMEM_NAME_DEF);\n\t\treturn 0;\n\t}\n\n"
     "\tacct->sz += asma->size;\n\treturn 0;\n}\n",
     "static int iter_ashmem(const void *p, struct file *file, unsigned fd)\n{\n"
     "\t/* op13 fork: 6.18 Rust ashmem private_data is not C struct ashmem_area (opt/vendor_fix.py) */\n"
     "\treturn 0;\n}\n",
     "op13 fork: 6.18 Rust ashmem private_data"),
    ("**/mm_osvelte/proc-memstat.c",
     "#ifdef CONFIG_ASHMEM\n\tif (is_ashmem_file(file)) {\n"
     "\t\tstruct ashmem_area *ashmem_data = file->private_data;\n\n"
     "\t\tif (ashmem_data->file && ashmem_data->size)\n"
     "\t\t\tms->ashmem += SIZE_TO_PAGES(ashmem_data->size);\n\t\treturn 0;\n\t}\n#endif /* CONFIG_ASHMEM */\n",
     "#ifdef CONFIG_ASHMEM\n\tif (is_ashmem_file(file)) {\n"
     "\t\t/* op13 fork: 6.18 Rust ashmem private_data is not C struct ashmem_area (opt/vendor_fix.py) */\n"
     "\t\treturn 0;\n\t}\n#endif /* CONFIG_ASHMEM */\n",
     "op13 fork: 6.18 Rust ashmem private_data"),
    # cpufreq_bouncing
    _ins(_CB, "#include <linux/cpufreq_bouncing.h>\n", "",
         "#include <linux/static_key.h>\n#include <trace/hooks/sched.h>\n\n"
         "/* op13 fork: chaos-gate: cpufreq_bouncing header (opt/vendor_fix.py) */\n"
         "extern struct static_key_false __scx_enabled;\n"
         "static __always_inline bool chaos_scx_owns_all(void)\n{\n"
         "\treturn static_branch_unlikely(&__scx_enabled);\n}\n",
         "chaos-gate: cpufreq_bouncing header"),
    _ins(_CB, "\tif (unlikely(!cb))\n\t\treturn;\n\n", "\t/* check isolated status */\n",
         "\t/* op13 fork: chaos-gate: cpufreq_bouncing cb_update (opt/vendor_fix.py) */\n"
         "\tif (chaos_scx_owns_all()) {\n\t\tcb->acc = 0;\n\t\tcb->cur_level = cb->max_level;\n\t\tcb->last_ts = time;\n"
         "#if LINUX_VERSION_CODE >= KERNEL_VERSION(5, 4, 0)\n"
         "\t\tif (freq_qos_check &&\n\t\t    cb->qos_req.pnode.prio != FREQ_QOS_MAX_DEFAULT_VALUE &&\n"
         "\t\t    likely(cb_qos_wq))\n\t\t\tqueue_work(cb_qos_wq, &cb->qos_work);\n#endif\n"
         "\t\treturn;\n\t}\n\n",
         "chaos-gate: cpufreq_bouncing cb_update"),
    _ins(_CB,
         "#if IS_ENABLED(CONFIG_OPLUS_FEATURE_CEILING_FREE)\n\tif (atomic_read(&is_cb_ceiling_free))\n"
         "\t\ttarget = FREQ_QOS_MAX_DEFAULT_VALUE;\n#endif\n",
         "\n\tif (freq_qos_update_request(&cb->qos_req, target) < 0)\n",
         "\t/* op13 fork: chaos-gate: cpufreq_bouncing qos_work (opt/vendor_fix.py) */\n"
         "\tif (chaos_scx_owns_all())\n\t\ttarget = FREQ_QOS_MAX_DEFAULT_VALUE;\n",
         "chaos-gate: cpufreq_bouncing qos_work"),
    (_CB, _CB_INIT_BODY + _CB_INIT_END + _CB_EXIT_END,
     "/* op13 fork: chaos-gate: cpufreq_bouncing scx hook (opt/vendor_fix.py) */\n"
     "static void cb_scx_enabled_cb(void *unused, int enabled)\n{\n\tint i;\n\n"
     "\tif (!enabled || !init_complete)\n\t\treturn;\n\n"
     "\tfor (i = 0; i < min(NR_CLUS_MAX, cb_pol_idx); ++i) {\n"
     "\t\tstruct cpufreq_bouncing *cb = &cb_stuff[i];\n\n"
     "\t\tif (!cb->ctl_inited)\n\t\t\tcontinue;\n\t\tcb->acc = 0;\n\t\tcb->cur_level = cb->max_level;\n"
     "#if LINUX_VERSION_CODE >= KERNEL_VERSION(5, 4, 0)\n"
     "\t\tif (cb->qos_req.pnode.prio != FREQ_QOS_MAX_DEFAULT_VALUE &&\n"
     "\t\t    likely(cb_qos_wq))\n\t\t\tqueue_work(cb_qos_wq, &cb->qos_work);\n#endif\n\t}\n}\n\n"
     + _CB_INIT_BODY + "\tregister_trace_android_vh_scx_enabled(cb_scx_enabled_cb, NULL);\n"
     + _CB_INIT_END + "\tunregister_trace_android_vh_scx_enabled(cb_scx_enabled_cb, NULL);\n" + _CB_EXIT_END,
     "chaos-gate: cpufreq_bouncing scx hook"),
    # frame_boost/frame_group.c
    _gate(_FG,
          "\tint sf_freq_gpu = 0, sf_freq_nongpu = 0, sf_migr_gpu = 0, sf_migr_nongpu = 0;\n\n"
          "\tif (!__frame_boost_enabled())\n\t\treturn false;\n",
          "\n#if IS_ENABLED(CONFIG_OPLUS_FEATURE_SCHED_CFBT)\n",
          "frame_group policy_util", ret="return false;"),
    (_FG, _FG_DEF_UPD,
     "\t/* op13 fork: chaos-gate: frame_group def_update (opt/vendor_fix.py) */\n\tif (!scx_enabled()) {\n"
     + "".join("\t" + ln if ln != "\n" else ln for ln in _FG_DEF_UPD.splitlines(True)) + "\t}\n",
     "chaos-gate: frame_group def_update"),
    (_FG, "\tif (need_update) {\n" + _FG_SF_BODY,
     "\t/* op13 fork: chaos-gate: frame_group sf_update (opt/vendor_fix.py) */\n"
     "\tif (need_update && !scx_enabled()) {\n" + _FG_SF_BODY,
     "chaos-gate: frame_group sf_update"),
    _gate(_FG, "\traw_spin_unlock_irqrestore(&grp->lock, flags);\n\n",
          "\trq = task_rq(tsk);\n\tif (fbg_hook.update_freq)\n"
          "\t\tfbg_hook.update_freq(rq, SCHED_CPUFREQ_IMS_FRAMEBOOST);\n\telse\n"
          "\t\tcpufreq_update_util_wrap(rq, SCHED_CPUFREQ_IMS_FRAMEBOOST);\n",
          "frame_group input_update", post="\n"),
    _gate(_FG, "\tif (unlikely(fbg_hook.update_freq == NULL))\n\t\treturn;\n",
          "\n\tif (fbg_is_ed_task(next, fbg_wall_clock)) {\n",
          "frame_group ed_hook"),
    # cfbt_boost.c
    _gate(_CFBT,
          "inline void notify_update_freq(void)\n{\n\tstruct oplus_sched_cluster *cluster;\n\tint cpu;\n"
          "\tstruct rq *rq = NULL;\n\n",
          "\trcu_read_lock();\n",
          "cfbt notify_update_freq", post="\n"),
    _gate(_CFBT,
          "bool cfbt_select_task_rq(struct task_struct *p, int *target_cpu)\n{\n"
          "\tstruct oplus_task_struct *ots;\n\tint orig_cls_id = -1;\n\tint cpu;\n"
          "\tstruct oplus_sched_cluster *cluster;\n\tstruct rq *rq;\n\n",
          "\tif (!is_cfbt_enabled())\n",
          "cfbt select_task_rq", ret="return false;", post="\n"),
    # sched_assist
    _gate(_SAB, "bool __oplus_tick_balance(void *data, struct rq *rq)\n{\n\tif (unlikely(!lb_enable))\n\t\treturn false;\n", "",
          "sa_balance tick", ret="return true;"),
    _gate(_SAB, "\tif (unlikely(!lb_enable))\n\t\treturn false;\n",
          "\t/*\n\t * Do not pull tasks towards unavailable cpus.\n",
          "sa_balance newidle", ret="return true;"),
    _gate(_SAF, "\tif (unlikely(!global_sched_assist_enabled))\n\t\treturn;\n",
          "\n\tspin_lock_irqsave(orq->ux_list_lock, irqflag);\n",
          "sa_fair replace_next"),
    _gate(_SAF, "", "\t/* this cpu is running in this function, no rcu primitives needed*/\n\tcurr = rq->curr;\n",
          "sa_fair check_preempt", post="\n"),
    _gate(_SAF,
          "void android_rvh_can_migrate_task_handler(void *unused, struct task_struct *p, int dst_cpu, int *can_migrate)\n{\n",
          "\tif (should_ux_task_skip_cpu(p, dst_cpu))\n",
          "sa_fair can_migrate", post="\n"),
    # chaos sensor bridge
    _ins(_SA, '#include "sa_common.h"\n', "",
         "\n/* op13 fork: chaos-sensor: sched_assist task hint (opt/vendor_fix.py) */\n"
         "extern u64 (*chaos_vendor_task_hint_fn)(const struct task_struct *p);\n"
         "static u64 chaos_sa_task_hint(const struct task_struct *p)\n{\n"
         "\tstruct oplus_task_struct *ots;\n\tu32 ux, im;\n\tu8 fbg_st, fbg_dp;\n\n"
         "\tif (unlikely(!p))\n\t\treturn 0;\n"
         "\tots = get_oplus_task_struct((struct task_struct *)p);\n"
         "\tif (IS_ERR_OR_NULL(ots))\n\t\treturn 0;\n"
         "\tux = (u32)get_ots_ux_state(ots);\n"
         "\tim = (u32)(READ_ONCE(ots->im_flag) & 0xffffUL);\n"
         "\tfbg_st = (u8)(READ_ONCE(ots->fbg_state) & 0xff);\n"
         "\tfbg_dp = (u8)(READ_ONCE(ots->fbg_depth) & 0xff);\n"
         "\treturn (u64)ux | ((u64)im << 32) | ((u64)fbg_st << 48) | ((u64)fbg_dp << 56);\n}\n",
         "chaos-sensor: sched_assist task hint"),
    _ins(_SA, "", '\tux_debug("sched assist init succeed!\\n");\n\treturn 0;\n',
         "\t/* op13 fork: chaos-sensor: sched_assist register (opt/vendor_fix.py) */\n"
         "\tWRITE_ONCE(chaos_vendor_task_hint_fn, chaos_sa_task_hint);\n",
         "chaos-sensor: sched_assist register"),
    _ins(_FG, "", "int frame_group_init(void)\n",
         "/* op13 fork: chaos-sensor: frame_group hint (opt/vendor_fix.py) */\n"
         "extern u64 (*chaos_vendor_frame_hint_fn)(u32 cluster_id);\n"
         "static u64 chaos_fbg_frame_hint(u32 cluster_id)\n{\n"
         "\tu64 max_putil = 0;\n\tu32 active_mask = 0, pref_mask = 0, zone = 0;\n\tint i;\n\n"
         "\tfor (i = DEFAULT_FRAME_GROUP_ID; i < MAX_NUM_FBG_ID; i++) {\n"
         "\t\tstruct frame_group *grp = READ_ONCE(frame_boost_groups[i]);\n"
         "\t\tstruct oplus_sched_cluster *pc;\n\t\tu64 putil;\n\n"
         "\t\tif (!grp || list_empty_careful(&grp->tasks))\n\t\t\tcontinue;\n"
         "\t\tactive_mask |= (1U << i);\n\t\tzone |= (READ_ONCE(grp->frame_zone) & 0xffU);\n"
         "\t\tpc = READ_ONCE(grp->preferred_cluster);\n"
         "\t\tif (cluster_id == U32_MAX || (pc && (u32)READ_ONCE(pc->id) == cluster_id)) {\n"
         "\t\t\tpref_mask |= (1U << i);\n\t\t\tputil = (u64)atomic64_read(&grp->policy_util);\n"
         "\t\t\tif (putil > max_putil)\n\t\t\t\tmax_putil = putil;\n\t\t}\n\t}\n"
         "\tif (max_putil > 0xffffULL)\n\t\tmax_putil = 0xffffULL;\n"
         "\treturn max_putil | ((u64)(active_mask & 0xffffU) << 16) |\n"
         "\t       ((u64)(pref_mask & 0xffffU) << 32) | ((u64)(zone & 0xffffU) << 48);\n}\n\n",
         "chaos-sensor: frame_group hint"),
    _ins(_FG, "\tif (!build_clusters()) {\n\t\tret = -1;\n\t\tofb_err(\"failed to build sched cluster\\n\");\n\t\tgoto out;\n\t}\n", "",
         "\t/* op13 fork: chaos-sensor: frame_group register (opt/vendor_fix.py) */\n"
         "\tWRITE_ONCE(chaos_vendor_frame_hint_fn, chaos_fbg_frame_hint);\n",
         "chaos-sensor: frame_group register"),
    # Upstream hardware fixes
    ("**/hdd/inc/wlan_hdd_main.h",
     "#else\nstatic inline void hdd_wiphy_lock(struct wiphy *wiphy, struct wireless_dev *dev_ptr)\n{\n\twiphy_lock(wiphy);\n}\n\n"
     "static inline void hdd_wiphy_unlock(struct wiphy *wiphy, struct wireless_dev *dev_ptr)\n{\n\twiphy_unlock(wiphy);\n}\n#endif",
     "#else\nstatic inline void hdd_wiphy_lock(struct wiphy *wiphy, struct wireless_dev *dev_ptr)\n{\n"
     "\tif (!wiphy && dev_ptr)\t/* op13: wdev->wiphy fallback (opt/vendor_fix.py) */\n\t\twiphy = dev_ptr->wiphy;\n"
     "\tif (wiphy)\n\t\twiphy_lock(wiphy);\n}\n\n"
     "static inline void hdd_wiphy_unlock(struct wiphy *wiphy, struct wireless_dev *dev_ptr)\n{\n"
     "\tif (!wiphy && dev_ptr)\n\t\twiphy = dev_ptr->wiphy;\n\tif (wiphy)\n\t\twiphy_unlock(wiphy);\n}\n#endif",
     "wdev->wiphy fallback"),
    ("**/gsi/gsi.c",
     "\t\tgsi_dump_ch_info(chan_hdl);\n\t\tGSI_ASSERT();\n\t}\n\n\tGSIDBG(\"GSI Channel=%lu Start success\\n\", chan_hdl);\n",
     "\t\tgsi_dump_ch_info(chan_hdl);\n"
     "\t\tmutex_unlock(&gsi_ctx->mlock);\t/* op13: error instead of BUG (opt/vendor_fix.py) */\n"
     "\t\treturn -GSI_STATUS_ERROR;\n\t}\n\n\tGSIDBG(\"GSI Channel=%lu Start success\\n\", chan_hdl);\n",
     "error instead of BUG"),
    _ins(_ADSP, '#define MODEL_DEBUG_BOARD\t"Debug_Board"\n',
         "static void handle_message(struct battery_chg_dev *bcdev, void *data,\n",
         "/* op13: remap ADSP 6.6 APPLE_BRICK_ID(9) -> 6.18 (opt/vendor_fix.py) */\n"
         "#define OP13_FW_USB_TYPE_APPLE_BRICK_ID\t9\n"
         "static inline u32 op13_fw_usb_type(u32 v)\n{\n"
         "\treturn v == OP13_FW_USB_TYPE_APPLE_BRICK_ID ? POWER_SUPPLY_USB_TYPE_APPLE_BRICK_ID : v;\n}\n\n",
         "op13_fw_usb_type"),
    (_ADSP,
     "\tcase BC_USB_STATUS_GET:\n\t\tpst = &bcdev->psy_list[PSY_TYPE_USB];\n" + _ADSP_CHECK + "resp_msg->value;\n",
     "\tcase BC_USB_STATUS_GET:\n\t\tpst = &bcdev->psy_list[PSY_TYPE_USB];\n" + _ADSP_CHECK +
     "resp_msg->property_id == USB_ADAP_TYPE ?\n\t\t\t\top13_fw_usb_type(resp_msg->value) : resp_msg->value;\t/* op13 */\n",
     "resp_msg->property_id == USB_ADAP_TYPE"),
    (_ADSP,
     "\tcase OPLUS_OPCODE_GET_REQ:\n\t\tpst = &bcdev->oplus_psy;\n" + _ADSP_CHECK + "resp_msg->value;\n",
     "\tcase OPLUS_OPCODE_GET_REQ:\n\t\tpst = &bcdev->oplus_psy;\n" + _ADSP_CHECK +
     "resp_msg->property_id == OPLUS_USB_TYPE ?\n\t\t\t\top13_fw_usb_type(resp_msg->value) : resp_msg->value;\t/* op13 */\n",
     "resp_msg->property_id == OPLUS_USB_TYPE"),
    ("**/smcinvoke/compat/smcinvoke.c",
     'pr_err("%s: invalid scenario\\n", __func__);',
     'pr_debug("%s: invalid scenario\\n", __func__);',
     'pr_debug("%s: invalid scenario\\n", __func__);'),
    # M16 + M21 (Peak C): Adreno 830 Live Zero-Reboot GPU UV + 23-Slot Shadow-Dual-Voltage GMU Surfing + ACD Align
    _ins("**/graphics-kernel/adreno_gen8_rpmh.c",
         '#include "kgsl_device.h"\n', "",
         "#include <linux/delay.h>\n"
         "#include <linux/ktime.h>\n"
         "#include <linux/moduleparam.h>\n"
         "#include <linux/string.h>\n"
         "#include <linux/workqueue.h>\n"
         "#ifdef CONFIG_SCHED_CLASS_EXT\n"
         "#include <linux/chaos_causal.h>\n"
         "#endif\n\n"
         "/* op13 fork: chaos M16/M21 live GPU UV + 23-slot Shadow-Dual-Voltage GMU engine (opt/vendor_fix.py) */\n"
         "static int chaos_gpu_uv_step;\n"
         "module_param_named(gpu_uv_step, chaos_gpu_uv_step, int, 0444);\n"
         "MODULE_PARM_DESC(gpu_uv_step,\n"
         "\t\"Boot-time Adreno 830 GX ARC corner step-down: 0=stock (default), 1..6=step-down\");\n\n"
         "bool chaos_gpu_perf_tbl_dirty;\n"
         "static bool chaos_uv_inited;\n"
         "static bool chaos_uv_active;\n"
         "static bool chaos_uv_shadow_active;\n"
         "static u32 chaos_uv_shadow_strict_khz;\n"
         "static atomic_t chaos_uv_use_shadow = ATOMIC_INIT(0);\n"
         "static u64 chaos_uv_didt_safe_until_ns;\n"
         "static u32 chaos_uv_rollbacks;\n"
         "static u32 chaos_uv_hfi_rejects;\n"
         "static u32 chaos_uv_shadow_switches;\n"
         "static u32 chaos_uv_shadow_prearms;\n"
         "static u32 chaos_uv_num_lvls;\n"
         "static u32 chaos_uv_arc_num;\n"
         "static u16 chaos_uv_arc_vals[32];\n"
         "static u16 chaos_uv_orig_vlvl[MAX_GX_LEVELS];\n"
         "static u16 chaos_uv_shadow_vlvl[MAX_GX_LEVELS];\n"
         "static u8 chaos_uv_slot_map[MAX_GX_LEVELS][2];\n"
         "static u8 chaos_uv_slot_to_pl[MAX_GX_LEVELS];\n"
         "static u32 chaos_uv_slot_freq_khz[MAX_GX_LEVELS];\n"
         "static struct adreno_device *chaos_uv_adreno_dev;\n\n"
         "static u16 chaos_uv_snap_arc(u16 req, u16 min_vlvl, u16 max_vlvl)\n"
         "{\n"
         "\tu32 k;\n\n"
         "\tif (req < min_vlvl)\n"
         "\t\treq = min_vlvl;\n"
         "\tif (req > max_vlvl)\n"
         "\t\treq = max_vlvl;\n"
         "\tfor (k = 1; k < chaos_uv_arc_num; k++) {\n"
         "\t\tif (chaos_uv_arc_vals[k] >= req)\n"
         "\t\t\treturn chaos_uv_arc_vals[k];\n"
         "\t}\n"
         "\treturn max_vlvl;\n"
         "}\n\n"
         "static u16 chaos_uv_step_down(u16 orig, int step, u16 min_vlvl)\n"
         "{\n"
         "\tint k;\n\n"
         "\tif (step <= 0 || chaos_uv_arc_num <= 2)\n"
         "\t\treturn orig;\n"
         "\tfor (k = 0; k < (int)chaos_uv_arc_num; k++) {\n"
         "\t\tif (chaos_uv_arc_vals[k] >= orig)\n"
         "\t\t\tbreak;\n"
         "\t}\n"
         "\tif (k < (int)chaos_uv_arc_num && k > 1) {\n"
         "\t\tint nk = max(1, k - step);\n"
         "\t\treturn max_t(u16, min_vlvl, chaos_uv_arc_vals[nk]);\n"
         "\t}\n"
         "\treturn orig;\n"
         "}\n\n"
         "static void chaos_uv_rebuild_acd_table(struct adreno_device *adreno_dev)\n"
         "{\n"
         "\tstruct kgsl_device *device = KGSL_DEVICE(adreno_dev);\n"
         "\tstruct kgsl_pwrctrl *pwr = &device->pwrctrl;\n"
         "\tstruct gen8_gmu_device *gmu = to_gen8_gmu(adreno_dev);\n"
         "\tstruct gen8_dcvs_table *table = &gmu->dcvs_table;\n"
         "\tstruct hfi_acd_table_cmd *cmd = &gmu->hfi.acd_table;\n"
         "\tu32 s, cmd_idx = 0;\n\n"
         "\tif (!ADRENO_FEATURE(adreno_dev, ADRENO_ACD) || !adreno_dev->acd_enabled)\n"
         "\t\treturn;\n"
         "\tcmd->enable_by_level = 0;\n"
         "\tfor (s = 1; s < table->gpu_level_num && s < 32U && cmd_idx < MAX_ACD_NUM_LEVELS; s++) {\n"
         "\t\tu32 pl = chaos_uv_slot_to_pl[s];\n"
         "\t\tu32 acd = (pl < pwr->num_pwrlevels) ? pwr->pwrlevels[pl].acd_level : 0;\n\n"
         "\t\tif (acd) {\n"
         "\t\t\tcmd->enable_by_level |= BIT(s);\n"
         "\t\t\tcmd->data[cmd_idx++] = acd;\n"
         "\t\t}\n"
         "\t}\n"
         "\tcmd->num_levels = cmd_idx;\n"
         "}\n\n"
         "u32 chaos_gpu_pwrlevel_to_gmu_idx(struct adreno_device *adreno_dev,\n"
         "\t\t\t\t  u32 gpu_pwrlevel, bool for_slumber);\n"
         "bool chaos_gpu_uv_hfi_reject_fallback(struct adreno_device *adreno_dev);\n"
         "void chaos_gpu_uv_fault_rollback(struct adreno_device *adreno_dev);\n"
         "void chaos_gpu_uv_device_remove(void);\n"
         "ssize_t chaos_gpu_uv_sysfs_show(struct kgsl_device *device, char *buf);\n"
         "ssize_t chaos_gpu_uv_sysfs_store(struct kgsl_device *device, const char *buf, size_t count);\n\n"
         "u32 chaos_gpu_pwrlevel_to_gmu_idx(struct adreno_device *adreno_dev,\n"
         "\t\t\t\t  u32 gpu_pwrlevel, bool for_slumber)\n"
         "{\n"
         "\tstruct gen8_gmu_device *gmu = to_gen8_gmu(adreno_dev);\n"
         "\tstruct gen8_dcvs_table *table = &gmu->dcvs_table;\n\n"
         "\tif (unlikely(!chaos_uv_shadow_active || gpu_pwrlevel >= chaos_uv_num_lvls))\n"
         "\t\treturn table->gpu_level_num - gpu_pwrlevel - 1;\n"
         "\t{\n"
         "\t\tbool want_uv = !for_slumber && atomic_read(&chaos_uv_use_shadow) &&\n"
         "\t\t\t(ktime_get_ns() >= READ_ONCE(chaos_uv_didt_safe_until_ns));\n"
         "\t\tu32 idx = chaos_uv_slot_map[gpu_pwrlevel][want_uv ? 1 : 0];\n\n"
         "\t\tif (idx >= 1 && idx < table->gpu_level_num)\n"
         "\t\t\treturn idx;\n"
         "\t}\n"
         "\treturn table->gpu_level_num - gpu_pwrlevel - 1;\n"
         "}\n\n"
         "static void chaos_uv_surf_kick_locked(struct adreno_device *adreno_dev)\n"
         "{\n"
         "\tstruct kgsl_device *device = KGSL_DEVICE(adreno_dev);\n"
         "\tstruct kgsl_pwrctrl *pwr = &device->pwrctrl;\n"
         "\tstruct gen8_gmu_device *gmu = to_gen8_gmu(adreno_dev);\n\n"
         "\tif (atomic_read(&device->active_cnt) > 0 &&\n"
         "\t    device->state == KGSL_STATE_ACTIVE &&\n"
         "\t    test_bit(GMU_PRIV_GPU_STARTED, &gmu->flags) &&\n"
         "\t    device->ftbl && device->ftbl->gpu_clock_set) {\n"
         "\t\tdevice->ftbl->gpu_clock_set(device, pwr->active_pwrlevel);\n"
         "\t\tchaos_uv_shadow_switches++;\n"
         "\t}\n"
         "}\n\n"
         "static void chaos_uv_didt_work_fn(struct work_struct *w)\n"
         "{\n"
         "\tstruct adreno_device *adev = READ_ONCE(chaos_uv_adreno_dev);\n"
         "\tstruct kgsl_device *device;\n\n"
         "\tif (!adev || !READ_ONCE(chaos_uv_shadow_active))\n"
         "\t\treturn;\n"
         "\tdevice = KGSL_DEVICE(adev);\n"
         "\tif (mutex_trylock(&device->mutex)) {\n"
         "\t\tu32 pl = device->pwrctrl.active_pwrlevel;\n\n"
         "\t\tif (pl < chaos_uv_num_lvls &&\n"
         "\t\t    chaos_uv_slot_map[pl][0] != chaos_uv_slot_map[pl][1])\n"
         "\t\t\tchaos_uv_surf_kick_locked(adev);\n"
         "\t\tmutex_unlock(&device->mutex);\n"
         "\t}\n"
         "}\n"
         "static DECLARE_WORK(chaos_uv_didt_work, chaos_uv_didt_work_fn);\n\n"
         "static void chaos_uv_didt_prearm_cb(u32 burst_us)\n"
         "{\n"
         "\tu64 now, until;\n"
         "\tbool already_safe;\n\n"
         "\tif (!READ_ONCE(chaos_uv_shadow_active) || !atomic_read(&chaos_uv_use_shadow))\n"
         "\t\treturn;\n"
         "\tnow = ktime_get_ns();\n"
         "\talready_safe = (now < READ_ONCE(chaos_uv_didt_safe_until_ns));\n"
         "\tuntil = now + (u64)clamp_t(u32, burst_us, 2000U, 20000U) * 1000ULL;\n"
         "\tWRITE_ONCE(chaos_uv_didt_safe_until_ns, until);\n"
         "\tchaos_uv_shadow_prearms++;\n"
         "\tif (!already_safe)\n"
         "\t\tschedule_work(&chaos_uv_didt_work);\n"
         "}\n\n"
         "void chaos_gpu_uv_device_remove(void)\n"
         "{\n"
         "#ifdef CONFIG_SCHED_CLASS_EXT\n"
         "\tWRITE_ONCE(chaos_gpu_didt_prearm_fn, NULL);\n"
         "#endif\n"
         "\tWRITE_ONCE(chaos_uv_adreno_dev, NULL);\n"
         "\tcancel_work_sync(&chaos_uv_didt_work);\n"
         "}\n",
         "chaos M16/M21 live GPU UV"),
    _ins("**/graphics-kernel/adreno_gen8_rpmh.c",
         "\t/* Fill the vlvl tables. GMU power levels are in ascending order */\n"
         "\tfor (i = 1; i < table->gpu_level_num; i++) {\n"
         "\t\tvlvl_tbl[i] = pwr->pwrlevels[pwr->num_pwrlevels - i].voltage_level;\n"
         "\t\tcx_vlvl_tbl[i] = pwr->pwrlevels[pwr->num_pwrlevels - i].cx_level;\n"
         "\t}\n", "",
         "\n\t/* op13 fork: chaos M16/M21 record stock DT vlvl + optional 23-slot shadow table (opt/vendor_fix.py) */\n"
         "\tif (!chaos_uv_inited && pri_rail && pri_rail->num > 1) {\n"
         "\t\tu32 k;\n\n"
         "\t\tchaos_uv_adreno_dev = adreno_dev;\n"
         "\t\tchaos_uv_arc_num = min_t(u32, pri_rail->num, ARRAY_SIZE(chaos_uv_arc_vals));\n"
         "\t\tfor (k = 0; k < chaos_uv_arc_num; k++)\n"
         "\t\t\tchaos_uv_arc_vals[k] = pri_rail->val[k];\n"
         "\t\tchaos_uv_num_lvls = min_t(u32, pwr->num_pwrlevels, MAX_GX_LEVELS);\n"
         "\t\tfor (k = 0; k < chaos_uv_num_lvls; k++) {\n"
         "\t\t\tchaos_uv_orig_vlvl[k] = pwr->pwrlevels[k].voltage_level;\n"
         "\t\t\tchaos_uv_shadow_vlvl[k] = chaos_uv_orig_vlvl[k];\n"
         "\t\t}\n"
         "\t\tchaos_uv_inited = true;\n"
         "#ifdef CONFIG_SCHED_CLASS_EXT\n"
         "\t\tWRITE_ONCE(chaos_gpu_didt_prearm_fn, chaos_uv_didt_prearm_cb);\n"
         "#endif\n"
         "\t\tif (chaos_gpu_uv_step > 0 && chaos_uv_num_lvls > 1) {\n"
         "\t\t\tint uv = clamp(chaos_gpu_uv_step, 1, 6);\n"
         "\t\t\tu16 min_vlvl = chaos_uv_orig_vlvl[chaos_uv_num_lvls - 1];\n"
         "\t\t\tu32 start_lv = (uv == 1) ? 1 : 0;\n\n"
         "\t\t\tfor (k = start_lv; k + 1 < chaos_uv_num_lvls; k++) {\n"
         "\t\t\t\tu16 orig = chaos_uv_orig_vlvl[k];\n"
         "\t\t\t\tu16 nv = chaos_uv_step_down(orig, uv, min_vlvl);\n\n"
         "\t\t\t\tif (nv < orig) {\n"
         "\t\t\t\t\tpwr->pwrlevels[k].voltage_level = nv;\n"
         "\t\t\t\t\tchaos_uv_active = true;\n"
         "\t\t\t\t\tpr_info(\"kgsl: chaos M16 boot uv_step=%d lvl@%u %uMHz vlvl %u->%u\\n\",\n"
         "\t\t\t\t\t\tuv, k, pwr->pwrlevels[k].gpu_freq / 1000000, orig, nv);\n"
         "\t\t\t\t}\n"
         "\t\t\t}\n"
         "\t\t}\n"
         "\t}\n"
         "\t{\n"
         "\t\tu32 s = 1;\n"
         "\t\tint pl;\n\n"
         "\t\tfor (pl = (int)pwr->num_pwrlevels - 1; pl >= 0; pl--) {\n"
         "\t\t\tu32 f_khz = pwr->pwrlevels[pl].gpu_freq / 1000;\n"
         "\t\t\tu16 safe_v = pwr->pwrlevels[pl].voltage_level;\n"
         "\t\t\tu16 uv_v = chaos_uv_shadow_vlvl[pl];\n"
         "\t\t\tbool pair = chaos_uv_shadow_active && pl < 8 &&\n"
         "\t\t\t\tuv_v > 0 && uv_v < safe_v && (s + 2 <= MAX_GX_LEVELS);\n\n"
         "\t\t\tif (pair) {\n"
         "\t\t\t\tvlvl_tbl[s] = uv_v;\n"
         "\t\t\t\tcx_vlvl_tbl[s] = pwr->pwrlevels[pl].cx_level;\n"
         "\t\t\t\tchaos_uv_slot_to_pl[s] = (u8)pl;\n"
         "\t\t\t\tchaos_uv_slot_freq_khz[s] = f_khz - chaos_uv_shadow_strict_khz;\n"
         "\t\t\t\tchaos_uv_slot_map[pl][1] = (u8)s;\n"
         "\t\t\t\ts++;\n"
         "\t\t\t\tvlvl_tbl[s] = safe_v;\n"
         "\t\t\t\tcx_vlvl_tbl[s] = pwr->pwrlevels[pl].cx_level;\n"
         "\t\t\t\tchaos_uv_slot_to_pl[s] = (u8)pl;\n"
         "\t\t\t\tchaos_uv_slot_freq_khz[s] = f_khz;\n"
         "\t\t\t\tchaos_uv_slot_map[pl][0] = (u8)s;\n"
         "\t\t\t\ts++;\n"
         "\t\t\t} else if (s < MAX_GX_LEVELS) {\n"
         "\t\t\t\tvlvl_tbl[s] = safe_v;\n"
         "\t\t\t\tcx_vlvl_tbl[s] = pwr->pwrlevels[pl].cx_level;\n"
         "\t\t\t\tchaos_uv_slot_to_pl[s] = (u8)pl;\n"
         "\t\t\t\tchaos_uv_slot_freq_khz[s] = f_khz;\n"
         "\t\t\t\tchaos_uv_slot_map[pl][0] = (u8)s;\n"
         "\t\t\t\tchaos_uv_slot_map[pl][1] = (u8)s;\n"
         "\t\t\t\ts++;\n"
         "\t\t\t}\n"
         "\t\t}\n"
         "\t\ttable->gpu_level_num = s;\n"
         "\t}\n",
         "chaos M16/M21 record stock DT vlvl"),
    ("**/graphics-kernel/adreno_gen8_rpmh.c",
     "\t/* Populate DCVS table with all the votes */\n"
     "\tfor (i = 1; i < table->gpu_level_num; i++) {\n"
     "\t\ttable->gx_votes[i].freq = pwr->pwrlevels[pwr->num_pwrlevels - i].gpu_freq / 1000;\n"
     "\t\ttable->gx_votes[i].vote = gx_votes[i];\n"
     "\t\ttable->gx_votes[i].dep_vote = dep_votes[i];\n"
     "\t}\n",
     "\t/* Populate DCVS table with all the votes (op13 M21 23-slot safe indexing + ACD sync) */\n"
     "\tfor (i = 1; i < table->gpu_level_num; i++) {\n"
     "\t\ttable->gx_votes[i].freq = chaos_uv_slot_freq_khz[i];\n"
     "\t\ttable->gx_votes[i].vote = gx_votes[i];\n"
     "\t\ttable->gx_votes[i].dep_vote = dep_votes[i];\n"
     "\t}\n"
     "\tchaos_uv_rebuild_acd_table(adreno_dev);\n",
     "table->gx_votes[i].freq = chaos_uv_slot_freq_khz[i];"),
    _ins("**/graphics-kernel/adreno_gen8_rpmh.c",
         "\tret = build_bw_table(adreno_dev);\n"
         "\tif (ret)\n"
         "\t\tdev_err(adreno_dev->dev.dev, \"Failed to build bw table\\n\");\n\n"
         "\treturn ret;\n"
         "}\n", "",
         "\n/* op13 fork: chaos M16/M21 live hot-reload + 23-slot shadow surf + fault rollback (opt/vendor_fix.py) */\n"
         "struct chaos_uv_req {\n"
         "\tu16 next_vlvl[MAX_GX_LEVELS];\n"
         "\tu16 next_shadow[MAX_GX_LEVELS];\n"
         "\tbool active;\n"
         "\tbool shadow_active;\n"
         "\tu32 strict_khz;\n"
         "\tint ret;\n"
         "};\n\n"
         "static void chaos_uv_apply_cb(struct adreno_device *adreno_dev, void *priv)\n"
         "{\n"
         "\tstruct kgsl_device *device = KGSL_DEVICE(adreno_dev);\n"
         "\tstruct kgsl_pwrctrl *pwr = &device->pwrctrl;\n"
         "\tstruct chaos_uv_req *req = priv;\n"
         "\tu16 prev_vlvl[MAX_GX_LEVELS], prev_shadow[MAX_GX_LEVELS];\n"
         "\tbool prev_shadow_active = chaos_uv_shadow_active;\n"
         "\tu32 prev_strict = chaos_uv_shadow_strict_khz;\n"
         "\tu32 i;\n\n"
         "\tfor (i = 0; i < chaos_uv_num_lvls; i++) {\n"
         "\t\tprev_vlvl[i] = pwr->pwrlevels[i].voltage_level;\n"
         "\t\tprev_shadow[i] = chaos_uv_shadow_vlvl[i];\n"
         "\t\tpwr->pwrlevels[i].voltage_level = req->next_vlvl[i];\n"
         "\t\tchaos_uv_shadow_vlvl[i] = req->next_shadow[i];\n"
         "\t}\n"
         "\tchaos_uv_shadow_active = req->shadow_active;\n"
         "\tchaos_uv_shadow_strict_khz = req->strict_khz;\n"
         "\treq->ret = build_dcvs_table(adreno_dev);\n"
         "\tif (req->ret) {\n"
         "\t\tfor (i = 0; i < chaos_uv_num_lvls; i++) {\n"
         "\t\t\tpwr->pwrlevels[i].voltage_level = prev_vlvl[i];\n"
         "\t\t\tchaos_uv_shadow_vlvl[i] = prev_shadow[i];\n"
         "\t\t}\n"
         "\t\tchaos_uv_shadow_active = prev_shadow_active;\n"
         "\t\tchaos_uv_shadow_strict_khz = prev_strict;\n"
         "\t\tbuild_dcvs_table(adreno_dev);\n"
         "\t\treturn;\n"
         "\t}\n"
         "\tchaos_uv_active = req->active;\n"
         "\tif (!chaos_uv_shadow_active)\n"
         "\t\tatomic_set(&chaos_uv_use_shadow, 0);\n"
         "\tWRITE_ONCE(chaos_gpu_perf_tbl_dirty, true);\n"
         "\tpr_info(\"kgsl: chaos M16/M21 live GPU UV %s shadow=%d slots=%u (coldboot queued)\\n\",\n"
         "\t\tchaos_uv_active ? \"applied\" : \"reset to stock\",\n"
         "\t\tchaos_uv_shadow_active ? 1 : 0,\n"
         "\t\tto_gen8_gmu(adreno_dev)->dcvs_table.gpu_level_num);\n"
         "}\n\n"
         "bool chaos_gpu_uv_hfi_reject_fallback(struct adreno_device *adreno_dev)\n"
         "{\n"
         "\tif (!chaos_uv_inited || !chaos_uv_shadow_active)\n"
         "\t\treturn false;\n"
         "\tchaos_uv_shadow_active = false;\n"
         "\tchaos_uv_shadow_strict_khz = 0;\n"
         "\tatomic_set(&chaos_uv_use_shadow, 0);\n"
         "\tchaos_uv_hfi_rejects++;\n"
         "\tbuild_dcvs_table(adreno_dev);\n"
         "\tWRITE_ONCE(chaos_gpu_perf_tbl_dirty, true);\n"
         "\tpr_warn(\"kgsl: chaos M21 GMU rejected 23-slot shadow table -> auto-reverted to 15-slot stock (rejects=%u)\\n\",\n"
         "\t\tchaos_uv_hfi_rejects);\n"
         "\treturn true;\n"
         "}\n\n"
         "void chaos_gpu_uv_fault_rollback(struct adreno_device *adreno_dev)\n"
         "{\n"
         "\tstruct kgsl_device *device = KGSL_DEVICE(adreno_dev);\n"
         "\tstruct kgsl_pwrctrl *pwr = &device->pwrctrl;\n"
         "\tu32 i;\n\n"
         "\tif (!chaos_uv_inited || (!chaos_uv_active && !chaos_uv_shadow_active))\n"
         "\t\treturn;\n"
         "\tfor (i = 0; i < chaos_uv_num_lvls; i++) {\n"
         "\t\tpwr->pwrlevels[i].voltage_level = chaos_uv_orig_vlvl[i];\n"
         "\t\tchaos_uv_shadow_vlvl[i] = chaos_uv_orig_vlvl[i];\n"
         "\t}\n"
         "\tchaos_uv_active = false;\n"
         "\tchaos_uv_shadow_active = false;\n"
         "\tchaos_uv_shadow_strict_khz = 0;\n"
         "\tatomic_set(&chaos_uv_use_shadow, 0);\n"
         "\tchaos_uv_rollbacks++;\n"
         "\tif (build_dcvs_table(adreno_dev) == 0)\n"
         "\t\tWRITE_ONCE(chaos_gpu_perf_tbl_dirty, true);\n"
         "\tpr_warn(\"kgsl: chaos M16/M21 GPU fault under custom/shadow UV -> auto-rolled back to stock (rollbacks=%u)\\n\",\n"
         "\t\tchaos_uv_rollbacks);\n"
         "}\n\n"
         "ssize_t chaos_gpu_uv_sysfs_show(struct kgsl_device *device, char *buf)\n"
         "{\n"
         "\tstruct kgsl_pwrctrl *pwr = &device->pwrctrl;\n"
         "\tstruct gen8_gmu_device *gmu = to_gen8_gmu(ADRENO_DEVICE(device));\n"
         "\tssize_t len = 0;\n"
         "\tu32 i;\n\n"
         "\tkgsl_mutex_lock(&device->mutex);\n"
         "\tif (!chaos_uv_inited) {\n"
         "\t\tkgsl_mutex_unlock(&device->mutex);\n"
         "\t\treturn scnprintf(buf, PAGE_SIZE, \"status=uninitialized\\n\");\n"
         "\t}\n"
         "\tlen += scnprintf(buf + len, PAGE_SIZE - len,\n"
         "\t\t\"active=%d shadow=%d surf=%d strict_khz=%u gmu_slots=%u rollbacks=%u hfi_rejects=%u switches=%u prearms=%u levels=%u arc_corners:\",\n"
         "\t\tchaos_uv_active ? 1 : 0, chaos_uv_shadow_active ? 1 : 0,\n"
         "\t\tatomic_read(&chaos_uv_use_shadow), chaos_uv_shadow_strict_khz,\n"
         "\t\tgmu->dcvs_table.gpu_level_num, chaos_uv_rollbacks, chaos_uv_hfi_rejects,\n"
         "\t\tchaos_uv_shadow_switches, chaos_uv_shadow_prearms, chaos_uv_num_lvls);\n"
         "\tfor (i = 1; i < chaos_uv_arc_num && len < PAGE_SIZE - 16; i++)\n"
         "\t\tlen += scnprintf(buf + len, PAGE_SIZE - len, \" %u\", chaos_uv_arc_vals[i]);\n"
         "\tlen += scnprintf(buf + len, PAGE_SIZE - len, \"\\n\");\n"
         "\tfor (i = 0; i < chaos_uv_num_lvls && len < PAGE_SIZE - 80; i++) {\n"
         "\t\tlen += scnprintf(buf + len, PAGE_SIZE - len,\n"
         "\t\t\t\"lvl@%2u %4uMHz orig=%3u cur=%3u uv=%3u slots=[%u,%u]\\n\",\n"
         "\t\t\ti, pwr->pwrlevels[i].gpu_freq / 1000000,\n"
         "\t\t\tchaos_uv_orig_vlvl[i], pwr->pwrlevels[i].voltage_level,\n"
         "\t\t\tchaos_uv_shadow_vlvl[i],\n"
         "\t\t\tchaos_uv_slot_map[i][0], chaos_uv_slot_map[i][1]);\n"
         "\t}\n"
         "\tkgsl_mutex_unlock(&device->mutex);\n"
         "\treturn len;\n"
         "}\n\n"
         "ssize_t chaos_gpu_uv_sysfs_store(struct kgsl_device *device, const char *buf, size_t count)\n"
         "{\n"
         "\tstruct adreno_device *adreno_dev = ADRENO_DEVICE(device);\n"
         "\tstruct kgsl_pwrctrl *pwr = &device->pwrctrl;\n"
         "\tstruct chaos_uv_req req;\n"
         "\tchar kbuf[256], *s;\n"
         "\tu16 min_vlvl;\n"
         "\tu32 i;\n"
         "\tint ret = 0, tries;\n\n"
         "\tif (!chaos_uv_inited || chaos_uv_num_lvls < 2)\n"
         "\t\treturn -ENODEV;\n"
         "\tif (count == 0 || count >= sizeof(kbuf))\n"
         "\t\treturn -EINVAL;\n"
         "\tmemcpy(kbuf, buf, count);\n"
         "\tkbuf[count] = '\\0';\n"
         "\ts = strim(kbuf);\n"
         "\t/* Sub-100us zero-coldboot live surf switch: echo \"surf 0|1\" */\n"
         "\tif (!strncmp(s, \"surf \", 5)) {\n"
         "\t\tunsigned int mode = 0;\n\n"
         "\t\tif (kstrtouint(strim(s + 5), 10, &mode) || mode > 1)\n"
         "\t\t\treturn -EINVAL;\n"
         "\t\tif (!chaos_uv_shadow_active)\n"
         "\t\t\treturn -EAGAIN;\n"
         "\t\tatomic_set(&chaos_uv_use_shadow, (int)mode);\n"
         "\t\tkgsl_mutex_lock(&device->mutex);\n"
         "\t\tchaos_uv_surf_kick_locked(adreno_dev);\n"
         "\t\tkgsl_mutex_unlock(&device->mutex);\n"
         "\t\treturn count;\n"
         "\t}\n"
         "\tmin_vlvl = chaos_uv_orig_vlvl[chaos_uv_num_lvls - 1];\n"
         "\tmemset(&req, 0, sizeof(req));\n\n"
         "\tkgsl_mutex_lock(&device->mutex);\n"
         "\tfor (i = 0; i < chaos_uv_num_lvls; i++) {\n"
         "\t\treq.next_vlvl[i] = pwr->pwrlevels[i].voltage_level;\n"
         "\t\treq.next_shadow[i] = chaos_uv_shadow_vlvl[i];\n"
         "\t}\n"
         "\treq.shadow_active = chaos_uv_shadow_active;\n"
         "\treq.strict_khz = chaos_uv_shadow_strict_khz;\n"
         "\tkgsl_mutex_unlock(&device->mutex);\n\n"
         "\tif (!strcmp(s, \"reset\") || !strcmp(s, \"0\")) {\n"
         "\t\tfor (i = 0; i < chaos_uv_num_lvls; i++) {\n"
         "\t\t\treq.next_vlvl[i] = chaos_uv_orig_vlvl[i];\n"
         "\t\t\treq.next_shadow[i] = chaos_uv_orig_vlvl[i];\n"
         "\t\t}\n"
         "\t\treq.shadow_active = false;\n"
         "\t\treq.strict_khz = 0;\n"
         "\t} else if (!strncmp(s, \"shadow_strict \", 14) || !strncmp(s, \"shadow \", 7)) {\n"
         "\t\tbool strict = !strncmp(s, \"shadow_strict \", 14);\n"
         "\t\tunsigned int step = 0;\n\n"
         "\t\tif (kstrtouint(strim(s + (strict ? 14 : 7)), 10, &step) || step == 0 || step > 6)\n"
         "\t\t\treturn -EINVAL;\n"
         "\t\tfor (i = 0; i < chaos_uv_num_lvls; i++) {\n"
         "\t\t\treq.next_vlvl[i] = chaos_uv_orig_vlvl[i];\n"
         "\t\t\treq.next_shadow[i] = (i < 8) ?\n"
         "\t\t\t\tchaos_uv_step_down(chaos_uv_orig_vlvl[i], (int)step, min_vlvl) :\n"
         "\t\t\t\tchaos_uv_orig_vlvl[i];\n"
         "\t\t}\n"
         "\t\treq.shadow_active = true;\n"
         "\t\treq.strict_khz = strict ? 1U : 0U;\n"
         "\t} else if (!strncmp(s, \"shadow_table \", 13)) {\n"
         "\t\tchar *p = strim(s + 13), *tok;\n"
         "\t\tu32 idx = 0;\n\n"
         "\t\twhile ((tok = strsep(&p, \", \")) != NULL) {\n"
         "\t\t\tunsigned int v = 0;\n\n"
         "\t\t\tif (!*tok)\n"
         "\t\t\t\tcontinue;\n"
         "\t\t\tif (idx >= chaos_uv_num_lvls || kstrtouint(tok, 10, &v))\n"
         "\t\t\t\treturn -EINVAL;\n"
         "\t\t\treq.next_vlvl[idx] = chaos_uv_orig_vlvl[idx];\n"
         "\t\t\treq.next_shadow[idx] = chaos_uv_snap_arc((u16)v, min_vlvl, chaos_uv_orig_vlvl[idx]);\n"
         "\t\t\tidx++;\n"
         "\t\t}\n"
         "\t\tif (idx != chaos_uv_num_lvls)\n"
         "\t\t\treturn -EINVAL;\n"
         "\t\treq.shadow_active = true;\n"
         "\t} else if (!strncmp(s, \"step \", 5)) {\n"
         "\t\tunsigned int step = 0;\n\n"
         "\t\tif (kstrtouint(strim(s + 5), 10, &step) || step > 8)\n"
         "\t\t\treturn -EINVAL;\n"
         "\t\treq.shadow_active = false;\n"
         "\t\treq.strict_khz = 0;\n"
         "\t\tfor (i = 0; i < chaos_uv_num_lvls; i++) {\n"
         "\t\t\tif (step == 0 || i + 1 == chaos_uv_num_lvls)\n"
         "\t\t\t\treq.next_vlvl[i] = chaos_uv_orig_vlvl[i];\n"
         "\t\t\telse\n"
         "\t\t\t\treq.next_vlvl[i] = chaos_uv_step_down(chaos_uv_orig_vlvl[i], (int)step, min_vlvl);\n"
         "\t\t\treq.next_shadow[i] = req.next_vlvl[i];\n"
         "\t\t}\n"
         "\t} else if (!strncmp(s, \"set \", 4)) {\n"
         "\t\tunsigned int lvl = 0, vlvl = 0;\n\n"
         "\t\tif (sscanf(s + 4, \"%u %u\", &lvl, &vlvl) != 2 || lvl >= chaos_uv_num_lvls)\n"
         "\t\t\treturn -EINVAL;\n"
         "\t\treq.shadow_active = false;\n"
         "\t\treq.next_vlvl[lvl] = chaos_uv_snap_arc((u16)vlvl, min_vlvl, chaos_uv_orig_vlvl[lvl]);\n"
         "\t\treq.next_shadow[lvl] = req.next_vlvl[lvl];\n"
         "\t} else if (!strncmp(s, \"table \", 6)) {\n"
         "\t\tchar *p = strim(s + 6), *tok;\n"
         "\t\tu32 idx = 0;\n\n"
         "\t\treq.shadow_active = false;\n"
         "\t\twhile ((tok = strsep(&p, \", \")) != NULL) {\n"
         "\t\t\tunsigned int v = 0;\n\n"
         "\t\t\tif (!*tok)\n"
         "\t\t\t\tcontinue;\n"
         "\t\t\tif (idx >= chaos_uv_num_lvls || kstrtouint(tok, 10, &v))\n"
         "\t\t\t\treturn -EINVAL;\n"
         "\t\t\treq.next_vlvl[idx] = chaos_uv_snap_arc((u16)v, min_vlvl, chaos_uv_orig_vlvl[idx]);\n"
         "\t\t\treq.next_shadow[idx] = req.next_vlvl[idx];\n"
         "\t\t\tidx++;\n"
         "\t\t}\n"
         "\t\tif (idx != chaos_uv_num_lvls)\n"
         "\t\t\treturn -EINVAL;\n"
         "\t} else {\n"
         "\t\treturn -EINVAL;\n"
         "\t}\n\n"
         "\tfor (i = 0; i < chaos_uv_num_lvls; i++) {\n"
         "\t\tif (req.next_vlvl[i] != chaos_uv_orig_vlvl[i] || req.shadow_active) {\n"
         "\t\t\treq.active = true;\n"
         "\t\t\tbreak;\n"
         "\t\t}\n"
         "\t}\n\n"
         "\tfor (tries = 0; tries < 5; tries++) {\n"
         "\t\treq.ret = 0;\n"
         "\t\tret = adreno_power_cycle(adreno_dev, chaos_uv_apply_cb, &req);\n"
         "\t\tif (ret != -ETIMEDOUT)\n"
         "\t\t\tbreak;\n"
         "\t\tmsleep(25);\n"
         "\t}\n"
         "\tif (ret)\n"
         "\t\treturn ret;\n"
         "\treturn req.ret ? req.ret : (ssize_t)count;\n"
         "}\n",
         "chaos M16/M21 live hot-reload"),
    _ins("**/graphics-kernel/adreno_gen8_hfi.c",
         "int gen8_hfi_send_gpu_perf_table(struct adreno_device *adreno_dev)\n{\n", "",
         "\t/* op13 fork: chaos M16/M21 force HFI perf-table repack + shadow reject fallback (opt/vendor_fix.py) */\n"
         "\textern bool chaos_gpu_perf_tbl_dirty;\n"
         "\textern bool chaos_gpu_uv_hfi_reject_fallback(struct adreno_device *adreno_dev);\n",
         "chaos M16/M21 force HFI perf-table repack"),
    _ins("**/graphics-kernel/adreno_gen8_hfi.c",
         "",
         "\t/* Already setup, so just send cmd */\n"
         "\tif (cmd->hdr)\n",
         "\tif (READ_ONCE(chaos_gpu_perf_tbl_dirty)) {\n"
         "\t\tcmd->hdr = 0;\n"
         "\t\tWRITE_ONCE(chaos_gpu_perf_tbl_dirty, false);\n"
         "\t}\n\n",
         "if (READ_ONCE(chaos_gpu_perf_tbl_dirty))"),
    ("**/graphics-kernel/adreno_gen8_hfi.c",
     "\tresult = gen8_hfi_send_gpu_perf_table(adreno_dev);\n"
     "\tif (result)\n"
     "\t\tgoto err;\n",
     "\tresult = gen8_hfi_send_gpu_perf_table(adreno_dev);\n"
     "\tif (result) {\n"
     "\t\textern bool chaos_gpu_uv_hfi_reject_fallback(struct adreno_device *adreno_dev);\n"
     "\t\tif (chaos_gpu_uv_hfi_reject_fallback(adreno_dev))\n"
     "\t\t\tresult = gen8_hfi_send_gpu_perf_table(adreno_dev);\n"
     "\t\tif (result)\n"
     "\t\t\tgoto err;\n"
     "\t}\n",
     "if (chaos_gpu_uv_hfi_reject_fallback(adreno_dev))"),
    ("**/graphics-kernel/adreno_gen8_hwsched.c",
     "\treq.freq = gmu->dcvs_table.gpu_level_num - pwr->default_pwrlevel - 1;\n",
     "\t{\n"
     "\t\textern u32 chaos_gpu_pwrlevel_to_gmu_idx(struct adreno_device *adreno_dev, u32 gpu_pwrlevel, bool for_slumber);\n"
     "\t\t(void)gmu;\n"
     "\t\treq.freq = chaos_gpu_pwrlevel_to_gmu_idx(adreno_dev, pwr->default_pwrlevel, true);\n"
     "\t}\n",
     "chaos_gpu_pwrlevel_to_gmu_idx(adreno_dev, pwr->default_pwrlevel, true)"),
    ("**/graphics-kernel/adreno_gen8_hwsched.c",
     "\tif (gpu_pwrlevel < table->gpu_level_num - 1)\n"
     "\t\treq.freq = table->gpu_level_num - gpu_pwrlevel - 1;\n",
     "\tif (gpu_pwrlevel != INVALID_DCVS_IDX && gpu_pwrlevel < pwr->num_pwrlevels) {\n"
     "\t\textern u32 chaos_gpu_pwrlevel_to_gmu_idx(struct adreno_device *adreno_dev, u32 gpu_pwrlevel, bool for_slumber);\n"
     "\t\treq.freq = chaos_gpu_pwrlevel_to_gmu_idx(adreno_dev, gpu_pwrlevel, false);\n"
     "\t}\n",
     "chaos_gpu_pwrlevel_to_gmu_idx(adreno_dev, gpu_pwrlevel, false)"),
    ("**/graphics-kernel/adreno_gen8_gmu.c",
     "\tint perf_idx = gmu->dcvs_table.gpu_level_num -\n"
     "\t\t\tpwr->default_pwrlevel - 1;\n",
     "\textern u32 chaos_gpu_pwrlevel_to_gmu_idx(struct adreno_device *adreno_dev, u32 gpu_pwrlevel, bool for_slumber);\n"
     "\tint perf_idx = (int)chaos_gpu_pwrlevel_to_gmu_idx(adreno_dev, pwr->default_pwrlevel, true);\n"
     "\t(void)gmu;\n",
     "chaos_gpu_pwrlevel_to_gmu_idx(adreno_dev, pwr->default_pwrlevel, true)"),
    ("**/graphics-kernel/adreno_gen8_gmu.c",
     "\tif (gpu_pwrlevel < table->gpu_level_num - 1)\n"
     "\t\treq.freq = table->gpu_level_num - gpu_pwrlevel - 1;\n",
     "\tif (gpu_pwrlevel != INVALID_DCVS_IDX && gpu_pwrlevel < pwr->num_pwrlevels) {\n"
     "\t\textern u32 chaos_gpu_pwrlevel_to_gmu_idx(struct adreno_device *adreno_dev, u32 gpu_pwrlevel, bool for_slumber);\n"
     "\t\treq.freq = chaos_gpu_pwrlevel_to_gmu_idx(adreno_dev, gpu_pwrlevel, false);\n"
     "\t}\n",
     "chaos_gpu_pwrlevel_to_gmu_idx(adreno_dev, gpu_pwrlevel, false)"),
    _ins("**/graphics-kernel/adreno_gen8_gmu.c",
         "\t\tWARN(1, \"OOB request %s timed out\\n\", oob_to_str(req));\n"
         "\t\tret = -ETIMEDOUT;\n", "",
         "\t\t/* op13 fork: chaos M22 rollback shadow UV on GMU OOB stall (opt/vendor_fix.py) */\n"
         "\t\t{\n"
         "\t\t\textern void chaos_gpu_uv_fault_rollback(struct adreno_device *adreno_dev);\n"
         "\t\t\tchaos_gpu_uv_fault_rollback(adreno_dev);\n"
         "\t\t}\n",
         "chaos M22 rollback shadow UV on GMU OOB stall"),
    # M20 (Peak B): KGSL causal submit tracker + Gen8-GMU-native SLUMBER pre-wake via adreno_touch_wake
    _ins("**/graphics-kernel/kgsl.c",
         '#include "kgsl_pool.h"\n', "",
         "#ifdef CONFIG_SCHED_CLASS_EXT\n"
         "#include <linux/chaos_causal.h>\n"
         "/* op13 fork: chaos M20 Gen8-GMU-native SLUMBER pre-wake via adreno_touch_wake (opt/vendor_fix.py) */\n"
         "extern void adreno_touch_wake(struct kgsl_device *device);\n"
         "static struct kgsl_device *chaos_kgsl_dev;\n"
         "static void chaos_kgsl_prewake_trigger(void)\n"
         "{\n"
         "\tstruct kgsl_device *dev = READ_ONCE(chaos_kgsl_dev);\n\n"
         "\tif (dev && READ_ONCE(dev->state) == KGSL_STATE_SLUMBER)\n"
         "\t\tadreno_touch_wake(dev);\n"
         "}\n"
         "#endif\n",
         "chaos M20 Gen8-GMU-native SLUMBER pre-wake"),
    _ins("**/graphics-kernel/kgsl.c",
         "\ttype = _process_command_input(device, param->flags, param->numcmds,\n"
         "\t\t\tparam->numobjs, param->numsyncs);\n"
         "\tif (!type)\n"
         "\t\treturn -EINVAL;\n\n"
         "\tcontext = kgsl_context_get_owner(dev_priv, param->context_id);\n"
         "\tif (context == NULL)\n"
         "\t\treturn -EINVAL;\n\n",
         "\tif (type & SYNCOBJ_TYPE) {\n",
         "#ifdef CONFIG_SCHED_CLASS_EXT\n"
         "\tchaos_causal_on_gpu_submit((u32)current->tgid);\n"
         "#endif\n",
         "chaos_causal_on_gpu_submit"),
    _ins("**/graphics-kernel/kgsl.c",
         "\tINIT_WORK(&device->work_period_ws, _log_gpu_work_events);\n", "",
         "#ifdef CONFIG_SCHED_CLASS_EXT\n"
         "\tWRITE_ONCE(chaos_kgsl_dev, device);\n"
         "\tWRITE_ONCE(chaos_kgsl_prewake_fn, chaos_kgsl_prewake_trigger);\n"
         "#endif\n",
         "chaos_kgsl_prewake_fn"),
    _ins("**/graphics-kernel/kgsl.c",
         "void kgsl_device_platform_remove(struct kgsl_device *device)\n{\n", "",
         "\t{\n"
         "\t\textern void chaos_gpu_uv_device_remove(void);\n"
         "\t\tchaos_gpu_uv_device_remove();\n"
         "\t}\n"
         "#ifdef CONFIG_SCHED_CLASS_EXT\n"
         "\tWRITE_ONCE(chaos_kgsl_prewake_fn, NULL);\n"
         "\tWRITE_ONCE(chaos_kgsl_dev, NULL);\n"
         "#endif\n",
         "chaos_gpu_uv_device_remove();"),
    _ins("**/graphics-kernel/adreno_gen8_hwsched.c",
         "",
         "\t/*\n"
         "\t * When we reset, we want to coldboot incase any scratch corruption\n"
         "\t * has occurred before we faulted.\n"
         "\t */\n"
         "\tgmu_core_mark_for_coldboot(KGSL_DEVICE(adreno_dev));\n",
         "\t/* op13 fork: chaos M16 auto-rollback custom GPU UV on fault (opt/vendor_fix.py) */\n"
         "\t{\n"
         "\t\textern void chaos_gpu_uv_fault_rollback(struct adreno_device *adreno_dev);\n"
         "\t\tchaos_gpu_uv_fault_rollback(adreno_dev);\n"
         "\t}\n\n",
         "chaos M16 auto-rollback custom GPU UV on fault"),
    # SM8750 (Adreno 830 / gen80000_gmu.bin) uses host_based_dcvs=true and does not implement
    # SM8850's HFI_VALUE_DCVS_TUNING_PARAM (0x84); sending it at first boot triggers GMU HFI Error
    # 8/1345 (HandleHfiCommand) -> Fault id:32 -> 5.7 MB GMU snapshot & cold reset on every boot.
    _ins("**/graphics-kernel/adreno_gen8_hwsched_hfi.c",
         "int gen8_hwsched_set_gmu_based_dcvs_value(struct adreno_device *adreno_dev, u32 type,\n"
         "\t\tu32 subtype, u32 val, bool default_vote)\n"
         "{\n"
         "\tint ret;\n", "",
         "\n\t/* op13: SM8750 uses host_based_dcvs; skip GMU-based DCVS HFI (opt/vendor_fix.py) */\n"
         "\tif (KGSL_DEVICE(adreno_dev)->host_based_dcvs)\n"
         "\t\treturn 0;\n",
         "SM8750 uses host_based_dcvs; skip GMU-based DCVS HFI"),
    _ins("**/graphics-kernel/adreno_gen8_hwsched_hfi.c",
         "void gen8_hwsched_set_tuning_attrs(struct adreno_device *adreno_dev, u32 type,\n"
         "\t\tu32 subtype, u32 val)\n"
         "{\n"
         "\tstruct adreno_hwsched *hwsched = &adreno_dev->hwsched;\n"
         "\tint ret;\n"
         "\tu32 data = GPU_DCVS_TUNING_INVALID_VALUE;\n", "",
         "\n\t/* op13: SM8750 uses host_based_dcvs; skip GMU DCVS tuning set HFI (opt/vendor_fix.py) */\n"
         "\tif (KGSL_DEVICE(adreno_dev)->host_based_dcvs)\n"
         "\t\treturn;\n",
         "SM8750 uses host_based_dcvs; skip GMU DCVS tuning set HFI"),
    _ins("**/graphics-kernel/adreno_gen8_hwsched_hfi.c",
         "void gen8_hwsched_hfi_get_dcvs_tuning_attrs(struct adreno_device *adreno_dev,\n"
         "\tu32 subtype, u32 *data)\n"
         "{\n"
         "\tstruct hfi_get_value_cmd cmd;\n"
         "\tstruct device *gmu_pdev_dev = GMU_PDEV_DEV(KGSL_DEVICE(adreno_dev));\n"
         "\tstruct gen8_gmu_device *gmu = to_gen8_gmu(adreno_dev);\n"
         "\tstruct gen8_hwsched_hfi *hfi = to_gen8_hwsched_hfi(adreno_dev);\n"
         "\tstruct pending_cmd pending_ack;\n"
         "\tu32 seqnum;\n"
         "\tu32 num_values;\n"
         "\tu32 total_dwords;\n"
         "\tu32 hdr_size_in_dwords = 2;\n"
         "\tint ret;\n", "",
         "\n\t/* op13: SM8750 gen80000_gmu.bin rejects HFI_VALUE_DCVS_TUNING_PARAM (8/1345) under host_based_dcvs (opt/vendor_fix.py) */\n"
         "\tif (KGSL_DEVICE(adreno_dev)->host_based_dcvs)\n"
         "\t\treturn;\n",
         "SM8750 gen80000_gmu.bin rejects HFI_VALUE_DCVS_TUNING_PARAM"),
    _ins("**/graphics-kernel/adreno_sysfs.c",
         "static DEVICE_ATTR_RO(gpufault_procs);\n", "",
         "\n/* op13 fork: chaos M16 live GPU UV sysfs node (opt/vendor_fix.py) */\n"
         "extern ssize_t chaos_gpu_uv_sysfs_show(struct kgsl_device *device, char *buf);\n"
         "extern ssize_t chaos_gpu_uv_sysfs_store(struct kgsl_device *device, const char *buf, size_t count);\n\n"
         "static ssize_t chaos_gpu_uv_show(struct device *dev, struct device_attribute *attr, char *buf)\n"
         "{\n"
         "\treturn chaos_gpu_uv_sysfs_show(dev_get_drvdata(dev), buf);\n"
         "}\n\n"
         "static ssize_t chaos_gpu_uv_store(struct device *dev, struct device_attribute *attr,\n"
         "\t\t\t\t  const char *buf, size_t count)\n"
         "{\n"
         "\treturn chaos_gpu_uv_sysfs_store(dev_get_drvdata(dev), buf, count);\n"
         "}\n"
         "static DEVICE_ATTR_RW(chaos_gpu_uv);\n",
         "chaos M16 live GPU UV sysfs node"),
    _ins("**/graphics-kernel/adreno_sysfs.c",
         "\t&dev_attr_gpufault_procs.attr,\n", "",
         "\t&dev_attr_chaos_gpu_uv.attr,\n",
         "&dev_attr_chaos_gpu_uv.attr,"),
    # M30: Adreno 830 HWSCHED lock-free inline GMU submit fastpath + C0 clean-core affinity + live sysfs telemetry
    _ins("**/graphics-kernel/adreno_hwsched.c",
         "#include <linux/sched/clock.h>\n", "",
         "#include <linux/percpu.h>\n"
         "#include <linux/sched/isolation.h>\n\n"
         "/* op13 fork: chaos M30 HWSCHED lock-free inline GMU submit fastpath (opt/vendor_fix.py) */\n"
         "static u32 chaos_hwsched_fast_en = 1;\n"
         "struct chaos_hwsched_pcpu {\n"
         "\tu64 inline_fast;\n"
         "\tu64 inline_hk;\n"
         "\tu64 inline_defer;\n"
         "\tu64 inline_fb;\n"
         "\tu64 work_skip;\n"
         "};\n"
         "static DEFINE_PER_CPU(struct chaos_hwsched_pcpu, chaos_hwsched_stats);\n\n"
         "static inline bool chaos_hwsched_need_housekeep(struct kgsl_device *device,\n"
         "\t\t\t\t\t\tbool *timer_due_out)\n"
         "{\n"
         "\ts64 timeout_ms = atomic64_read(&device->pwrctrl.interval_timeout);\n"
         "\tunsigned long half_idle = (timeout_ms > 0) ? msecs_to_jiffies((u64)timeout_ms >> 1) : 0;\n"
         "\tunsigned long idle_j = READ_ONCE(device->idle_jiffies);\n"
         "\tbool pwr_due = READ_ONCE(device->pwrscale.enabled) &&\n"
         "\t\tktime_compare(ktime_get(), READ_ONCE(device->pwrscale.next_governor_call)) >= 0;\n"
         "\tbool timer_due = !idle_j || !timer_pending(&device->idle_timer) ||\n"
         "\t\t!time_before(jiffies + half_idle, idle_j);\n\n"
         "\tif (timer_due_out)\n"
         "\t\t*timer_due_out = timer_due;\n"
         "\treturn pwr_due || timer_due;\n"
         "}\n",
         "chaos M30 HWSCHED lock-free inline GMU submit fastpath"),
    ("**/graphics-kernel/adreno_hwsched.c",
     "static void adreno_hwsched_issuecmds(struct adreno_device *adreno_dev)\n"
     "{\n"
     "\tstruct adreno_hwsched *hwsched = &adreno_dev->hwsched;\n"
     "\tstruct kgsl_device *device = KGSL_DEVICE(adreno_dev);\n\n"
     "\tspin_lock(&device->submit_lock);\n"
     "\t/* If GPU state is not ACTIVE, schedule the work for later */\n"
     "\tif (device->skip_inline_submit) {\n"
     "\t\tspin_unlock(&device->submit_lock);\n"
     "\t\tgoto done;\n"
     "\t}\n"
     "\tdevice->submit_now++;\n"
     "\tspin_unlock(&device->submit_lock);\n\n"
     "\t/* If the dispatcher is busy then schedule the work for later */\n"
     "\tif (!mutex_trylock(&hwsched->mutex)) {\n"
     "\t\t_decrement_submit_now(device);\n"
     "\t\tgoto done;\n"
     "\t}\n\n"
     "\tif (!adreno_gpu_fault(adreno_dev))\n"
     "\t\thwsched_issuecmds(adreno_dev);\n\n"
     "\tif (hwsched->inflight > 0) {\n"
     "\t\tkgsl_mutex_lock(&device->mutex);\n"
     "\t\tkgsl_pwrscale_update(device);\n"
     "\t\tkgsl_start_idle_timer(device);\n"
     "\t\tkgsl_mutex_unlock(&device->mutex);\n"
     "\t}\n\n"
     "\tmutex_unlock(&hwsched->mutex);\n"
     "\t_decrement_submit_now(device);\n"
     "\treturn;\n\n"
     "done:\n"
     "\tadreno_scheduler_queue(adreno_dev);\n"
     "}\n",
     "static void adreno_hwsched_issuecmds(struct adreno_device *adreno_dev)\n"
     "{\n"
     "\tstruct adreno_hwsched *hwsched = &adreno_dev->hwsched;\n"
     "\tstruct kgsl_device *device = KGSL_DEVICE(adreno_dev);\n"
     "\tbool defer_hk = false;\n\n"
     "\tspin_lock(&device->submit_lock);\n"
     "\t/* If GPU state is not ACTIVE, schedule the work for later */\n"
     "\tif (device->skip_inline_submit) {\n"
     "\t\tspin_unlock(&device->submit_lock);\n"
     "\t\tthis_cpu_inc(chaos_hwsched_stats.inline_fb);\n"
     "\t\tgoto done;\n"
     "\t}\n"
     "\tdevice->submit_now++;\n"
     "\tspin_unlock(&device->submit_lock);\n\n"
     "\t/* If the dispatcher is busy then schedule the work for later */\n"
     "\tif (!mutex_trylock(&hwsched->mutex)) {\n"
     "\t\t_decrement_submit_now(device);\n"
     "\t\tthis_cpu_inc(chaos_hwsched_stats.inline_fb);\n"
     "\t\tgoto done;\n"
     "\t}\n\n"
     "\tif (!adreno_gpu_fault(adreno_dev))\n"
     "\t\thwsched_issuecmds(adreno_dev);\n\n"
     "\tif (hwsched->inflight > 0) {\n"
     "\t\tif (READ_ONCE(chaos_hwsched_fast_en)) {\n"
     "\t\t\tbool timer_due = false;\n\n"
     "\t\t\tif (unlikely(chaos_hwsched_need_housekeep(device, &timer_due))) {\n"
     "\t\t\t\tif (kgsl_mutex_trylock(&device->mutex)) {\n"
     "\t\t\t\t\tkgsl_pwrscale_update(device);\n"
     "\t\t\t\t\tkgsl_start_idle_timer(device);\n"
     "\t\t\t\t\tkgsl_mutex_unlock(&device->mutex);\n"
     "\t\t\t\t\tthis_cpu_inc(chaos_hwsched_stats.inline_hk);\n"
     "\t\t\t\t} else if (timer_due) {\n"
     "\t\t\t\t\tdefer_hk = true;\n"
     "\t\t\t\t\tthis_cpu_inc(chaos_hwsched_stats.inline_defer);\n"
     "\t\t\t\t} else {\n"
     "\t\t\t\t\tthis_cpu_inc(chaos_hwsched_stats.inline_fast);\n"
     "\t\t\t\t}\n"
     "\t\t\t} else {\n"
     "\t\t\t\tthis_cpu_inc(chaos_hwsched_stats.inline_fast);\n"
     "\t\t\t}\n"
     "\t\t} else {\n"
     "\t\t\tkgsl_mutex_lock(&device->mutex);\n"
     "\t\t\tkgsl_pwrscale_update(device);\n"
     "\t\t\tkgsl_start_idle_timer(device);\n"
     "\t\t\tkgsl_mutex_unlock(&device->mutex);\n"
     "\t\t\tthis_cpu_inc(chaos_hwsched_stats.inline_hk);\n"
     "\t\t}\n"
     "\t}\n\n"
     "\tmutex_unlock(&hwsched->mutex);\n"
     "\t_decrement_submit_now(device);\n"
     "\tif (unlikely(defer_hk))\n"
     "\t\tadreno_scheduler_queue(adreno_dev);\n"
     "\treturn;\n\n"
     "done:\n"
     "\tadreno_scheduler_queue(adreno_dev);\n"
     "}\n",
     "chaos_hwsched_need_housekeep(device, &timer_due)"),
    _ins("**/graphics-kernel/adreno_hwsched.c",
         "static ADRENO_SYSFS_BOOL(ft_long_ib_detect);\n", "",
         "\n/* op13 fork: chaos M30 HWSCHED fastpath sysfs telemetry (opt/vendor_fix.py) */\n"
         "static ssize_t chaos_hwsched_show(struct device *dev,\n"
         "\t\t\t\t  struct device_attribute *attr, char *buf)\n"
         "{\n"
         "\tstruct chaos_hwsched_pcpu tot = {};\n"
         "\tint cpu;\n\n"
         "\tfor_each_possible_cpu(cpu) {\n"
         "\t\tconst struct chaos_hwsched_pcpu *p = per_cpu_ptr(&chaos_hwsched_stats, cpu);\n\n"
         "\t\ttot.inline_fast += READ_ONCE(p->inline_fast);\n"
         "\t\ttot.inline_hk += READ_ONCE(p->inline_hk);\n"
         "\t\ttot.inline_defer += READ_ONCE(p->inline_defer);\n"
         "\t\ttot.inline_fb += READ_ONCE(p->inline_fb);\n"
         "\t\ttot.work_skip += READ_ONCE(p->work_skip);\n"
         "\t}\n"
         "\treturn scnprintf(buf, PAGE_SIZE,\n"
         "\t\t\"enable=%u inline_fast=%lld inline_hk=%lld inline_defer=%lld inline_fb=%lld work_skip=%lld\\n\",\n"
         "\t\tREAD_ONCE(chaos_hwsched_fast_en),\n"
         "\t\t(long long)tot.inline_fast,\n"
         "\t\t(long long)tot.inline_hk,\n"
         "\t\t(long long)tot.inline_defer,\n"
         "\t\t(long long)tot.inline_fb,\n"
         "\t\t(long long)tot.work_skip);\n"
         "}\n\n"
         "static ssize_t chaos_hwsched_store(struct device *dev,\n"
         "\t\t\t\t   struct device_attribute *attr,\n"
         "\t\t\t\t   const char *buf, size_t count)\n"
         "{\n"
         "\tu32 val = 0;\n\n"
         "\tif (kstrtou32(buf, 10, &val))\n"
         "\t\treturn -EINVAL;\n"
         "\tWRITE_ONCE(chaos_hwsched_fast_en, val ? 1U : 0U);\n"
         "\treturn count;\n"
         "}\n"
         "static DEVICE_ATTR_RW(chaos_hwsched);\n",
         "chaos M30 HWSCHED fastpath sysfs telemetry"),
    _ins("**/graphics-kernel/adreno_hwsched.c",
         "\t&adreno_attr_ft_long_ib_detect.attr.attr,\n", "",
         "\t&dev_attr_chaos_hwsched.attr,\n",
         "&dev_attr_chaos_hwsched.attr,"),
    ("**/graphics-kernel/adreno_hwsched.c",
     "\tif (hwsched->inflight == 0) {\n"
     "\t\thwsched_power_down(adreno_dev);\n"
     "\t} else {\n"
     "\t\tkgsl_mutex_lock(&device->mutex);\n"
     "\t\tkgsl_pwrscale_update(device);\n"
     "\t\tkgsl_start_idle_timer(device);\n"
     "\t\tkgsl_mutex_unlock(&device->mutex);\n"
     "\t}\n",
     "\tif (hwsched->inflight == 0) {\n"
     "\t\thwsched_power_down(adreno_dev);\n"
     "\t} else if (READ_ONCE(chaos_hwsched_fast_en) &&\n"
     "\t\t   !chaos_hwsched_need_housekeep(device, NULL)) {\n"
     "\t\tthis_cpu_inc(chaos_hwsched_stats.work_skip);\n"
     "\t} else {\n"
     "\t\tkgsl_mutex_lock(&device->mutex);\n"
     "\t\tkgsl_pwrscale_update(device);\n"
     "\t\tkgsl_start_idle_timer(device);\n"
     "\t\tkgsl_mutex_unlock(&device->mutex);\n"
     "\t}\n",
     "this_cpu_inc(chaos_hwsched_stats.work_skip);"),
    _ins("**/graphics-kernel/adreno_hwsched.c",
         "\tsched_set_fifo(adreno_dev->scheduler_worker->task);\n", "",
         "\n\t/* op13 M30: pin RT kgsl_hwsched kthread to clean C0 cores (2-5), off IRQ 0-1 & nohz_full 6-7 (opt/vendor_fix.py) */\n"
         "\t{\n"
         "\t\tcpumask_t gpu_mask;\n"
         "\t\tint c;\n\n"
         "\t\tcpumask_and(&gpu_mask, cpu_online_mask,\n"
         "\t\t\t    housekeeping_cpumask(HK_TYPE_TICK));\n"
         "\t\tfor (c = 0; c < 2 && c < nr_cpu_ids; c++)\n"
         "\t\t\tcpumask_clear_cpu(c, &gpu_mask);\n"
         "\t\tif (cpumask_empty(&gpu_mask))\n"
         "\t\t\tcpumask_and(&gpu_mask, cpu_online_mask,\n"
         "\t\t\t\t    housekeeping_cpumask(HK_TYPE_TICK));\n"
         "\t\tif (!cpumask_empty(&gpu_mask))\n"
         "\t\t\tset_cpus_allowed_ptr(adreno_dev->scheduler_worker->task, &gpu_mask);\n"
         "\t}\n",
         "op13 M30: pin RT kgsl_hwsched kthread"),
    # M17: CONFIG_SCHEDSTATS=n empties struct sched_statistics (guard futex.c sleep_start & skip dead task_rq_lock)
    ("**/synchronize/futex.c",
     "\tstruct sched_entity *se;\n"
     "\tstruct rq *rq;\n"
     "\tstruct rq_flags rf;\n"
     "\tstruct futex_q *this, *next, *cur;\n"
     "\tstruct task_struct *first_normal_waiter = NULL;\n"
     "\tu64 sleep_start, delta;\n"
     "\tint prio;\n"
     "\tstruct oplus_task_struct *ots;\n"
     "\tstruct sched_statistics *se_stst;\n",
     "#ifdef CONFIG_SCHEDSTATS\t/* op13 M17: CONFIG_SCHEDSTATS=n (opt/vendor_fix.py) */\n"
     "\tstruct sched_entity *se;\n"
     "\tstruct rq *rq;\n"
     "\tstruct rq_flags rf;\n"
     "\tu64 sleep_start, delta;\n"
     "\tstruct sched_statistics *se_stst;\n"
     "#endif\n"
     "\tstruct futex_q *this, *next, *cur;\n"
     "\tstruct task_struct *first_normal_waiter = NULL;\n"
     "\tint prio;\n"
     "\tstruct oplus_task_struct *ots;\n",
     "op13 M17: CONFIG_SCHEDSTATS=n"),
    ("**/synchronize/futex.c",
     "\trq = task_rq_lock(first_normal_waiter, &rf);\n"
     "\tse = &first_normal_waiter->se;\n"
     "\tse_stst = __schedstats_from_se(se);\n"
     "\tsleep_start = se_stst->sleep_start;\n\n"
     "\tif (sleep_start) {\n"
     "\t\tupdate_rq_clock(rq);\n"
     "\t\tdelta = rq_clock(rq) - sleep_start;\n\n"
     "\t\tif ((s64)delta < 0)\n"
     "\t\t\tdelta = 0;\n\n"
     "\t\tif (delta > FUTEX_WAITER_TOLERATE_THRESHOLD) {\n"
     "\t\t\tcond_trace_printk(locking_opt_debug(LK_DEBUG_FTRACE),\n"
     "\t\t\t\t\"futex waiter(comm=%-12s pid=%d tgid=%d sleep_start=%llu) has blocked too long(%llu ns), do not rob it, please\\n\",\n"
     "\t\t\t\tfirst_normal_waiter->comm, first_normal_waiter->pid,\n"
     "\t\t\t\tfirst_normal_waiter->tgid, sleep_start, delta);\n"
     "\t\t\ttask_rq_unlock(rq, first_normal_waiter, &rf);\n"
     "\t\t\treturn;\n"
     "\t\t}\n"
     "\t}\n"
     "\ttask_rq_unlock(rq, first_normal_waiter, &rf);\n",
     "#ifdef CONFIG_SCHEDSTATS\t/* op13 M17: skip sched_statistics sleep_start when CONFIG_SCHEDSTATS=n (opt/vendor_fix.py) */\n"
     "\trq = task_rq_lock(first_normal_waiter, &rf);\n"
     "\tse = &first_normal_waiter->se;\n"
     "\tse_stst = __schedstats_from_se(se);\n"
     "\tsleep_start = se_stst->sleep_start;\n\n"
     "\tif (sleep_start) {\n"
     "\t\tupdate_rq_clock(rq);\n"
     "\t\tdelta = rq_clock(rq) - sleep_start;\n\n"
     "\t\tif ((s64)delta < 0)\n"
     "\t\t\tdelta = 0;\n\n"
     "\t\tif (delta > FUTEX_WAITER_TOLERATE_THRESHOLD) {\n"
     "\t\t\tcond_trace_printk(locking_opt_debug(LK_DEBUG_FTRACE),\n"
     "\t\t\t\t\"futex waiter(comm=%-12s pid=%d tgid=%d sleep_start=%llu) has blocked too long(%llu ns), do not rob it, please\\n\",\n"
     "\t\t\t\tfirst_normal_waiter->comm, first_normal_waiter->pid,\n"
     "\t\t\t\tfirst_normal_waiter->tgid, sleep_start, delta);\n"
     "\t\t\ttask_rq_unlock(rq, first_normal_waiter, &rf);\n"
     "\t\t\treturn;\n"
     "\t\t}\n"
     "\t}\n"
     "\ttask_rq_unlock(rq, first_normal_waiter, &rf);\n"
     "#endif\n",
     "op13 M17: skip sched_statistics sleep_start"),
    # M18: guard frame_group cpufreq_update_util_wrap against unlocked/remote rq_clock WARN_ON_ONCE without WALT
    (_FG,
     "static inline void cpufreq_update_util_wrap(struct rq *rq, unsigned int flags)\n"
     "{\n"
     "\tunsigned long lock_flags;\n\n"
     "\traw_spin_lock_irqsave(&freq_protect_lock, lock_flags);\n"
     "\tcpufreq_update_util(rq, flags);\n"
     "\traw_spin_unlock_irqrestore(&freq_protect_lock, lock_flags);\n"
     "}\n",
     "static inline void cpufreq_update_util_wrap(struct rq *rq, unsigned int flags)\n"
     "{\n"
     "\tunsigned long lock_flags;\n\n"
     "\t/* op13 M18: guard unlocked/remote rq against rq_clock WARN_ON_ONCE without WALT (opt/vendor_fix.py) */\n"
     "\tif (rq != this_rq() || rq->clock_update_flags < RQCF_ACT_SKIP)\n"
     "\t\treturn;\n"
     "\traw_spin_lock_irqsave(&freq_protect_lock, lock_flags);\n"
     "\tcpufreq_update_util(rq, flags);\n"
     "\traw_spin_unlock_irqrestore(&freq_protect_lock, lock_flags);\n"
     "}\n",
     "op13 M18: guard unlocked/remote rq"),
    # M22: Display Zero-Jank Pipeline (pin crtc_commit/crtc_event off IRQ 0-1 & nohz_full 6-7 + zero-hop frame-done Causal-DAG pulse)
    (_MSM_DRV,
     "#include <linux/kthread.h>\n",
     "#include <linux/kthread.h>\n#include <linux/sched/isolation.h>\n",
     "#include <linux/sched/isolation.h>"),
    (_MSM_DRV,
     "\tparam.sched_priority = 16;\n"
     "\tret = sched_setscheduler(task, SCHED_FIFO, &param);\n"
     "\tif (ret)\n"
     "\t\tpr_warn(\"pid:%d name:%s priority update failed: %d\\n\",\n"
     "\t\t\tcurrent->tgid, task->comm, ret);\n"
     "}\n",
     "\tparam.sched_priority = 16;\n"
     "\tret = sched_setscheduler(task, SCHED_FIFO, &param);\n"
     "\tif (ret)\n"
     "\t\tpr_warn(\"pid:%d name:%s priority update failed: %d\\n\",\n"
     "\t\t\tcurrent->tgid, task->comm, ret);\n\n"
     "\t/* op13 M22: pin crtc_commit/crtc_event RT kthreads to clean C0 cores (2-5), off IRQ 0-1 & nohz_full 6-7 (opt/vendor_fix.py) */\n"
     "\t{\n"
     "\t\tcpumask_t disp_mask;\n"
     "\t\tint c;\n\n"
     "\t\tcpumask_and(&disp_mask, cpu_online_mask,\n"
     "\t\t\t    housekeeping_cpumask(HK_TYPE_TICK));\n"
     "\t\tfor (c = 0; c < 2 && c < nr_cpu_ids; c++)\n"
     "\t\t\tcpumask_clear_cpu(c, &disp_mask);\n"
     "\t\tif (cpumask_empty(&disp_mask))\n"
     "\t\t\tcpumask_and(&disp_mask, cpu_online_mask,\n"
     "\t\t\t\t    housekeeping_cpumask(HK_TYPE_TICK));\n"
     "\t\tif (!cpumask_empty(&disp_mask))\n"
     "\t\t\tset_cpus_allowed_ptr(task, &disp_mask);\n"
     "\t}\n"
     "}\n",
     "op13 M22: pin crtc_commit/crtc_event RT kthreads"),
    (_SDE_CRTC,
     "#include <linux/ktime.h>\n",
     "#include <linux/ktime.h>\n"
     "#if IS_ENABLED(CONFIG_SCHED_CLASS_EXT)\n"
     "#include <linux/chaos_soc.h>\n"
     "#include <linux/chaos_causal.h>\n"
     "#endif\n",
     "#include <linux/chaos_causal.h>"),
    (_SDE_CRTC,
     "\tfevent->event = event;\n"
     "\tfevent->ts = ts;\n"
     "\tfevent->crtc = crtc;\n"
     "\tfevent->connector = cb_data->connector;\n"
     "\tkthread_queue_work(&priv->event_thread[crtc_id].worker, &fevent->work);\n",
     "\tfevent->event = event;\n"
     "\tfevent->ts = ts;\n"
     "\tfevent->crtc = crtc;\n"
     "\tfevent->connector = cb_data->connector;\n"
     "#if IS_ENABLED(CONFIG_SCHED_CLASS_EXT)\n"
     "\t/* op13 M22: zero-BPF-hop DPU frame-done clock + Causal-DAG VSync pulse (opt/vendor_fix.py) */\n"
     "\tif (event & SDE_ENCODER_FRAME_EVENT_DONE) {\n"
     "\t\tu64 now_ns = ktime_get_ns();\n"
     "\t\tu64 prev_ns = READ_ONCE(chaos_soc_ctrl.vsync_last_ns);\n\n"
     "\t\tif (now_ns > prev_ns + 3000000ULL) {\n"
     "\t\t\tif (prev_ns && now_ns - prev_ns >= 4000000ULL &&\n"
     "\t\t\t    now_ns - prev_ns <= 35000000ULL)\n"
     "\t\t\t\tWRITE_ONCE(chaos_soc_ctrl.vsync_period_ns,\n"
     "\t\t\t\t\t   now_ns - prev_ns);\n"
     "\t\t\tWRITE_ONCE(chaos_soc_ctrl.vsync_last_ns, now_ns);\n"
     "\t\t\tchaos_causal_on_trigger(0, CHAOS_CAUSAL_VSYNC);\n"
     "\t\t}\n"
     "\t}\n"
     "#endif\n"
     "\tkthread_queue_work(&priv->event_thread[crtc_id].worker, &fevent->work);\n",
     "op13 M22: zero-BPF-hop DPU frame-done clock"),
    (_SDE_FENCE,
     "#include <linux/file.h>\n",
     "#include <linux/file.h>\n"
     "#if IS_ENABLED(CONFIG_SCHED_CLASS_EXT)\n"
     "#include <linux/ktime.h>\n"
     "#include <linux/chaos_soc.h>\n"
     "#include <linux/chaos_causal.h>\n"
     "#endif\n",
     "#include <linux/chaos_causal.h>"),
    (_SDE_FENCE,
     "\t_sde_fence_trigger(ctx, (fence_event == SDE_FENCE_SIGNAL_ERROR), ts);\n"
     "}\n",
     "\t_sde_fence_trigger(ctx, (fence_event == SDE_FENCE_SIGNAL_ERROR), ts);\n"
     "#if IS_ENABLED(CONFIG_SCHED_CLASS_EXT)\n"
     "\t/* op13 M22: hardware-fence retire/release zero-hop Causal-DAG trigger fallback (opt/vendor_fix.py) */\n"
     "\tif (fence_event == SDE_FENCE_SIGNAL) {\n"
     "\t\tu64 now_ns = ktime_get_ns();\n"
     "\t\tu64 prev_ns = READ_ONCE(chaos_soc_ctrl.vsync_last_ns);\n\n"
     "\t\tif (now_ns > prev_ns + 3000000ULL) {\n"
     "\t\t\tWRITE_ONCE(chaos_soc_ctrl.vsync_last_ns, now_ns);\n"
     "\t\t\tchaos_causal_on_trigger(0, CHAOS_CAUSAL_VSYNC);\n"
     "\t\t}\n"
     "\t}\n"
     "#endif\n"
     "}\n",
     "op13 M22: hardware-fence retire/release zero-hop"),
    # M24: export full tracepoint + HAVE_STATIC_CALL trampoline (__SCT__tp_func_cam_tracing_mark_write) for camera_extension.ko
    (_CAM_TRACE,
     "EXPORT_SYMBOL(__traceiter_cam_tracing_mark_write);\n\n"
     "EXPORT_SYMBOL(__tracepoint_cam_tracing_mark_write);\n",
     "/* op13 M24: export full tracepoint + static_call trampoline (opt/vendor_fix.py) */\n"
     "EXPORT_TRACEPOINT_SYMBOL(cam_tracing_mark_write);\n",
     "EXPORT_TRACEPOINT_SYMBOL(cam_tracing_mark_write)"),
    # M32-1 + M33-1: unlock GPU <-> Display DPU Hardware Fence (msm_hw_fence <-> synx-driver)
    # Live-verified on OP13 (SOCCP 97.5us handshake, >1400 live err:0 fences, zero regressions);
    # default-enabled via CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT (still overridable via msm_hw_fence.enable=0).
    _ins(_HWF_CONF, "export CONFIG_QTI_HW_FENCE=y\n", "",
         "# op13 M32/M33: enable hw_fence synx translation/interop + default-ON (opt/vendor_fix.py)\n"
         "export CONFIG_QTI_HW_FENCE_USE_SYNX=y\n"
         "export CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT=y\n",
         "CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT=y"),
    _ins(_HWF_CONF_H, "#define CONFIG_QTI_HW_FENCE 1\n", "",
         "/* op13 M32/M33: enable hw_fence synx translation/interop + default-ON (opt/vendor_fix.py) */\n"
         "#define CONFIG_QTI_HW_FENCE_USE_SYNX 1\n"
         "#define CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT 1\n",
         "CONFIG_QTI_ENABLE_HW_FENCE_DEFAULT 1"),
    _ins(_HWF_KBUILD, "msm_hw_fence-$(CONFIG_DEBUG_FS) += src/hw_fence_ioctl.o\n", "",
         "# op13 M32: build hw_fence <-> synx translation & interop objects (opt/vendor_fix.py)\n"
         "msm_hw_fence-$(CONFIG_QTI_HW_FENCE_USE_SYNX) += src/msm_hw_fence_synx_translation.o \\\n"
         "\t\tsrc/hw_fence_drv_interop.o\n",
         "msm_hw_fence_synx_translation.o"),
    # M33-1: fix upstream hung_task / +1.00 loadavg bug in hw_fence_soccp_listener (TASK_UNINTERRUPTIBLE -> TASK_IDLE)
    (_HWF_UTILS,
     "\twhile (drv_data->has_soccp) {\n"
     "\t\twait_event(drv_data->soccp_wait_queue,\n"
     "\t\t\tatomic_read(&drv_data->signaled_clients_mask) != 0);\n",
     "\twhile (drv_data->has_soccp) {\n"
     "\t\t/* op13 M33: sleep in TASK_IDLE (no hung_task dumps or +1 loadavg) (opt/vendor_fix.py) */\n"
     "\t\twait_event_idle(drv_data->soccp_wait_queue,\n"
     "\t\t\tatomic_read(&drv_data->signaled_clients_mask) != 0);\n",
     "wait_event_idle(drv_data->soccp_wait_queue"),
    _ins(_SYNX_KBUILD,
         "ifeq ($(CONFIG_ARCH_SUN), y)\n"
         "$(info within KBUILD file CONFIG_ARCH_PINEAPPLE = $(CONFIG_ARCH_SUN))\n"
         "# include $(SYNX_ROOT)/config/sun.mk\n"
         "KBUILD_CPPFLAGS += -DCONFIG_SYNX_SUN=1\n"
         "ccflags-y += -DCONFIG_SYNX_SUN=1\n",
         "endif\n",
         "# op13 M32: wire synx-driver to msm_hw_fence synx ops & interop (opt/vendor_fix.py)\n"
         "KBUILD_CPPFLAGS += -DCONFIG_QTI_HW_FENCE=1\n"
         "ccflags-y += -DCONFIG_QTI_HW_FENCE=1\n",
         "DCONFIG_QTI_HW_FENCE=1"),
]


def stmt_end(t, i):
    k, depth = t.index("(", i), 0
    while k < len(t):
        c = t[k]
        if c in "\"'":
            q, k = c, k + 1
            while t[k] != q:
                k += 2 if t[k] == "\\" else 1
        elif c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
            if depth == 0:
                break
        k += 1
    k += 1
    while t[k] in " \t":
        k += 1
    if t[k] != ";":
        sys.exit(f"vendor_fix: call at offset {i} is not a statement")
    return k + 1


def files(pattern):
    if pattern.startswith("**/"):
        tail = "/" + pattern[3:]
        paths = sorted(pathlib.Path(dp, fn) for dp, _, fns in os.walk(T) for fn in fns
                       if os.path.join(dp, fn).endswith(tail))
        paths = [p for p in paths if p.is_file() and not p.is_symlink()]
    else:
        paths = sorted(p for p in pathlib.Path(T).glob(pattern) if p.is_file() and not p.is_symlink())
    if not paths and not IF_PRESENT:
        sys.exit(f"vendor_fix: no {pattern} in {T}")
    return paths


n = 0
for pattern, old, new, done in FIXES:
    if ONLY and ONLY not in pattern:
        continue
    if any(sk in pattern for sk in SKIPS):
        continue
    for p in files(pattern):
        rel = p.relative_to(T)
        t = p.read_text(encoding="utf-8", errors="surrogateescape")
        if done in t:
            continue
        if t.count(old) != 1:
            sys.exit(f"vendor_fix: {rel}: anchor found {t.count(old)} times: {old.strip()[:70]!r}")
        p.write_text(t.replace(old, new, 1), encoding="utf-8", errors="surrogateescape")
        print(f"vendor_fix: {rel}")
        n += 1
print(f"vendor_fix: {n} fixes applied to {T}")
