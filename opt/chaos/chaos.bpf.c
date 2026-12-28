// SPDX-License-Identifier: GPL-2.0
/* chaos.bpf.c - Multi-scenario sched_ext BPF scheduler for SM8750 (Oryon 2+6). */
#include <scx/common.bpf.h>
#include <bpf/bpf_tracing.h>
#include "chaos.h"

char _license[] SEC("license") = "GPL";

#ifndef BPF_F_PRESERVE_ELEMS
#define BPF_F_PRESERVE_ELEMS	(1U << 11)
#endif

#define CHAOS_PF_KTHREAD	0x00200000U
#define CHAOS_SCHED_BATCH	3U
#define CHAOS_SCHED_IDLE	5U
#define CHAOS_DEFAULT_PRIO	120
#define CHAOS_CLOCK_MONOTONIC	1

#define CHAOS_READ_ONCE(x)	(*(volatile typeof(x) *)&(x))
#define CHAOS_WRITE_ONCE(x, v)	(*(volatile typeof(x) *)&(x) = (v))

#define CHAOS_C0_FMIN_PERF	160U	/* Exact SM8750 EM C0 556.8 MHz OPP (perf=131/836*1024) */
#define CHAOS_C1_FMIN_PERF	241U	/* Exact SM8750 EM C1 1017.6 MHz OPP (perf=241/1024*1024) */

#define UTIL_WINDOW_NS		(16000000ULL)	/* 16 ms window (~WALT responsiveness) */
#define THERM_SAMPLE_NS		(16000000ULL)	/* 16 ms thermal hw_pressure sample interval */
#define MAX_DUR_CLAMP_NS	(32000000ULL)	/* Guard against suspend/clock jumps */
#define VTIME_MAX_LAG_NS	(8000000ULL)	/* 8 ms max sleep credit & drift bound */
#define VTIME_T0_CREDIT_NS	(2500000ULL)	/* 2.5 ms priority lead for Tier 0 */
#define VTIME_T1_CREDIT_NS	(1000000ULL)	/* 1.0 ms priority lead for Tier 1 bursts */
#define SLICE_T1_NS		(3500000ULL)	/* 3.5 ms slice for Tier 1 short bursts */
#define SLICE_T3_NS		(2500000ULL)	/* 2.5 ms slice for Tier 3 background */
#define DVFS_MIN_INTERVAL_NS	(1000000ULL)	/* 1 ms upward gate (matches cpufreq_chaos) */
#define DVFS_DOWN_INTERVAL_NS	(4000000ULL)	/* 4 ms downward gate while busy (sole limiter) */
#define GAME_ACTIVE_TTL_NS	(50000000ULL)	/* 50 ms active-game sensor latch window */
#define TOUCH_BOOST_TTL_NS	(180000000ULL)	/* 180 ms touch-to-photon boost window */
#define WAKE_SYNC_STREAK_MAX	3U		/* Max consecutive sync bypasses when dhint!=0 */
#define INIT_FLUSH_NS		(5000000ULL)	/* 5 ms post-attach sweep for cpuperf=1024 */
#define EVAL_DEDUP_TTL_NS	(50000ULL)	/* 50 us select_cpu->enqueue eval_task dedup */
#define TASK_HINTS_TTL_NS	(2000000ULL)	/* 2 ms task_group uclamp/lat_sens cache */
#define VENDOR_THINT_TTL_NS	(4000000ULL)	/* 4 ms per-task vendor hint cache */
#define VENDOR_FHINT_TTL_NS	(1000000ULL)	/* 1 ms per-CPU vendor frame hint cache */

/* Weak vendor semantic sensor kfuncs (exported by Run #130+ 0026/0034 patches). */
extern u64 scx_bpf_chaos_task_hint(const struct task_struct *p) __ksym __weak;
extern u64 scx_bpf_chaos_frame_hint(u32 cluster_id) __ksym __weak;
extern void scx_bpf_chaos_soc_hint(u32 flags, u32 gpu_boost,
				   u32 ddr_pct, u32 t0_tgid) __ksym __weak;
extern void scx_bpf_chaos_gpu_ctrl(u32 min_mhz, u32 max_mhz,
				   u32 headroom_pct, u64 vsync_period_ns,
				   u64 vsync_last_ns) __ksym __weak;
extern u64 scx_bpf_chaos_causal_hint(u32 tgid) __ksym __weak;
extern u64 scx_bpf_chaos_amu_cpu(s32 cpu) __ksym __weak;

#define CHAOS_AMU_F_VALID	(1U << 0)
#define CHAOS_AMU_F_MEMWALL	(1U << 1)
#define CHAOS_AMU_F_COMPUTE	(1U << 2)
#define CHAOS_AMU_F_CLAMPED	(1U << 3)

#define CHAOS_SOC_EN_ADIOS	(1U << 0)
#define CHAOS_SOC_EN_KGSL	(1U << 1)
#define CHAOS_SOC_EN_DCVS	(1U << 2)
#define CHAOS_SOC_EN_FRAME_GATE	(1U << 3)
#define CHAOS_SOC_EN_GPU_GOV	(1U << 5)
#define CHAOS_SOC_EN_LLCC	(1U << 6)
#define CHAOS_DCVS_PACK_FLAG	(1U << 31)
#define CHAOS_DCVS_PACK_GATE	(1U << 16)
#define CHAOS_SOC_HINT_MIN_NS	(8000000ULL)

/* Per-CPU cpufreq & hardware thermal pressure symbols for Stage 3A. */
extern struct cpufreq_policy *cpufreq_cpu_data __ksym;
extern unsigned long hw_pressure __ksym;

/* Exact ColorOS bitmasks from sa_common.h & frame_group.c. */
#define CHAOS_SA_LIGHT		(1U << 0)
#define CHAOS_SA_HEAVY		(1U << 1)
#define CHAOS_SA_ANIMATOR	(1U << 2)
#define CHAOS_SA_LISTPICK	(1U << 3)
#define CHAOS_SA_SWIFT		(1U << 14)
/* Exclude noisy SA_TYPE_LIGHT / SA_TYPE_LISTPICK (tags most foreground workers) from T0 VIP
 * direct_t0 contagion; keep HEAVY/ANIMATOR/SWIFT + IM(SF/RE/CAM/AUDIO/LAUNCHER) + FBG VIPs. */
#define CHAOS_SA_CRIT_MASK	(CHAOS_SA_HEAVY | CHAOS_SA_ANIMATOR | CHAOS_SA_SWIFT)
#define CHAOS_SA_HEAVY_MASK	(CHAOS_SA_HEAVY | CHAOS_SA_ANIMATOR)

#define CHAOS_IM_SF		(1U << 1)
#define CHAOS_IM_RE		(1U << 3)
#define CHAOS_IM_CAM		(1U << 5)
#define CHAOS_IM_AUDIO		(1U << 6)
#define CHAOS_IM_LAUNCHER	(1U << 8)
#define CHAOS_IM_CRIT_MASK	(CHAOS_IM_SF | CHAOS_IM_RE | CHAOS_IM_CAM | \
				 CHAOS_IM_AUDIO | CHAOS_IM_LAUNCHER)

#define CHAOS_FBG_COMP		(1U << 3)
#define CHAOS_FBG_GAME		(1U << 4)
#define CHAOS_FBG_IME		(1U << 5)
#define CHAOS_FBG_CRIT_MASK	(CHAOS_FBG_COMP | CHAOS_FBG_GAME | CHAOS_FBG_IME)

/* frame_hint active_mask / pref_mask bits (enum FRAME_GROUP_ID: SF=2, GAME=3, IME=4). */
#define CHAOS_FBG_GRP_SF	(1U << 2)
#define CHAOS_FBG_GRP_GAME	(1U << 3)
#define CHAOS_FBG_GRP_IME	(1U << 4)
#define CHAOS_FBG_GRP_CRIT_MASK	(CHAOS_FBG_GRP_SF | CHAOS_FBG_GRP_GAME | CHAOS_FBG_GRP_IME)

/* Compile-time fallback defaults (mirrors PROFILE_AUTO). */
static const struct chaos_cfg default_cfg = {
	.profile_id        = PROFILE_AUTO,
	.headroom_pct      = 112,
	.c0_t0_floor       = 0,		/* Whisper-cool idle; surges dynamically on touch/frame */
	.c1_min_perf       = 0,
	.c1_promote_util   = 660,
	.c1_demote_util    = 480,
	.c1_promote_uclamp = 640,
	.c1_stay_ms        = 20,
	.t0_uclamp_min     = 128,
	.t1_burst_us       = 1500,
	.t3_uclamp_max     = 384,
	.t3_perf_cap       = 520,
	.slice_t0_us       = 3000,
	.slice_t2_us       = 5000,
	.slice_c1_us       = 6000,
	.crit_inherit_ms   = 4,
	.pack_util_thresh  = 240,
	.pack_enable       = 1,
	.c1_overflow_t0    = 1,
	.dvfs_deadband     = 52,
	.t3_cpuset_bg      = 1,
	.use_vendor_hints  = 1,
	.gpu_synergy       = 1,
	.pmu_synergy       = 1,
	.binder_synergy    = 1,
	.vsync_synergy     = 1,
	.lock_synergy      = 1,
};

UEI_DEFINE(uei);

/* Topology & EM constants (.rodata, patched by chaos.c before load). */
const volatile u32 topo_c0_mask      = CHAOS_C0_MASK;
const volatile u32 topo_c1_mask      = CHAOS_C1_MASK;
const volatile u32 topo_pack_mask    = CHAOS_PACK_MASK;
const volatile u32 topo_c0_cap       = CHAOS_C0_CAP;
const volatile u32 topo_c1_cap       = CHAOS_C1_CAP;
const volatile u32 topo_c0_scale     = 1255U;
const volatile u32 topo_c0_fmin_perf = CHAOS_C0_FMIN_PERF;
const volatile u32 topo_c1_fmin_perf = CHAOS_C1_FMIN_PERF;
const volatile u32 topo_c0_rep_cpu   = CHAOS_C0_START;
const volatile u32 topo_c1_rep_cpu   = CHAOS_C1_START;

/* Cacheline-isolated globals. */
static u32 online_mask __attribute__((aligned(64))) = 0xffU;
static u32 hotplug_gen = 1U;		/* Shares read-mostly line with online_mask */

static u64 vtime_c0 __attribute__((aligned(64)));
static u64 vtime_c1 __attribute__((aligned(64)));
static u32 rt_busy_mask __attribute__((aligned(64)));		/* CPUs preempted by RT/DL/STOP */
static u32 cpu_t3_mask __attribute__((aligned(64)));		/* CPUs currently running Tier 3 */
static u32 cpu_busy_mask __attribute__((aligned(64)));		/* CPUs currently executing scx task */
static u32 cpu_nohz_inf_mask __attribute__((aligned(64)));	/* M17: C1 CPUs running SCX_SLICE_INF */
static u32 cpu_flush_mask __attribute__((aligned(64)));		/* Initial/hotplug cpuperf(0) mask */
static u64 init_flush_ts;					/* Shares cold init line */
static u32 dsq_hint_mask __attribute__((aligned(64)));		/* Dekker-safe non-empty DSQ bitmask */
static u64 dsq_enq_ts[8] __attribute__((aligned(64)));		/* Last enqueue ts per DSQ (direct_dispatch grace) */
static u64 game_active_until_ts __attribute__((aligned(64)));	/* Active FRAME_GROUP_GAME window */
static u64 c0_last_down_ts __attribute__((aligned(64)));	/* C0 cluster-wide busy drop gate */
static u64 c1_last_down_ts __attribute__((aligned(64)));	/* C1 cluster-wide busy drop gate */
static u32 c0_eff_cap __attribute__((aligned(64))) = CHAOS_C0_CAP;
static u32 c1_eff_cap = CHAOS_C1_CAP;
static u64 therm_sample_ts;
static struct chaos_gpu_state g_gpu __attribute__((aligned(64)));
static struct chaos_pmu_state g_pmu __attribute__((aligned(64)));
static struct chaos_binder_state g_binder __attribute__((aligned(64)));

#define BINDER_META_SYNC_T0	1U
#define BINDER_META_ASYNC_BG	2U
#define BINDER_META_WANT_C1	4U
#define BINDER_CHAIN_MAX_HOP	3U
#define BINDER_TTL_NS		50000000ULL

struct binder_txn_meta {
	u64 ts_ns;
	u16 uclamp_min;
	u8  hop;
	u8  flags;
	u32 pad;
};

struct task_ctx {
	u64 vtime;			/* Per-task virtual time */
	u64 last_run_ts;		/* Timestamp when task started running */
	u64 last_stop_ts;		/* Timestamp when task stopped */
	u64 win_start_ns;		/* 16 ms cumulative busy window start (Track A) */
	u64 win_busy_ns;		/* Accumulated runtime in current 16 ms window */
	u64 run_avg_ns;			/* EWMA single execution burst */
	u64 c1_enter_ts;		/* Anti-ping-pong timestamp for Prime stay */
	u64 inherit_until_ts;		/* Deadline of 1-hop inherited Tier 0 boost */
	u64 enq_ts;			/* Wakeup/enqueue timestamp for latency histogram */
	u64 vendor_thint;		/* Cached scx_bpf_chaos_task_hint(p) */
	u64 vendor_thint_ts;		/* Timestamp of last vendor task hint read */
	u64 hints_ts;			/* Timestamp of last tg uclamp/lat_sens read */
	u64 eval_ts;			/* Timestamp of last eval_task() */
	u32 util_ewma;			/* System-normalized task util (0..1024) */
	u32 cpumask_gen;		/* Matches hotplug_gen when allowed_mask is valid */
	u16 uclamp_min;			/* Cached effective uclamp_min (0..1024) */
	u16 uclamp_max;			/* Cached effective uclamp_max (0..1024) */
	u16 tg_uclamp_min;		/* Cached task_group uclamp_min (0..1024) */
	u16 tg_uclamp_max;		/* Cached task_group uclamp_max (0..1024) */
	u8  allowed_mask;		/* Cached 8-bit allowed & online CPU bitmask */
	u8  last_cluster;		/* 0 = C0, 1 = C1 */
	u8  tier;			/* Last evaluated enum chaos_tier */
	u8  t0_direct;			/* 1 = direct user Tier 0 (grants 1-hop / preempt) */
	u8  vendor_hot;			/* Cached: ColorOS UX/IM/FBG critical task */
	u8  lat_sens;			/* Cached: task_group latency_sensitive flag */
	u8  last_want_c1;		/* Cached want_c1 from last eval_task() */
	u8  vendor_heavy;		/* Cached: ColorOS heavy/animator/game thread */
	u64 gpu_submit_ts;
	u64 gpu_wait_start_ts;
	u64 gpu_fence_wake_ts;
	u32 gpu_wait_ewma_us;
	u64 pmu_ts;
	u16 ipc_ewma_x100;
	u8  mem_stall_pct;
	u8  pmu_samples;
	u16 l2_mpki_ewma;
	u8  l2_bully;
	u8  pmu_pad;
	u64 binder_until_ts;
	u16 binder_uclamp;
	u8  binder_hop;
	u8  binder_flags;
};

struct cpu_ctx {
	u64 last_perf_ts;		/* Last scx_bpf_cpuperf_set() timestamp */
	u64 last_idle_ts;		/* Timestamp CPU entered idle */
	u64 win_start_ns;		/* Current 16 ms aggregation window start */
	u64 last_busy_ts;		/* Last timestamp CPU began/accounted busy time */
	u64 busy_ns;			/* Accumulated busy ns in current window */
	u64 fhint_any;			/* Cached scx_bpf_chaos_frame_hint(U32_MAX) */
	u64 fhint_any_ts;		/* Timestamp of last fhint_any read */
	u64 fhint_c1;			/* Cached scx_bpf_chaos_frame_hint(1) */
	u64 fhint_c1_ts;		/* Timestamp of last fhint_c1 read */
	u32 util_ewma;			/* Per-CPU aggregated util (0..1024, sys scale) */
	u32 last_perf;			/* Last scx_bpf_cpuperf_set() target */
	u32 disp_seq;			/* Anti-starvation fair-drain dispatch counter */
	u8  is_busy;
	u8  cur_tier;			/* Cached local tier (0=other/idle, 1=T3) */
	u8  sync_streak;		/* Consecutive SCX_WAKE_SYNC bypasses since dispatch */
	u8  snap_busy;			/* Last exported cpu_snap is_busy state */
	u32 pmu_owner_pid;
	u64 pmu_start_ts;
	u64 pmu_last_ts;
	u64 pmu_base_cyc;
	u64 pmu_base_inst;
	u64 pmu_base_stall;
	u64 pmu_base_l2r;
	u8  pmu_has_l2r;
	u8  pmu_pad2[7];
	u64 last_soc_ts;
	u64 busy_total_ns;
	u64 snap_ts;
	u16 last_ipc_x100;
	u8  last_mem_pct;
	u8  last_tier_snap;
	u32 amu_last_seq;
} __attribute__((aligned(64)));

/* 64B cacheline-isolated per-CPU contexts in .bss (zero map lookup). */
static struct cpu_ctx cpu_ctxs[CHAOS_NR_CPUS] __attribute__((aligned(64)));

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(struct chaos_cfg));
	__uint(max_entries, 1);
} cfg SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_TASK_STORAGE);
	__uint(map_flags, BPF_F_NO_PREALLOC);
	__type(key, int);
	__type(value, struct task_ctx);
} task_stor SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_PERCPU_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(struct chaos_stats));
	__uint(max_entries, 1);
} stats SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(struct chaos_gpu_state));
	__uint(max_entries, 1);
} gpu_state SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(struct chaos_vsync_state));
	__uint(max_entries, 1);
} vsync_state SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(struct chaos_touch_state));
	__uint(max_entries, 1);
} touch_state SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(struct chaos_lock_state));
	__uint(max_entries, 1);
} lock_state SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(struct chaos_mpc_lut));
	__uint(max_entries, 1);
} mpc_lut SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(struct chaos_cpu_snap));
	__uint(max_entries, CHAOS_NR_CPUS);
} cpu_snap SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(key_size, sizeof(s32));
	__uint(value_size, sizeof(u64));
	__uint(max_entries, 512);
} lock_boost_tid SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(key_size, sizeof(u64));
	__uint(value_size, sizeof(s32));
	__uint(max_entries, 512);
} lock_contended_owner SEC(".maps");

struct futex_key_id {
	u64 mm_addr;
	u64 uaddr;
};

struct futex_lock_meta {
	u64 t0_wait_ns;
	s32 last_owner_pid;
	s32 waiter_pid;
};

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(key_size, sizeof(struct futex_key_id));
	__uint(value_size, sizeof(struct futex_lock_meta));
	__uint(max_entries, 1024);
} futex_hot SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_PERF_EVENT_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(u32));
	__uint(max_entries, CHAOS_NR_CPUS);
	__uint(map_flags, BPF_F_PRESERVE_ELEMS);
} pmu_cyc SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_PERF_EVENT_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(u32));
	__uint(max_entries, CHAOS_NR_CPUS);
	__uint(map_flags, BPF_F_PRESERVE_ELEMS);
} pmu_inst SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_PERF_EVENT_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(u32));
	__uint(max_entries, CHAOS_NR_CPUS);
	__uint(map_flags, BPF_F_PRESERVE_ELEMS);
} pmu_stall SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_PERF_EVENT_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(u32));
	__uint(max_entries, CHAOS_NR_CPUS);
	__uint(map_flags, BPF_F_PRESERVE_ELEMS);
} pmu_l2r SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(struct chaos_pmu_state));
	__uint(max_entries, 1);
} pmu_state SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(key_size, sizeof(u32));
	__uint(value_size, sizeof(struct chaos_binder_state));
	__uint(max_entries, 1);
} binder_state SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(key_size, sizeof(s32));
	__uint(value_size, sizeof(struct binder_txn_meta));
	__uint(max_entries, 2048);
} binder_txns SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(key_size, sizeof(s32));
	__uint(value_size, sizeof(struct binder_txn_meta));
	__uint(max_entries, 1024);
} binder_pending_tid SEC(".maps");

struct tp_sched_switch {
	u64 pad0;
	char prev_comm[16];
	s32 prev_pid;
	s32 prev_prio;
	s64 prev_state;
	char next_comm[16];
	s32 next_pid;
	s32 next_prio;
};

static __always_inline bool read_local_pmu(u64 *cyc, u64 *inst, u64 *stall,
					   u64 *l2r, bool *has_l2r)
{
	struct bpf_perf_event_value v = {};

	if (bpf_perf_event_read_value(&pmu_cyc, BPF_F_CURRENT_CPU, &v, sizeof(v)) < 0 ||
	    v.running == 0)
		return false;
	*cyc = v.counter;
	if (bpf_perf_event_read_value(&pmu_inst, BPF_F_CURRENT_CPU, &v, sizeof(v)) < 0 ||
	    v.running == 0)
		return false;
	*inst = v.counter;
	if (bpf_perf_event_read_value(&pmu_stall, BPF_F_CURRENT_CPU, &v, sizeof(v)) < 0 ||
	    v.running == 0)
		return false;
	*stall = v.counter;
	if (bpf_perf_event_read_value(&pmu_l2r, BPF_F_CURRENT_CPU, &v, sizeof(v)) == 0 &&
	    v.running != 0) {
		*l2r = v.counter;
		*has_l2r = true;
	} else {
		*l2r = 0;
		*has_l2r = false;
	}
	return true;
}

static __always_inline void sync_pmu_map(void)
{
	u32 zero = 0;
	struct chaos_pmu_state *m = bpf_map_lookup_elem(&pmu_state, &zero);

	if (m)
		*m = g_pmu;
}

/* M28: Zero-trap 1ms ARMv8.7 AMU per-task/global sampling (replaces 4x PMUv3 perf_event reads). */
static __always_inline void sample_native_amu_task(s32 cpu,
						   struct cpu_ctx *cctx,
						   struct task_ctx *tctx,
						   u64 now, bool attr_task)
{
	u64 raw, n;
	u32 flags, seq, ipc, mpct;

	if (!bpf_ksym_exists(scx_bpf_chaos_amu_cpu))
		return;
	raw = scx_bpf_chaos_amu_cpu(cpu);
	flags = (u32)((raw >> 32) & 0xffU);
	if (!(flags & CHAOS_AMU_F_VALID))
		return;
	seq = (u32)(raw >> 40);
	if (seq == cctx->amu_last_seq)
		return;
	cctx->amu_last_seq = seq;

	mpct = (u32)(raw & 0xffU);
	ipc = (u32)((raw >> 8) & 0x3ffU);
	if (ipc > 800U)
		ipc = 800U;
	if (mpct > 100U)
		mpct = 100U;

	if (tctx && attr_task) {
		if (tctx->pmu_samples == 0) {
			tctx->ipc_ewma_x100 = (u16)ipc;
			tctx->mem_stall_pct = (u8)mpct;
		} else {
			tctx->ipc_ewma_x100 = (u16)(((u32)tctx->ipc_ewma_x100 * 3U + ipc) >> 2);
			tctx->mem_stall_pct = (u8)(((u32)tctx->mem_stall_pct * 3U + mpct) >> 2);
		}
		tctx->l2_bully = (mpct >= 45U && ipc <= 90U) ? 1 : 0;
		if (tctx->pmu_samples < 255)
			tctx->pmu_samples++;
		tctx->pmu_ts = now;
	}

	n = ++g_pmu.samples;
	g_pmu.last_ipc_x100 = ipc;
	g_pmu.last_mem_pct = mpct;
	if (n == 1) {
		g_pmu.avg_ipc_x100 = ipc;
		g_pmu.avg_mem_pct = mpct;
	} else {
		g_pmu.avg_ipc_x100 = (g_pmu.avg_ipc_x100 * 7U + ipc) >> 3;
		g_pmu.avg_mem_pct = (g_pmu.avg_mem_pct * 7U + mpct) >> 3;
	}
	if (flags & CHAOS_AMU_F_MEMWALL)
		g_pmu.memwall_hits++;
	else if (flags & CHAOS_AMU_F_COMPUTE)
		g_pmu.compute_hits++;
	if (mpct >= 45U && ipc <= 90U)
		g_pmu.l2_bully_hits++;
	if (n <= 4 || (n & 15ULL) == 0)
		sync_pmu_map();
}

static __always_inline bool task_is_pmu_memwall(const struct task_ctx *tctx, u64 now)
{
	if (!tctx || tctx->pmu_samples < 3 || !tctx->pmu_ts ||
	    now <= tctx->pmu_ts || (now - tctx->pmu_ts) >= 200000000ULL)
		return false;
	return tctx->mem_stall_pct >= 32 && tctx->ipc_ewma_x100 <= 115;
}

static __always_inline bool task_is_pmu_compute(const struct task_ctx *tctx, u64 now)
{
	if (!tctx || tctx->pmu_samples < 3 || !tctx->pmu_ts ||
	    now <= tctx->pmu_ts || (now - tctx->pmu_ts) >= 200000000ULL)
		return false;
	return tctx->ipc_ewma_x100 >= 220 && tctx->mem_stall_pct <= 20;
}

static __always_inline bool task_is_cache_bully(const struct task_ctx *tctx, u64 now)
{
	if (!tctx || tctx->pmu_samples < 3 || !tctx->pmu_ts ||
	    now <= tctx->pmu_ts || (now - tctx->pmu_ts) >= 200000000ULL)
		return false;
	return tctx->l2_mpki_ewma >= 12U;
}

SEC("tp/sched/sched_switch")
int tp_pmu_sched_switch(struct tp_sched_switch *ctx)
{
	s32 cpu = (s32)bpf_get_smp_processor_id();
	struct cpu_ctx *cctx;
	u64 now = bpf_ktime_get_ns();
	u64 cyc = 0, inst = 0, stall = 0, l2r = 0;
	bool has_l2r = false;

	if (cpu < 0 || cpu >= CHAOS_NR_CPUS)
		return 0;
	cctx = &cpu_ctxs[cpu];

	if (ctx->prev_pid > 0 && (u32)ctx->prev_pid == cctx->pmu_owner_pid) {
		cctx->pmu_owner_pid = 0;
		if (cctx->pmu_start_ts && now > cctx->pmu_start_ts &&
		    (now - cctx->pmu_start_ts) >= 500000ULL &&
		    read_local_pmu(&cyc, &inst, &stall, &l2r, &has_l2r) &&
		    cyc > cctx->pmu_base_cyc &&
		    inst >= cctx->pmu_base_inst &&
		    stall >= cctx->pmu_base_stall) {
			u64 d_cyc = cyc - cctx->pmu_base_cyc;

			if (d_cyc >= 200000ULL) {
				u64 d_inst = inst - cctx->pmu_base_inst;
				u32 ipc = (u32)((d_inst * 100ULL) / d_cyc);
				u32 mpct = (u32)(((stall - cctx->pmu_base_stall) * 100ULL) / d_cyc);
				u32 l2_mpki = 0;
				bool valid_l2 = cctx->pmu_has_l2r && has_l2r &&
						l2r >= cctx->pmu_base_l2r &&
						d_inst >= 100000ULL;
				struct task_struct *cur = bpf_get_current_task_btf();
				struct task_ctx *tctx = cur ? bpf_task_storage_get(&task_stor, cur, NULL, 0) : NULL;
				u64 n;

				if (ipc > 800U)
					ipc = 800U;
				if (mpct > 100U)
					mpct = 100U;
				if (valid_l2) {
					l2_mpki = (u32)(((l2r - cctx->pmu_base_l2r) * 1000ULL) / d_inst);
					if (l2_mpki > 500U)
						l2_mpki = 500U;
				}
				if (tctx) {
					if (tctx->pmu_samples == 0) {
						tctx->ipc_ewma_x100 = (u16)ipc;
						tctx->mem_stall_pct = (u8)mpct;
						if (valid_l2)
							tctx->l2_mpki_ewma = (u16)l2_mpki;
					} else {
						tctx->ipc_ewma_x100 = (u16)(((u32)tctx->ipc_ewma_x100 * 3U + ipc) >> 2);
						tctx->mem_stall_pct = (u8)(((u32)tctx->mem_stall_pct * 3U + mpct) >> 2);
						if (valid_l2)
							tctx->l2_mpki_ewma = (u16)(((u32)tctx->l2_mpki_ewma * 3U + l2_mpki) >> 2);
					}
					if (valid_l2)
						tctx->l2_bully = tctx->l2_mpki_ewma >= 12U ? 1 : 0;
					if (tctx->pmu_samples < 255)
						tctx->pmu_samples++;
					tctx->pmu_ts = now;
				}
				n = ++g_pmu.samples;
				g_pmu.last_ipc_x100 = ipc;
				g_pmu.last_mem_pct = mpct;
				if (n == 1) {
					g_pmu.avg_ipc_x100 = ipc;
					g_pmu.avg_mem_pct = mpct;
				} else {
					g_pmu.avg_ipc_x100 = (g_pmu.avg_ipc_x100 * 7U + ipc) >> 3;
					g_pmu.avg_mem_pct = (g_pmu.avg_mem_pct * 7U + mpct) >> 3;
				}
				if (valid_l2) {
					g_pmu.last_l2_mpki = l2_mpki;
					g_pmu.avg_l2_mpki = g_pmu.avg_l2_mpki
						? ((g_pmu.avg_l2_mpki * 7U + l2_mpki) >> 3)
						: l2_mpki;
					if (l2_mpki >= 12U)
						g_pmu.l2_bully_hits++;
				}
				if (mpct >= 32U && ipc <= 115U)
					g_pmu.memwall_hits++;
				else if (ipc >= 220U && mpct <= 20U)
					g_pmu.compute_hits++;
				if (n <= 4 || (n & 15ULL) == 0)
					sync_pmu_map();
				cctx->pmu_last_ts = now;
			}
		}
	}

	if (ctx->next_pid > 0 && cctx->pmu_owner_pid == 0 &&
	    (!cctx->pmu_last_ts || (now > cctx->pmu_last_ts &&
				    (now - cctx->pmu_last_ts) >= 2000000ULL))) {
		if (read_local_pmu(&cyc, &inst, &stall, &l2r, &has_l2r)) {
			cctx->pmu_base_cyc = cyc;
			cctx->pmu_base_inst = inst;
			cctx->pmu_base_stall = stall;
			cctx->pmu_base_l2r = l2r;
			cctx->pmu_has_l2r = has_l2r ? 1 : 0;
			cctx->pmu_start_ts = now;
			cctx->pmu_owner_pid = (u32)ctx->next_pid;
		}
	}
	return 0;
}

struct tp_kgsl_gpubusy {
	u64 pad0;
	u32 pad1;
	u32 busy;
	u32 elapsed;
};

struct tp_kgsl_pwrlevel {
	u64 pad0;
	u32 pad1;
	u32 pwrlevel;
	u32 freq;
};

struct tp_adreno_cmdbatch_queued {
	u64 pad0;
	u32 id;
	u32 timestamp;
	u32 queued;
	u32 flags;
	u32 prio;
};

struct tp_kgsl_waittimestamp_entry {
	u64 pad0;
	u32 pad1;
	u32 context_id;
	u32 curr_ts;
	u32 wait_ts;
};

struct tp_kgsl_waittimestamp_exit {
	u64 pad0;
	u32 pad1;
	u32 curr_ts;
	s32 result;
};

struct tp_kgsl_thermal_constraint {
	u64 pad0;
	s32 max_freq;
};

/* /sys/kernel/tracing/events/drm/drm_vblank_event/format:
 *   common: 8B, s32 crtc @8, u32 seq @12, s64 time @16, u8 high_prec @24
 */
struct tp_drm_vblank_event {
	u64 pad0;
	s32 crtc;
	u32 seq;
	s64 time;
	u8  high_prec;
};

static struct chaos_vsync_state g_vsync;

static __always_inline bool vsync_deadline_urgent(u64 now)
{
	u64 lv = CHAOS_READ_ONCE(g_vsync.last_vsync_ns);
	u32 pns = CHAOS_READ_ONCE(g_vsync.period_ns);
	u64 elapsed;
	u32 thresh;

	if (!lv || pns < 5000000U || pns > 25000000U || now <= lv)
		return false;
	elapsed = now - lv;
	if (elapsed >= (u64)pns)
		return false;
	/* 68.75% of live hardware frame budget (branchless bit shifts). */
	thresh = (pns >> 1) + (pns >> 3) + (pns >> 4);
	return elapsed >= (u64)thresh;
}

SEC("tp/drm/drm_vblank_event")
int tp_drm_vblank_prog(struct tp_drm_vblank_event *ctx)
{
	u64 now = bpf_ktime_get_ns();
	u64 prev = g_vsync.last_vsync_ns;
	u32 zero = 0;
	struct chaos_vsync_state *m;

	if (ctx->crtc != 0)
		return 0;

	if (prev && now > prev) {
		u64 delta = now - prev;

		if (delta >= 5000000ULL && delta <= 25000000ULL) {
			u32 p = g_vsync.period_ns;

			p = p ? ((p * 3U + (u32)delta) >> 2) : (u32)delta;
			g_vsync.period_ns = p;
			g_vsync.hz = (u32)((1000000000ULL + (u64)(p >> 1)) / (u64)p);
		}
	}
	g_vsync.last_vsync_ns = now;
	g_vsync.pulses++;
	g_vsync.crtc = (u32)ctx->crtc;

	m = bpf_map_lookup_elem(&vsync_state, &zero);
	if (m)
		*m = g_vsync;
	return 0;
}

/* ---- v11.0 Touch-to-Photon Zero-Lag Pulse Latch (kprobe, 0 Hz when idle) ---- */

static struct chaos_touch_state g_touch __attribute__((aligned(64)));

static __always_inline u32 is_touch_active(u64 now)
{
	u64 until = CHAOS_READ_ONCE(g_touch.touch_until_ns);

	return (u32)((now - until) >> 63) & (u32)(((until - 1ULL) >> 63) ^ 1ULL);
}

SEC("kprobe/chaos_causal_on_trigger")
int kp_touch_trigger_prog(struct pt_regs *ctx)
{
	u32 kind = (u32)PT_REGS_PARM2(ctx);
	u64 now;
	u32 zero = 0;
	struct chaos_touch_state *m;

	if (kind != 1U) /* CHAOS_CAUSAL_TOUCH */
		return 0;

	now = bpf_ktime_get_ns();
	CHAOS_WRITE_ONCE(g_touch.last_touch_ns, now);
	CHAOS_WRITE_ONCE(g_touch.touch_until_ns, now + TOUCH_BOOST_TTL_NS);
	CHAOS_WRITE_ONCE(g_touch.pulses, CHAOS_READ_ONCE(g_touch.pulses) + 1ULL);

	m = bpf_map_lookup_elem(&touch_state, &zero);
	if (m)
		*m = g_touch;
	return 0;
}

/* ---- Battlefield 2: Lock-Chain Penetration (Mini Proxy Execution) ---- */

#define LCB_F_SPIN	(1U << 0)
#define LCB_F_READ	(1U << 1)
#define LCB_F_WRITE	(1U << 2)
#define LCB_F_RT	(1U << 3)
#define LCB_F_PERCPU	(1U << 4)
#define LCB_F_MUTEX	(1U << 5)

#define LOCK_KBOOST_TTL_NS	(12000000ULL)	/* 12 ms cap on kernel mutex/rwsem boost */
#define LOCK_FBOOST_TTL_NS	(8000000ULL)	/* 8 ms cap on userspace futex boost */
#define FUTEX_HOT_WIN_NS	(50000000ULL)	/* 50 ms window to learn futex waker/owner */

struct tp_lock_contention_begin {
	u64 pad0;
	u64 lock_addr;
	u32 flags;
};

struct tp_lock_contention_end {
	u64 pad0;
	u64 lock_addr;
	s32 ret;
};

static struct chaos_lock_state g_lock;
static u64 g_lock_sync_cnt;

static __always_inline void maybe_sync_lock_map(void)
{
	if ((g_lock_sync_cnt++ & 15ULL) == 0) {
		u32 zero = 0;
		struct chaos_lock_state *m = bpf_map_lookup_elem(&lock_state, &zero);

		if (m)
			*m = g_lock;
	}
}

static __always_inline bool cur_is_lock_vip(struct task_struct *cur)
{
	struct task_ctx *tctx;

	if (!cur || (cur->flags & CHAOS_PF_KTHREAD))
		return false;
	tctx = bpf_task_storage_get(&task_stor, cur, NULL, 0);
	if (!tctx)
		return false;
	/* Restrict lock-chain penetration to genuine direct VIPs (prevents T0 contagion storm). */
	return tctx->t0_direct != 0 || tctx->vendor_hot != 0 ||
	       tctx->vendor_heavy != 0 || tctx->uclamp_min >= 128U;
}

SEC("tp/lock/contention_begin")
int tp_lock_contention_begin_prog(struct tp_lock_contention_begin *ctx)
{
	u32 flags = ctx->flags;
	u64 laddr = ctx->lock_addr;
	struct task_struct *cur;
	u64 raw_owner = 0, owner_addr;
	s32 owner_pid = 0, cur_pid;
	u64 now, until;

	if (!laddr || (flags & (LCB_F_SPIN | LCB_F_PERCPU | LCB_F_RT)))
		return 0;

	cur = bpf_get_current_task_btf();
	if (!cur_is_lock_vip(cur))
		return 0;

	if (flags & LCB_F_MUTEX) {
		struct mutex *m = (struct mutex *)laddr;

		if (bpf_probe_read_kernel(&raw_owner, sizeof(raw_owner), &m->owner.counter) != 0)
			return 0;
	} else if (flags & (LCB_F_READ | LCB_F_WRITE)) {
		struct rw_semaphore *rw = (struct rw_semaphore *)laddr;

		if (bpf_probe_read_kernel(&raw_owner, sizeof(raw_owner), &rw->owner.counter) != 0)
			return 0;
	} else {
		return 0;
	}

	owner_addr = raw_owner & ~0x7ULL;
	if (owner_addr < 0xffff000000000000ULL)
		return 0;

	if (bpf_probe_read_kernel(&owner_pid, sizeof(owner_pid),
				  &((struct task_struct *)owner_addr)->pid) != 0)
		return 0;

	cur_pid = (s32)(bpf_get_current_pid_tgid() & 0xffffffffULL);
	if (owner_pid <= 0 || owner_pid == cur_pid)
		return 0;

	now = bpf_ktime_get_ns();
	/* LSB=1 marks exact kernel mutex/rwsem holder (grants C1 Prime escalation). */
	until = (now + LOCK_KBOOST_TTL_NS) | 1ULL;
	bpf_map_update_elem(&lock_boost_tid, &owner_pid, &until, BPF_ANY);
	bpf_map_update_elem(&lock_contended_owner, &laddr, &owner_pid, BPF_ANY);
	g_lock.kernel_boosts++;
	maybe_sync_lock_map();
	return 0;
}

SEC("tp/lock/contention_end")
int tp_lock_contention_end_prog(struct tp_lock_contention_end *ctx)
{
	u64 laddr = ctx->lock_addr;
	s32 *owner_pid;

	if (!laddr || ctx->ret != 0)
		return 0;
	owner_pid = bpf_map_lookup_elem(&lock_contended_owner, &laddr);
	if (!owner_pid)
		return 0;
	bpf_map_delete_elem(&lock_boost_tid, owner_pid);
	bpf_map_delete_elem(&lock_contended_owner, &laddr);
	g_lock.lock_clears++;
	maybe_sync_lock_map();
	return 0;
}

/*
 * Zero-trap, zero-copy raw tracepoint on sys_enter filtered to __NR_futex (98):
 * avoids perf_trace_buf_alloc() + 64B event copy across all non-futex syscalls,
 * immune to Full-LTO inlining and ARM64 CFI/PAC kprobe traps.
 * TP_PROTO(struct pt_regs *regs, long id) -> args[0]=regs, args[1]=id.
 */
SEC("raw_tp/sys_enter")
int tp_sys_enter_futex_prog(struct bpf_raw_tracepoint_args *ctx)
{
	struct pt_regs *regs;
	u64 fargs[2];
	u64 uaddr, op;
	u32 cmd;
	struct task_struct *cur;
	struct futex_key_id key;
	struct futex_lock_meta *meta;
	u64 now;
	s32 cur_pid;

	if ((long)ctx->args[1] != 98L)
		return 0;
	regs = (struct pt_regs *)ctx->args[0];
	if (!regs)
		return 0;
	if (bpf_core_read(fargs, sizeof(fargs), &regs->user_regs.regs[0]) < 0)
		return 0;
	uaddr = fargs[0];
	if (!uaddr)
		return 0;
	op = fargs[1];

	cmd = (u32)(op & 0x7fULL);
	if (cmd == 0U || cmd == 6U || cmd == 9U || cmd == 11U) {
		/* FUTEX_WAIT / FUTEX_LOCK_PI / FUTEX_WAIT_BITSET / FUTEX_WAIT_REQUEUE_PI */
		cur = bpf_get_current_task_btf();
		if (!cur_is_lock_vip(cur) || !cur->mm)
			return 0;

		now = bpf_ktime_get_ns();
		cur_pid = (s32)(bpf_get_current_pid_tgid() & 0xffffffffULL);
		key.mm_addr = (u64)cur->mm;
		key.uaddr = uaddr;

		meta = bpf_map_lookup_elem(&futex_hot, &key);
		if (meta) {
			s32 owner = meta->last_owner_pid;

			meta->t0_wait_ns = now;
			meta->waiter_pid = cur_pid;
			if (owner > 0 && owner != cur_pid) {
				u64 *cur_u = bpf_map_lookup_elem(&lock_boost_tid, &owner);

				/* Rate-limit LRU hash writes on high-frequency condvars (4ms hysteresis). */
				if (!cur_u || *cur_u <= now + (LOCK_FBOOST_TTL_NS >> 1)) {
					/* LSB=0 marks userspace futex holder (T0 + BG-jail break). */
					u64 until = (now + LOCK_FBOOST_TTL_NS) & ~1ULL;

					bpf_map_update_elem(&lock_boost_tid, &owner, &until, BPF_ANY);
					g_lock.futex_boosts++;
					maybe_sync_lock_map();
				}
			}
		} else {
			struct futex_lock_meta init = {
				.t0_wait_ns = now,
				.last_owner_pid = 0,
				.waiter_pid = cur_pid,
			};
			bpf_map_update_elem(&futex_hot, &key, &init, BPF_ANY);
		}
	} else if (cmd == 1U || cmd == 7U || cmd == 10U || cmd == 12U) {
		/* FUTEX_WAKE / FUTEX_UNLOCK_PI / FUTEX_WAKE_BITSET / FUTEX_CMP_REQUEUE_PI */
		cur = bpf_get_current_task_btf();
		if (!cur || !cur->mm)
			return 0;

		key.mm_addr = (u64)cur->mm;
		key.uaddr = uaddr;
		meta = bpf_map_lookup_elem(&futex_hot, &key);
		if (!meta)
			return 0;

		now = bpf_ktime_get_ns();
		if (now >= meta->t0_wait_ns && (now - meta->t0_wait_ns) < FUTEX_HOT_WIN_NS) {
			cur_pid = (s32)(bpf_get_current_pid_tgid() & 0xffffffffULL);
			meta->last_owner_pid = cur_pid;
			bpf_map_delete_elem(&lock_boost_tid, &cur_pid);
			g_lock.futex_handoffs++;
			maybe_sync_lock_map();
		}
	}
	return 0;
}

static __always_inline void sync_gpu_map(void)
{
	u32 zero = 0;
	struct chaos_gpu_state *m = bpf_map_lookup_elem(&gpu_state, &zero);

	if (m)
		*m = g_gpu;
}

static __always_inline bool task_is_gpu_bound(const struct task_ctx *tctx, u64 now)
{
	u64 lbt = CHAOS_READ_ONCE(g_gpu.last_busy_ts);
	u32 gutil = CHAOS_READ_ONCE(g_gpu.util_ewma);
	u32 freq = CHAOS_READ_ONCE(g_gpu.freq_mhz);
	u32 tcap = CHAOS_READ_ONCE(g_gpu.therm_max_mhz);
	bool fresh_submit;

	/* KGSL devfreq polls at ~1 Hz under steady high-clock load; match sensors.rs 1.35s window. */
	if (!tctx || !lbt || now <= lbt || (now - lbt) >= 1350000000ULL)
		return false;
	if (gutil < 680U || (freq < 420U && tcap == 0))
		return false;
	fresh_submit = tctx->gpu_submit_ts && now > tctx->gpu_submit_ts &&
		       (now - tctx->gpu_submit_ts) < 60000000ULL;
	if (tctx->gpu_wait_ewma_us < 1500U && !fresh_submit)
		return false;
	return true;
}

SEC("tp/kgsl/kgsl_gpubusy")
int tp_kgsl_gpubusy_prog(struct tp_kgsl_gpubusy *ctx)
{
	u64 now = bpf_ktime_get_ns();
	u32 busy = ctx->busy;
	u32 elapsed = ctx->elapsed;
	u32 pct = 0, util;

	if (elapsed > 0) {
		pct = (u32)(((u64)busy * 100ULL) / (u64)elapsed);
		if (pct > 100U)
			pct = 100U;
	}
	util = (pct * 1024U) / 100U;
	g_gpu.busy_pct = pct;
	g_gpu.util_ewma = (g_gpu.util_ewma * 3U + util) >> 2;
	g_gpu.last_busy_ts = now;
	g_gpu.busy_samples++;
	sync_gpu_map();
	return 0;
}

SEC("tp/kgsl/kgsl_pwrlevel")
int tp_kgsl_pwrlevel_prog(struct tp_kgsl_pwrlevel *ctx)
{
	g_gpu.pwrlevel = ctx->pwrlevel;
	g_gpu.freq_mhz = ctx->freq / 1000000U;
	sync_gpu_map();
	return 0;
}

SEC("tp/kgsl/adreno_cmdbatch_queued")
int tp_kgsl_issueibcmds_prog(struct tp_adreno_cmdbatch_queued *ctx)
{
	u64 now = bpf_ktime_get_ns();
	struct task_struct *cur = bpf_get_current_task_btf();
	struct task_ctx *tctx = cur ? bpf_task_storage_get(&task_stor, cur, NULL, 0) : NULL;

	g_gpu.last_submit_ts = now;
	g_gpu.submit_cnt++;
	if (tctx) {
		if (tctx->gpu_wait_ewma_us && tctx->gpu_fence_wake_ts &&
		    now > tctx->gpu_fence_wake_ts &&
		    (now - tctx->gpu_fence_wake_ts) > 50000000ULL)
			tctx->gpu_wait_ewma_us >>= 3;
		tctx->gpu_submit_ts = now;
	}
	return 0;
}

SEC("tp/kgsl/kgsl_waittimestamp_entry")
int tp_kgsl_waittimestamp_entry_prog(struct tp_kgsl_waittimestamp_entry *ctx)
{
	u64 now = bpf_ktime_get_ns();
	struct task_struct *cur = bpf_get_current_task_btf();
	struct task_ctx *tctx = cur ? bpf_task_storage_get(&task_stor, cur, NULL, 0) : NULL;

	if (tctx && !tctx->gpu_wait_start_ts) {
		u32 prev = __sync_fetch_and_add(&g_gpu.active_waiters, 1);

		tctx->gpu_wait_start_ts = now;
		if (prev == 0)
			sync_gpu_map();
	}
	return 0;
}

SEC("tp/kgsl/kgsl_waittimestamp_exit")
int tp_kgsl_waittimestamp_exit_prog(struct tp_kgsl_waittimestamp_exit *ctx)
{
	u64 now = bpf_ktime_get_ns();
	struct task_struct *cur = bpf_get_current_task_btf();
	struct task_ctx *tctx = cur ? bpf_task_storage_get(&task_stor, cur, NULL, 0) : NULL;

	if (tctx && tctx->gpu_wait_start_ts) {
		u64 start_ts = tctx->gpu_wait_start_ts;
		u32 prev;

		tctx->gpu_wait_start_ts = 0;
		/* Entry/exit are strictly 1:1 paired via per-task gpu_wait_start_ts. */
		prev = __sync_fetch_and_sub(&g_gpu.active_waiters, 1);
		if (prev <= 1) {
			if (prev == 0)
				__sync_fetch_and_add(&g_gpu.active_waiters, 1);
			sync_gpu_map();
		}
		if (now > start_ts) {
			u64 wait_us = (now - start_ts) / 1000ULL;

			if (wait_us > 50000ULL)
				wait_us = 50000ULL;
			tctx->gpu_wait_ewma_us = (tctx->gpu_wait_ewma_us * 3U + (u32)wait_us) >> 2;
			if (wait_us >= 1000ULL) {
				tctx->gpu_fence_wake_ts = now;
				g_gpu.wait_cnt++;
			}
		}
	}
	return 0;
}

SEC("tp/kgsl/kgsl_thermal_constraint")
int tp_kgsl_thermal_constraint_prog(struct tp_kgsl_thermal_constraint *ctx)
{
	g_gpu.therm_max_mhz = ctx->max_freq > 0 ? ((u32)ctx->max_freq / 1000000U) : 0;
	sync_gpu_map();
	return 0;
}

struct tp_binder_transaction {
	u64 pad0;
	s32 debug_id;
	s32 target_node;
	s32 to_proc;
	s32 to_thread;
	s32 reply;
	u32 code;
	u32 flags;
};

struct tp_binder_thread_selected {
	u64 pad0;
	s32 debug_id;
	s32 to_thread;
};

struct tp_binder_transaction_received {
	u64 pad0;
	s32 debug_id;
};

struct tp_binder_wait_for_work {
	u64 pad0;
	u8  proc_work;
	u8  transaction_stack;
	u8  thread_todo;
};

static __always_inline void sync_binder_map(void)
{
	u32 zero = 0;
	struct chaos_binder_state *m = bpf_map_lookup_elem(&binder_state, &zero);

	if (m)
		*m = g_binder;
}

static __always_inline void clear_binder_ctx(struct task_ctx *tctx)
{
	tctx->binder_until_ts = 0;
	tctx->binder_uclamp = 0;
	tctx->binder_hop = 0;
	tctx->binder_flags = 0;
}

static __always_inline void maybe_sync_binder_map(void)
{
	u64 total = g_binder.sync_txns + g_binder.async_bg_txns + g_binder.recv_hits;

	if (total <= 16ULL || (total & 15ULL) == 0ULL)
		sync_binder_map();
}

static __always_inline bool task_is_t0_preempt(const struct chaos_cfg *c,
					       const struct task_ctx *tctx, u64 now)
{
	if (!tctx)
		return false;
	if (tctx->t0_direct)
		return true;
	return c->binder_synergy && tctx->binder_until_ts &&
	       now < tctx->binder_until_ts &&
	       (tctx->binder_flags & BINDER_META_SYNC_T0);
}

SEC("tp/binder/binder_transaction")
int tp_binder_transaction_prog(struct tp_binder_transaction *ctx)
{
	struct task_struct *cur = bpf_get_current_task_btf();
	struct task_ctx *tctx = cur ? bpf_task_storage_get(&task_stor, cur, NULL, 0) : NULL;
	u64 now = bpf_ktime_get_ns();
	s32 txn_id = ctx->debug_id;
	bool is_oneway = (ctx->flags & 0x01U) != 0;

	if (ctx->reply) {
		if (tctx)
			clear_binder_ctx(tctx);
		return 0;
	}
	if (!is_oneway) {
		bool in_chain = tctx && tctx->binder_until_ts && now < tctx->binder_until_ts &&
				(tctx->binder_flags & BINDER_META_SYNC_T0);
		bool is_rt = cur ? (BPF_CORE_READ(cur, prio) < 100) : false;

		if ((tctx && tctx->t0_direct) || is_rt ||
		    (in_chain && tctx->binder_hop < BINDER_CHAIN_MAX_HOP)) {
			struct binder_txn_meta meta = {};
			u16 uc = 0;
			u8 hop = in_chain ? (u8)(tctx->binder_hop + 1) : 1;

			if (tctx)
				uc = tctx->uclamp_min > tctx->binder_uclamp
				     ? tctx->uclamp_min : tctx->binder_uclamp;
			if (is_rt && uc < 320U)
				uc = 320U;
			if (uc > 512U && !(tctx && tctx->last_want_c1))
				uc = 512U;
			meta.ts_ns = now;
			meta.uclamp_min = uc;
			meta.hop = hop;
			meta.flags = BINDER_META_SYNC_T0 |
				     ((tctx && tctx->last_want_c1) ? BINDER_META_WANT_C1 : 0);
			bpf_map_update_elem(&binder_txns, &txn_id, &meta, BPF_ANY);
			if (ctx->to_thread > 0) {
				s32 tid = ctx->to_thread;

				bpf_map_update_elem(&binder_pending_tid, &tid, &meta, BPF_ANY);
			}
			g_binder.sync_txns++;
			if (hop >= 2)
				g_binder.chain_hops++;
			maybe_sync_binder_map();
		}
	} else if (tctx && tctx->tier == TIER_BACKGROUND) {
		struct binder_txn_meta meta = {};

		meta.ts_ns = now;
		meta.flags = BINDER_META_ASYNC_BG;
		bpf_map_update_elem(&binder_txns, &txn_id, &meta, BPF_ANY);
		g_binder.async_bg_txns++;
		maybe_sync_binder_map();
	}
	return 0;
}

SEC("tp/binder/binder_transaction_thread_selected")
int tp_binder_thread_selected_prog(struct tp_binder_thread_selected *ctx)
{
	s32 txn_id = ctx->debug_id;
	s32 tid = ctx->to_thread;
	struct binder_txn_meta *meta;

	if (tid <= 0)
		return 0;
	meta = bpf_map_lookup_elem(&binder_txns, &txn_id);
	if (!meta)
		return 0;
	bpf_map_update_elem(&binder_pending_tid, &tid, meta, BPF_ANY);
	g_binder.sel_hits++;
	return 0;
}

SEC("tp/binder/binder_transaction_received")
int tp_binder_transaction_received_prog(struct tp_binder_transaction_received *ctx)
{
	s32 txn_id = ctx->debug_id;
	struct binder_txn_meta *meta = bpf_map_lookup_elem(&binder_txns, &txn_id);
	struct task_struct *cur;
	struct task_ctx *tctx;
	u64 now;
	s32 cur_tid;

	if (!meta)
		return 0;
	now = bpf_ktime_get_ns();
	cur_tid = (s32)(bpf_get_current_pid_tgid() & 0xffffffffULL);
	cur = bpf_get_current_task_btf();
	tctx = cur ? bpf_task_storage_get(&task_stor, cur, NULL, 0) : NULL;
	if (tctx && now >= meta->ts_ns && (now - meta->ts_ns) < BINDER_TTL_NS) {
		tctx->binder_until_ts = now + BINDER_TTL_NS;
		tctx->binder_uclamp = meta->uclamp_min;
		tctx->binder_hop = meta->hop;
		tctx->binder_flags = meta->flags;
	}
	bpf_map_delete_elem(&binder_txns, &txn_id);
	bpf_map_delete_elem(&binder_pending_tid, &cur_tid);
	g_binder.recv_hits++;
	maybe_sync_binder_map();
	return 0;
}

SEC("tp/binder/binder_wait_for_work")
int tp_binder_wait_for_work_prog(struct tp_binder_wait_for_work *ctx)
{
	if (!ctx->transaction_stack && !ctx->thread_todo) {
		struct task_struct *cur = bpf_get_current_task_btf();
		struct task_ctx *tctx = cur ? bpf_task_storage_get(&task_stor, cur, NULL, 0) : NULL;

		if (tctx && tctx->binder_until_ts)
			clear_binder_ctx(tctx);
	}
	return 0;
}

static __always_inline struct chaos_stats *get_stats(void)
{
	u32 zero = 0;

	return bpf_map_lookup_elem(&stats, &zero);
}

static __always_inline void stat_add(struct chaos_stats *st, u32 idx, u64 n)
{
	if (st && idx < STAT_NR)
		st->cnt[idx] += n;
}

static __always_inline void stat_inc(struct chaos_stats *st, u32 idx)
{
	if (st && idx < STAT_NR)
		st->cnt[idx]++;
}

static __always_inline void stat_inc_tier(struct chaos_stats *st, u8 tier)
{
	if (st) {
		u32 t = (u32)(tier & 3U);

		st->cnt[STAT_TIER0 + t]++;
	}
}

static __always_inline bool is_c1_cpu(s32 cpu)
{
	return cpu >= 0 && cpu < CHAOS_NR_CPUS &&
	       (topo_c1_mask & (1U << (cpu & 7))) != 0;
}

static __always_inline bool is_c0_cpu(s32 cpu)
{
	return cpu >= 0 && cpu < CHAOS_NR_CPUS &&
	       (topo_c0_mask & (1U << (cpu & 7))) != 0;
}

static __always_inline u32 cluster_eff_cap(s32 cpu)
{
	u32 ec = is_c1_cpu(cpu) ? CHAOS_READ_ONCE(c1_eff_cap)
				: CHAOS_READ_ONCE(c0_eff_cap);

	return ec >= 128U ? ec : 128U;
}

static __always_inline u32 read_cluster_eff_cap(u32 rep_cpu, u32 orig_cap)
{
	u32 cpu = rep_cpu & 7U;
	u32 eff = orig_cap;

	struct cpufreq_policy **pp = bpf_per_cpu_ptr(&cpufreq_cpu_data, cpu);

	if (pp) {
		struct cpufreq_policy *pol = NULL;

		bpf_probe_read_kernel(&pol, sizeof(pol), pp);
		if (pol) {
			u32 pmax = BPF_CORE_READ(pol, max);
			u32 cmax = BPF_CORE_READ(pol, cpuinfo.max_freq);

			if (pmax > 0 && cmax > 0 && pmax < cmax) {
				u32 pcap = (u32)(((u64)orig_cap * pmax) / cmax);

				if (pcap < eff)
					eff = pcap;
			}
		}
	}

	u32 hwp = 0;
	unsigned long *hp = bpf_per_cpu_ptr(&hw_pressure, cpu);

	if (hp) {
		unsigned long hv = 0;

		bpf_probe_read_kernel(&hv, sizeof(hv), hp);
		if (hv > hwp)
			hwp = (u32)hv;
	}
	if (hwp > 0) {
		u32 hcap = orig_cap > hwp ? orig_cap - hwp : 128U;

		if (hcap < eff)
			eff = hcap;
	}

	if (eff < 128U)
		eff = 128U;
	return eff;
}

static __always_inline void maybe_refresh_therm_caps(u64 now)
{
	u64 ts = CHAOS_READ_ONCE(therm_sample_ts);

	if (ts && now >= ts && (now - ts) < THERM_SAMPLE_NS)
		return;
	CHAOS_WRITE_ONCE(therm_sample_ts, now);

	if (topo_c0_mask)
		CHAOS_WRITE_ONCE(c0_eff_cap, read_cluster_eff_cap(topo_c0_rep_cpu, topo_c0_cap));
	if (topo_c1_mask)
		CHAOS_WRITE_ONCE(c1_eff_cap, read_cluster_eff_cap(topo_c1_rep_cpu, topo_c1_cap));
}

static __always_inline struct cpu_ctx *get_cctx_cpu(s32 cpu)
{
	return &cpu_ctxs[cpu & 7];
}

static __always_inline const struct chaos_cfg *get_cfg(void)
{
	u32 zero = 0;

	return bpf_map_lookup_elem(&cfg, &zero);
}

/* Return active MPC policy LUT if enabled and within 600ms lease, else NULL (zero-stutter fallback). */
static __always_inline const struct chaos_mpc_lut *get_mpc_lut(u64 now)
{
	u32 zero = 0;
	const struct chaos_mpc_lut *lut = bpf_map_lookup_elem(&mpc_lut, &zero);

	if (lut && (lut->flags & CHAOS_MPC_F_ACTIVE) && now < lut->lease_expire_ns)
		return lut;
	return NULL;
}

/* O(1) branchless C0 sibling busy-count bucket (0=solo, 1=light, 2=med, 3=heavy). */
static __always_inline u32 c0_sib_bucket(void)
{
	u32 m = CHAOS_READ_ONCE(cpu_busy_mask) & topo_c0_mask;
	u32 x = m - ((m >> 1) & 0x55U);
	u32 n;

	x = (x & 0x33U) + ((x >> 2) & 0x33U);
	n = (x + (x >> 4)) & 0x0fU;
	if (n <= 1U)
		return 0U;
	if (n == 2U)
		return 1U;
	if (n <= 4U)
		return 2U;
	return 3U;
}

/* Classify task into 4 micro-architecture regimes for O(1) MPC LUT indexing. */
static __always_inline u32 task_mclass(const struct chaos_cfg *c,
				       const struct task_ctx *tctx, u64 now)
{
	if (!tctx)
		return CHAOS_MCLASS_BALANCED;
	if (c->gpu_synergy && task_is_gpu_bound(tctx, now))
		return CHAOS_MCLASS_GPU;
	if (c->pmu_synergy && tctx->pmu_samples >= 3 && tctx->pmu_ts &&
	    now > tctx->pmu_ts && (now - tctx->pmu_ts) < 200000000ULL) {
		if (tctx->mem_stall_pct >= 26U ||
		    (tctx->mem_stall_pct >= 18U && tctx->ipc_ewma_x100 <= 125U))
			return CHAOS_MCLASS_MEMWALL;
		if (tctx->ipc_ewma_x100 >= 185U && tctx->mem_stall_pct <= 22U)
			return CHAOS_MCLASS_COMPUTE;
	}
	return CHAOS_MCLASS_BALANCED;
}

/* Throttled 4ms per-CPU telemetry snapshot export for userspace MPC solver. */
static __always_inline void maybe_export_cpu_snap(s32 cpu, struct cpu_ctx *cctx,
						  const struct task_ctx *tctx, u64 now,
						  bool force_idle)
{
	u32 idx;
	struct chaos_cpu_snap *sn;

	if (cpu < 0 || cpu >= CHAOS_NR_CPUS)
		return;
	if (!force_idle &&
	    cctx->snap_ts && now > cctx->snap_ts && (now - cctx->snap_ts) < 4000000ULL)
		return;
	cctx->snap_ts = now;
	cctx->snap_busy = cctx->is_busy;
	idx = (u32)cpu;
	sn = bpf_map_lookup_elem(&cpu_snap, &idx);
	if (!sn)
		return;
	sn->update_ns = now;
	sn->util_ewma = cctx->util_ewma;
	sn->last_perf = cctx->last_perf;
	sn->ipc_x100 = tctx ? tctx->ipc_ewma_x100 : cctx->last_ipc_x100;
	sn->mem_stall_pct = tctx ? tctx->mem_stall_pct : cctx->last_mem_pct;
	sn->active_tier = tctx ? tctx->tier : cctx->last_tier_snap;
	sn->is_busy = cctx->is_busy;
	sn->busy_total_ns = cctx->busy_total_ns;
	if (tctx) {
		cctx->last_ipc_x100 = tctx->ipc_ewma_x100;
		cctx->last_mem_pct = tctx->mem_stall_pct;
		cctx->last_tier_snap = tctx->tier;
	}
}

static __always_inline struct task_ctx *get_tctx(struct task_struct *p)
{
	return bpf_task_storage_get(&task_stor, p, 0, 0);
}

/* Zero-branch lowest set bit for an 8-bit non-zero mask (1..255). */
static __always_inline s32 first_bit8(u32 m)
{
	u32 v = m & 0xffU;
	u32 lsb = v & (0U - v);
	u32 c = (((lsb & 0xf0U) + 0x7fffffffU) >> 31) << 2;

	c |= (((lsb & 0xccU) + 0x7fffffffU) >> 31) << 1;
	c |= ((lsb & 0xaaU) + 0x7fffffffU) >> 31;
	return (s32)c;
}

/* Single-load 8-bit mask extraction for SM8750 (NR_CPUS == 8, bits[0] holds all CPUs). */
static __always_inline u32 trusted_mask8(const struct cpumask *m)
{
	return (u32)(m->bits[0] & 0xffUL);
}

static __always_inline u32 probe_mask8(const struct cpumask *m)
{
	unsigned long bits = 0;

	if (m && bpf_probe_read_kernel(&bits, sizeof(bits), m) == 0)
		return (u32)(bits & 0xffUL);
	return 0;
}

static __always_inline u32 update_cpumask_cache(struct task_struct *p,
						const struct cpumask *mask,
						struct task_ctx *tctx,
						bool trust_nr_allowed)
{
	u32 om = CHAOS_READ_ONCE(online_mask);
	u32 am;

	if (trust_nr_allowed && p->nr_cpus_allowed >= CHAOS_NR_CPUS)
		am = om;
	else
		am = probe_mask8(mask) & om;

	if (tctx) {
		tctx->allowed_mask = (u8)am;
		tctx->cpumask_gen = CHAOS_READ_ONCE(hotplug_gen);
	}
	return am;
}

static __always_inline u32 get_allowed_mask(struct task_struct *p, struct task_ctx *tctx)
{
	if (p->nr_cpus_allowed >= CHAOS_NR_CPUS)
		return CHAOS_READ_ONCE(online_mask);

	/* Always read live p->cpus_ptr when narrowed to avoid stale cpuset/migrate_disable masks. */
	return update_cpumask_cache(p, p->cpus_ptr, tctx, false);
}

static __always_inline bool mask_allows_all_c0(u32 allowed)
{
	u32 om0 = CHAOS_READ_ONCE(online_mask) & topo_c0_mask;

	return om0 != 0 && (allowed & om0) == om0;
}

static __always_inline bool mask_allows_all_c1(u32 allowed)
{
	u32 om1 = CHAOS_READ_ONCE(online_mask) & topo_c1_mask;

	return om1 != 0 && (allowed & om1) == om1;
}

static __always_inline u64 read_vendor_task_hint(struct task_struct *p,
						 struct task_ctx *tctx, u64 now)
{
	if (!bpf_ksym_exists(scx_bpf_chaos_task_hint))
		return 0;

	if (tctx && tctx->vendor_thint_ts && now >= tctx->vendor_thint_ts &&
	    (now - tctx->vendor_thint_ts) < VENDOR_THINT_TTL_NS)
		return tctx->vendor_thint;

	u64 val = scx_bpf_chaos_task_hint(p);

	if (tctx) {
		tctx->vendor_thint = val;
		tctx->vendor_thint_ts = now;
	}
	return val;
}

static __always_inline bool is_game_active(u64 now)
{
	u64 until = CHAOS_READ_ONCE(game_active_until_ts);

	return until != 0 && now < until;
}

static __always_inline u64 read_vendor_frame_hint_slow(s32 cpu, u32 cluster_id, u64 now)
{
	struct cpu_ctx *cctx = get_cctx_cpu(cpu);
	u64 val = scx_bpf_chaos_frame_hint(cluster_id);

	if (cluster_id == 1) {
		cctx->fhint_c1 = val;
		cctx->fhint_c1_ts = now;
	} else {
		cctx->fhint_any = val;
		cctx->fhint_any_ts = now;
		/* Latch active-game window for 50 ms when ColorOS reports GAME frame pressure. */
		u32 factive = (u32)((val >> 16) & 0xffffU);
		u32 fputil = (u32)(val & 0xffffU);

		if ((factive & CHAOS_FBG_GRP_GAME) && fputil >= 120)
			CHAOS_WRITE_ONCE(game_active_until_ts, now + GAME_ACTIVE_TTL_NS);
	}
	return val;
}

static __always_inline u64 read_vendor_frame_hint(s32 cpu, struct cpu_ctx *cctx,
						  u32 cluster_id, u64 now)
{
	if (!bpf_ksym_exists(scx_bpf_chaos_frame_hint))
		return 0;

	if (cluster_id == 1) {
		if (cctx->fhint_c1_ts && now >= cctx->fhint_c1_ts &&
		    (now - cctx->fhint_c1_ts) < VENDOR_FHINT_TTL_NS)
			return cctx->fhint_c1;
		return read_vendor_frame_hint_slow(cpu, 1, now);
	}
	if (cctx->fhint_any_ts && now >= cctx->fhint_any_ts &&
	    (now - cctx->fhint_any_ts) < VENDOR_FHINT_TTL_NS)
		return cctx->fhint_any;
	return read_vendor_frame_hint_slow(cpu, cluster_id, now);
}

static __always_inline void record_t0_latency(struct chaos_stats *st, u64 lat_ns)
{
	u64 l = lat_ns & 0x7fffffffffffffffULL;
	u32 idx = STAT_LAT_LT50;

	if (!st)
		return;
	idx += (u32)((49999ULL - l) >> 63);
	idx += (u32)((199999ULL - l) >> 63);
	idx += (u32)((499999ULL - l) >> 63);
	idx += (u32)((1999999ULL - l) >> 63);
	idx += (u32)((7999999ULL - l) >> 63);
	if (idx < STAT_NR)
		st->cnt[idx]++;
}

static __always_inline u32 cpu_cap_cur(s32 cpu)
{
	u32 cluster_cap = is_c1_cpu(cpu) ? topo_c1_cap : topo_c0_cap;
	u32 fscale = scx_bpf_cpuperf_cur(cpu);

	if (fscale < 128)
		fscale = 128;
	else if (fscale > SCX_CPUPERF_ONE)
		fscale = SCX_CPUPERF_ONE;

	return (cluster_cap * fscale) >> 10;
}

static __always_inline void read_task_hints(struct task_struct *p,
					    struct task_ctx *tctx, u64 now,
					    u32 *out_umin, u32 *out_umax,
					    bool *out_lat_sens)
{
	u32 umin, umax = 1024;
	u32 tg_min = 0, tg_max = 0;
	bool lat_sens = false;

	if (tctx && tctx->hints_ts && now >= tctx->hints_ts &&
	    (now - tctx->hints_ts) < TASK_HINTS_TTL_NS) {
		tg_min = tctx->tg_uclamp_min;
		tg_max = tctx->tg_uclamp_max;
		lat_sens = tctx->lat_sens != 0;
	} else {
		struct task_group *tg = BPF_CORE_READ(p, sched_task_group);

		if (tg) {
			struct task_group *parent = BPF_CORE_READ(tg, parent);

			lat_sens = BPF_CORE_READ(tg, latency_sensitive) != 0;
			/* Mirror uclamp_tg_restrict(): ignore root_task_group defaults. */
			if (parent && !(p->flags & CHAOS_PF_KTHREAD)) {
				struct uclamp_se tg_uc[2] = {};

				if (bpf_probe_read_kernel(&tg_uc, sizeof(tg_uc),
							  &tg->uclamp[0]) == 0) {
					tg_min = tg_uc[0].value;
					tg_max = tg_uc[1].value;
				}
			}
		}
		if (tctx) {
			tctx->tg_uclamp_min = (u16)tg_min;
			tctx->tg_uclamp_max = (u16)tg_max;
			tctx->lat_sens = lat_sens ? 1 : 0;
			tctx->hints_ts = now;
		}
	}

	if (p->uclamp[0].active) {
		umin = p->uclamp[0].value;
	} else {
		umin = p->uclamp_req[0].value;
		if (tg_min > umin)
			umin = tg_min;
		if (tg_max > 0 && tg_max < umin)
			umin = tg_max;
	}

	if (p->uclamp[1].active) {
		umax = p->uclamp[1].value;
	} else {
		u32 req_max = p->uclamp_req[1].value;

		if (req_max > 0 && req_max < umax)
			umax = req_max;
		if (tg_max > 0 && tg_max < umax)
			umax = tg_max;
	}

	if (umin > 1024)
		umin = 1024;
	if (umax == 0 || umax > 1024)
		umax = 1024;

	*out_umin = umin;
	*out_umax = umax;
	*out_lat_sens = lat_sens;
}

static __always_inline void cctx_rollover_slow(s32 cpu, u64 now, u64 elapsed, u32 force_sat)
{
	struct cpu_ctx *cctx = get_cctx_cpu(cpu);
	u32 cap_cur = cpu_cap_cur(cpu);
	u32 cluster_cap = cluster_eff_cap(cpu);
	u64 raw = elapsed ? ((cctx->busy_ns << 10) / elapsed) : 0;
	u32 sample;

	if (raw > 1024)
		raw = 1024;
	sample = (u32)((raw * cap_cur) >> 10);

	if (raw >= 850 || force_sat) {
		u32 sat = cap_cur + (cap_cur >> 3) + 48;

		if (sat > cluster_cap)
			sat = cluster_cap;
		if (sample < sat)
			sample = sat;
	}

	if (sample > cctx->util_ewma)
		cctx->util_ewma = (cctx->util_ewma + sample) >> 1;
	else
		cctx->util_ewma = (cctx->util_ewma * 3 + sample) >> 2;

	cctx->win_start_ns = now;
	cctx->busy_ns = 0;
}

static __always_inline void cctx_account_busy(struct cpu_ctx *cctx, s32 cpu,
					      u64 now, bool is_stop, bool force_sat)
{
	u64 elapsed;

	if (cctx->is_busy && cctx->last_busy_ts && now > cctx->last_busy_ts) {
		u64 delta = now - cctx->last_busy_ts;

		/* Tickless Prime runs can span >32ms without ticks; cap at 2s for suspend safety. */
		if (delta > 2000000000ULL)
			delta = MAX_DUR_CLAMP_NS;
		cctx->busy_ns += delta;
		cctx->busy_total_ns += delta;
	}
	cctx->last_busy_ts = now;
	if (is_stop) {
		if (cctx->is_busy) {
			cctx->is_busy = 0;
			__sync_fetch_and_and(&cpu_busy_mask, ~(1U << (cpu & 7)));
		}
	} else {
		cctx->is_busy = 1;
	}

	if (!cctx->win_start_ns || now < cctx->win_start_ns) {
		cctx->win_start_ns = now;
		return;
	}

	elapsed = now - cctx->win_start_ns;
	if (unlikely(elapsed >= UTIL_WINDOW_NS))
		cctx_rollover_slow(cpu, now, elapsed, force_sat ? 1U : 0U);
}

/* Single-layer DVFS driving cpufreq_chaos (1:1), with O(1) MPC LUT overlay. */
static __always_inline void update_cpuperf(s32 cpu, const struct chaos_cfg *c,
					   struct cpu_ctx *cctx,
					   struct chaos_stats *st, u64 now,
					   u32 task_util, u32 umin, u32 umax,
					   u8 tier, bool frame_elig, u32 mclass,
					   bool do_touch)
{
	u32 cpu_util = cctx->util_ewma;
	u32 demand = task_util > cpu_util ? task_util : cpu_util;
	u32 mc = mclass & 3U;
	u32 headroom = c->headroom_pct >= 100U ? c->headroom_pct : 112U;
	u32 c0_floor = c->c0_t0_floor;
	u32 c1_min = c->c1_min_perf;
	u32 c0_cap = 0U;
	u32 c1_cap = 0U;
	u32 cfg_deadband = c->dvfs_deadband;
	bool c0 = is_c0_cpu(cpu);
	u32 target;

	barrier_var(mc);
	{
		const struct chaos_mpc_lut *lut = get_mpc_lut(now);

		if (lut) {
			u32 lh = lut->headroom_pct[mc];

			headroom = lh >= 100U ? lh : headroom;
			c0_floor = lut->c0_t0_floor;
			c1_min = lut->c1_min_perf;
			c0_cap = lut->c0_perf_cap[mc];
			c1_cap = lut->c1_perf_cap;
			cfg_deadband = lut->dvfs_deadband ? lut->dvfs_deadband : cfg_deadband;
		} else {
			/* System-capacity units (0..topo_c0_cap): 600/620 -> ~2.48/2.55 GHz (2.75 GHz OPP). */
			if (mc == CHAOS_MCLASS_GPU && c0 && umin < 600U) {
				if (headroom > 104U)
					headroom = 104U;
				c0_cap = 600U;
			} else if (mc == CHAOS_MCLASS_MEMWALL && c0 && umin < 620U) {
				if (headroom > 104U)
					headroom = 104U;
				c0_cap = 620U;
			}
		}
	}
	/* Merge verifier states before vendor frame hint & DVFS arithmetic. */
	barrier_var(headroom);
	barrier_var(c0_floor);
	barrier_var(c1_min);
	barrier_var(c0_cap);
	barrier_var(c1_cap);
	barrier_var(cfg_deadband);

	/* Respect MPC thermal/memwall caps: do not let legacy frame_hint override active caps
	 * (cool CHAOS_MCLASS_GPU has c0_cap=0 so games get full vendor frame boost). */
	if (!(c0_cap | c1_cap) && c->profile_id == PROFILE_AUTO && c->use_vendor_hints &&
	    tier != TIER_BACKGROUND && (frame_elig || demand >= 180)) {
		u64 fhint = read_vendor_frame_hint(cpu, cctx, 0xffffffffU, now);
		u32 factive = (u32)((fhint >> 16) & 0xffffU);
		u32 fputil = (u32)(fhint & 0xffffU);

		if ((factive & CHAOS_FBG_GRP_CRIT_MASK) && fputil >= 120) {
			if (factive & CHAOS_FBG_GRP_GAME) {
				if (headroom < 110)
					headroom = 110;
				if (tier == TIER_INTERACTIVE && frame_elig && c0_floor < 330U)
					c0_floor = 330U;
				stat_inc(st, STAT_GAME_BOOST_HIT);
			} else {
				if (headroom < 110)
					headroom = 110;
				if (tier == TIER_INTERACTIVE && frame_elig && fputil >= 180) {
					u32 f_floor = 220U + (fputil >> 2);

					if (f_floor < 280U)
						f_floor = 280U;
					else if (f_floor > 450U)
						f_floor = 450U;
					if (c0_floor < f_floor)
						c0_floor = f_floor;
				}
				stat_inc(st, STAT_FRAME_BOOST_HIT);
			}
		}
	}

	/* v11.0 sub-ms touch boost on running() (constant-folded out in tick() for verifier budget).
	 * Shares !(c0_cap | c1_cap) predicate with vendor_frame_hint above to preserve verifier state
	 * pruning; cool BALANCED/COMPUTE/GPU all have c0_cap=0 so touch boost fires with 0ms lag. */
	if (do_touch && tier == TIER_INTERACTIVE && !(c0_cap | c1_cap) && is_touch_active(now)) {
		if (headroom < 118U)
			headroom = 118U;
		if (c0 && c0_floor < 280U)
			c0_floor = 280U;
		stat_inc(st, STAT_TOUCH_BOOST);
	}

	demand = (demand * headroom) / 100U;

	if (umin > demand)
		demand = umin;
	if (umax < 1024 && demand > umax)
		demand = umax;

	if (c0) {
		if (c0_cap >= 480U && umin < c0_cap && demand > c0_cap) {
			demand = c0_cap;
			if (mc == CHAOS_MCLASS_GPU)
				stat_inc(st, STAT_GPU_BOUND_SAVE);
			else if (mc == CHAOS_MCLASS_MEMWALL)
				stat_inc(st, STAT_PMU_MEMWALL_SAVE);
		}
		target = (demand * topo_c0_scale) >> 10;
		if (tier == TIER_INTERACTIVE && c0_floor > 0 && target < c0_floor)
			target = c0_floor;
		if (tier == TIER_BACKGROUND && c->t3_perf_cap > 0 && target > c->t3_perf_cap)
			target = c->t3_perf_cap;
		if (target <= topo_c0_fmin_perf)
			target = 0;
	} else {
		target = demand;
		if (c1_min > 0 && tier != TIER_BACKGROUND && demand > 0) {
			u32 eff_c1_min = (umax < 1024 && c1_min > umax) ? umax : c1_min;

			if (target < eff_c1_min)
				target = eff_c1_min;
		}
		if (c1_cap >= 500U && umin < c1_cap && target > c1_cap)
			target = c1_cap;
		if (target <= topo_c1_fmin_perf)
			target = 0;
	}

	if (target > SCX_CPUPERF_ONE)
		target = SCX_CPUPERF_ONE;

	u32 prev = cctx->last_perf;
	u32 diff = target > prev ? target - prev : prev - target;
	/* v11.0 Asymmetric DVFS deadband: 12 (<1 SM8750 OPP step) on T0/T1 ramp-UP, 52/72 on ramp-DOWN. */
	u32 deadband = (target > prev && tier <= TIER_BURST)
		       ? 12U
		       : (prev >= 640 ? (cfg_deadband + 20) : cfg_deadband);

	if (target == prev ||
	    (diff < deadband && target != 0 && target != SCX_CPUPERF_ONE)) {
		stat_inc(st, STAT_DVFS_SKIP);
		return;
	}

	u64 lts = cctx->last_perf_ts;
	bool small_bg_bounce = (prev == 0 && target < 340 &&
				tier != TIER_INTERACTIVE && !frame_elig && umin == 0);
	u32 up_thresh = (tier == TIER_INTERACTIVE) ? 48U : 128U;

	if (umin < 800 && (target <= prev + up_thresh || small_bg_bounce) &&
	    lts && now > lts) {
		u64 min_iv = target < prev ? DVFS_DOWN_INTERVAL_NS
					   : DVFS_MIN_INTERVAL_NS;
		if ((now - lts) < min_iv) {
			stat_inc(st, STAT_DVFS_RATELIMIT);
			return;
		}
	}

	/* Cluster-wide 4 ms gate on busy downward steps (never blocks idle drops!). */
	if (target < prev && target > 0) {
		u64 *cdl_ptr = c0 ? &c0_last_down_ts : &c1_last_down_ts;
		u64 cdl = CHAOS_READ_ONCE(*cdl_ptr);

		if (cdl && now > cdl && (now - cdl) < DVFS_DOWN_INTERVAL_NS) {
			stat_inc(st, STAT_DVFS_RATELIMIT);
			return;
		}
		CHAOS_WRITE_ONCE(*cdl_ptr, now);
	}

	cctx->last_perf = target;
	cctx->last_perf_ts = now;
	stat_inc(st, STAT_DVFS_SET);
	scx_bpf_cpuperf_set(cpu, target);
}

static __always_inline void set_cpu_tier_mask(s32 cpu, struct cpu_ctx *cctx, u8 tier)
{
	u8 is_t3 = (tier == TIER_BACKGROUND) ? 1 : 0;
	u32 bit;

	if (cctx->cur_tier == is_t3)
		return;
	cctx->cur_tier = is_t3;
	bit = 1U << (cpu & 7);
	if (is_t3)
		__sync_fetch_and_or(&cpu_t3_mask, bit);
	else
		__sync_fetch_and_and(&cpu_t3_mask, ~bit);
}

static __always_inline void drop_cpuperf_idle(s32 cpu, struct cpu_ctx *cctx,
					      struct chaos_stats *st, u64 now)
{
	u32 bit = 1U << (cpu & 7);
	bool force_flush = false;

	if (unlikely(CHAOS_READ_ONCE(cpu_flush_mask) & bit))
		force_flush = (__sync_fetch_and_and(&cpu_flush_mask, ~bit) & bit) != 0;

	set_cpu_tier_mask(cpu, cctx, 0);
	if (!cctx->last_idle_ts)
		cctx->last_idle_ts = now;
	if (cctx->is_busy) {
		cctx->is_busy = 0;
		__sync_fetch_and_and(&cpu_busy_mask, ~bit);
	}

	if (cctx->last_perf == 0 && !force_flush)
		return;

	cctx->last_perf = 0;
	cctx->last_perf_ts = now;
	stat_inc(st, STAT_DVFS_SET);
	scx_bpf_cpuperf_set(cpu, 0);
}

/* Decay per-task util_ewma across sleep gap once (clears last_stop_ts to prevent double-decay). */
static __always_inline void decay_task_util(struct task_ctx *tctx, u64 now)
{
	if (!tctx)
		return;
	if (tctx->last_stop_ts && now > tctx->last_stop_ts) {
		u64 sleep_ns = now - tctx->last_stop_ts;

		if (sleep_ns >= UTIL_WINDOW_NS * 4) {
			tctx->util_ewma = 0;
			tctx->win_start_ns = now;
			tctx->win_busy_ns = 0;
			tctx->l2_bully = 0;
		} else if (sleep_ns >= UTIL_WINDOW_NS * 2) {
			tctx->util_ewma >>= 2;
			tctx->win_start_ns = now;
			tctx->win_busy_ns = 0;
		} else if (sleep_ns >= UTIL_WINDOW_NS) {
			tctx->util_ewma >>= 1;
			tctx->win_start_ns = now;
			tctx->win_busy_ns = 0;
		}
		tctx->last_stop_ts = 0;
	}
	barrier_var(tctx->util_ewma);
}

/* 4-Tier task classification + C1 promotion. */
static __always_inline void eval_task(struct task_struct *p, struct task_ctx *tctx,
				      const struct chaos_cfg *c,
				      struct chaos_stats *st,
				      u32 allowed, u64 now, bool is_wakeup,
				      u8 *out_tier, bool *out_want_c1,
				      u32 *out_umin, u32 *out_umax)
{
	u32 umin = 0, umax = 1024;
	bool lat_sens = false;
	s32 nice = (s32)p->static_prio - CHAOS_DEFAULT_PRIO;
	u32 policy = p->policy;
	bool is_kthread = (p->flags & CHAOS_PF_KTHREAD) != 0;
	u64 burst_thresh_ns = (u64)c->t1_burst_us * 1000ULL;
	u8 tier = TIER_NORMAL;
	bool direct_t0 = false;
	bool want_c1 = false;
	bool vendor_crit = false;
	bool vendor_heavy = false;
	bool allows_c1 = mask_allows_all_c1(allowed);
	bool binder_sync_t0 = false;
	bool binder_async_bg = false;
	bool lock_holder_t0 = false;
	bool lock_holder_c1 = false;

	decay_task_util(tctx, now);
	read_task_hints(p, tctx, now, &umin, &umax, &lat_sens);

	if (c->lock_synergy && !is_kthread && tctx) {
		s32 tid = p->pid;
		u64 *l_until = bpf_map_lookup_elem(&lock_boost_tid, &tid);

		if (l_until) {
			u64 raw_u = *l_until;
			u64 exp_ns = raw_u & ~1ULL;

			if (now < exp_ns) {
				lock_holder_t0 = true;
				lock_holder_c1 = (raw_u & 1ULL) != 0;
				stat_inc(st, STAT_LOCK_OWNER_BOOST);
				if (!lock_holder_c1)
					stat_inc(st, STAT_LOCK_FUTEX_HANDOFF);
				g_lock.owner_eval_hits++;
			} else {
				bpf_map_delete_elem(&lock_boost_tid, &tid);
			}
		}
	}

	if (c->binder_synergy && !is_kthread && tctx) {
		s32 tid = p->pid;
		struct binder_txn_meta *pm = bpf_map_lookup_elem(&binder_pending_tid, &tid);

		if (pm) {
			if (now >= pm->ts_ns && (now - pm->ts_ns) < BINDER_TTL_NS) {
				tctx->binder_until_ts = now + BINDER_TTL_NS;
				tctx->binder_uclamp = pm->uclamp_min;
				tctx->binder_hop = pm->hop;
				tctx->binder_flags = pm->flags;
			}
			bpf_map_delete_elem(&binder_pending_tid, &tid);
		}
		if (tctx->binder_until_ts && now < tctx->binder_until_ts) {
			binder_sync_t0 = (tctx->binder_flags & BINDER_META_SYNC_T0) != 0;
			binder_async_bg = (tctx->binder_flags & BINDER_META_ASYNC_BG) != 0;
			if (binder_sync_t0 && tctx->binder_uclamp > umin)
				umin = tctx->binder_uclamp;
		}
	}

	*out_umin = umin;
	*out_umax = umax;

	/* Seed util_ewma once on first wakeup for new latency-sensitive UI threads. */
	if (tctx && tctx->last_run_ts == 0 && tctx->util_ewma == 0 &&
	    lat_sens && !is_kthread)
		tctx->util_ewma = 260;

	if (c->use_vendor_hints && !is_kthread) {
		u64 thint = read_vendor_task_hint(p, tctx, now);
		u32 ux = (u32)(thint & 0xffffffffULL);
		u32 im = (u32)((thint >> 32) & 0xffffULL);
		u32 fbg_st = (u32)((thint >> 48) & 0xffULL);

		if ((ux & CHAOS_SA_CRIT_MASK) || (im & CHAOS_IM_CRIT_MASK) ||
		    (fbg_st & CHAOS_FBG_CRIT_MASK))
			vendor_crit = true;
		if ((ux & CHAOS_SA_HEAVY_MASK) ||
		    (fbg_st & (CHAOS_FBG_COMP | CHAOS_FBG_GAME)))
			vendor_heavy = true;
	}

	/* Tier 3: Background / throttled (unless boosted by uclamp, ColorOS UX/FBG, sync Binder, or lock holder). */
	if (umin < c->t0_uclamp_min && !vendor_crit && !binder_sync_t0 && !lock_holder_t0 &&
	    (umax <= c->t3_uclamp_max || nice >= 10 ||
	     policy == CHAOS_SCHED_BATCH || policy == CHAOS_SCHED_IDLE ||
	     (c->t3_cpuset_bg && !is_kthread && !lat_sens && umin == 0 &&
	      (CHAOS_READ_ONCE(online_mask) & topo_c1_mask) && !allows_c1))) {
		tier = TIER_BACKGROUND;
	} else {
		/* Tier 0: Direct interactive/rendering signals (de-inflated so VIPs keep clean DSQ_C0_CRIT). */
		if (lock_holder_t0) {
			/* Boost lock holder to T0 to break priority inversion, without spawning 1-hop cascade. */
			tier = TIER_INTERACTIVE;
			direct_t0 = false;
		} else if (umin >= c->t0_uclamp_min) {
			tier = TIER_INTERACTIVE;
			direct_t0 = !is_kthread;
			stat_inc(st, STAT_T0_UCLAMP);
		} else if (vendor_crit) {
			tier = TIER_INTERACTIVE;
			direct_t0 = true;
			stat_inc(st, STAT_T0_VENDOR);
		} else if (!is_kthread && nice <= -8) {
			/* Urgent display (-8), gameopt (-10), audio (-16): true VIPs. */
			tier = TIER_INTERACTIVE;
			direct_t0 = true;
			stat_inc(st, STAT_T0_NICE);
		} else if (lat_sens && (umin >= 64U || nice <= -2)) {
			tier = TIER_INTERACTIVE;
			direct_t0 = !is_kthread && (umin >= 64U || nice <= -4);
			stat_inc(st, STAT_T0_LATSENS);
		} else if (!is_kthread && nice <= -4 && allows_c1 && (lat_sens || umin > 0)) {
			/* Foreground -4..-7 helpers get T0 without 1-hop contagion. */
			tier = TIER_INTERACTIVE;
			direct_t0 = false;
			stat_inc(st, STAT_T0_NICE);
		} else if (is_kthread && nice <= -10) {
			/* WQ_HIGHPRI kworkers (nice=-20) are short low-latency pulses: keep them in
			 * TIER_BURST so they get fast local dispatch without inflating T0/DSQ_C0_CRIT
			 * or lifting c0_t0_floor. */
			tier = TIER_BURST;
			direct_t0 = false;
		} else if (c->gpu_synergy && !is_kthread && tctx &&
			   tctx->gpu_fence_wake_ts && now > tctx->gpu_fence_wake_ts &&
			   (now - tctx->gpu_fence_wake_ts) < 8000000ULL) {
			tier = TIER_INTERACTIVE;
			direct_t0 = true;
			stat_inc(st, STAT_GPU_FENCE_BOOST);
		} else if (c->gpu_synergy && !is_kthread && tctx &&
			   tctx->gpu_submit_ts && now > tctx->gpu_submit_ts &&
			   (now - tctx->gpu_submit_ts) < 32000000ULL &&
			   CHAOS_READ_ONCE(g_gpu.util_ewma) >= 200U) {
			tier = TIER_INTERACTIVE;
			direct_t0 = true;
			stat_inc(st, STAT_GPU_SUBMIT_T0);
		} else if (binder_sync_t0) {
			tier = TIER_INTERACTIVE;
			stat_inc(st, STAT_BINDER_SYNC_BOOST);
			if (tctx->binder_hop >= 2)
				stat_inc(st, STAT_BINDER_CHAIN_HOP);
		} else if (tctx && now < tctx->inherit_until_ts) {
			tier = TIER_INTERACTIVE;
			stat_inc(st, STAT_T0_INHERIT);
		} else if (is_wakeup && tctx && c->crit_inherit_ms > 0 && !binder_async_bg) {
			struct task_struct *waker = bpf_get_current_task_btf();

			if (waker && waker != p) {
				struct task_ctx *wctx = get_tctx(waker);

				if (wctx && wctx->t0_direct) {
					tier = TIER_INTERACTIVE;
					tctx->inherit_until_ts =
						now + (u64)c->crit_inherit_ms * 1000000ULL;
					stat_inc(st, STAT_WAKER_INHERIT);
				}
			}
		}

		/* Tier 1: Short pulse (low latency, NO perf floor). */
		if (tier == TIER_NORMAL && tctx &&
		    tctx->run_avg_ns > 0 && tctx->run_avg_ns <= burst_thresh_ns &&
		    tctx->util_ewma < 350) {
			tier = TIER_BURST;
		}
		if (binder_async_bg && tier == TIER_NORMAL && umin == 0 &&
		    !vendor_crit && !lat_sens) {
			tier = TIER_BACKGROUND;
			stat_inc(st, STAT_BINDER_ASYNC_DEPRIO);
		}
	}

	/* Merge verifier scalar states from the 12-way tier ladder before C1 promotion. */
	barrier_var(tier);
	barrier_var(umin);
	barrier_var(umax);
	barrier_var(direct_t0);
	barrier_var(vendor_heavy);

	/* Prime cluster (C1) promotion gated by MPC coupled-rail LUT (or static EM knee fallback). */
	if (tier != TIER_BACKGROUND && tctx && allows_c1) {
		const struct chaos_mpc_lut *lut = get_mpc_lut(now);
		u32 promo_util = c->c1_promote_util;
		u32 demote_util = c->c1_demote_util;
		u32 e0 = CHAOS_READ_ONCE(c0_eff_cap);
		u32 e1 = CHAOS_READ_ONCE(c1_eff_cap);
		bool mpc_active = false;
		bool mpc_therm_guard = false;

		if (lut) {
			u32 sib = c0_sib_bucket() & 3U;
			u32 mc = task_mclass(c, tctx, now) & 3U;
			u32 lp;
			u32 loff = lut->c1_demote_offset;

			barrier_var(sib);
			barrier_var(mc);
			lp = lut->c1_promo_util[sib][mc];
			if (lp >= 380U && lp <= 960U) {
				promo_util = lp;
				if (loff < 100U || loff > 300U)
					loff = 180U;
				demote_util = promo_util > loff ? (promo_util - loff) : 320U;
				mpc_active = true;
				mpc_therm_guard = (lut->flags & CHAOS_MPC_F_THERM_GUARD) != 0;
				stat_inc(st, STAT_MPC_LUT_HIT);
			}
		} else {
			stat_inc(st, STAT_MPC_FALLBACK);
		}
		barrier_var(promo_util);
		barrier_var(demote_util);
		barrier_var(mpc_active);
		barrier_var(mpc_therm_guard);

		if (e0 + 64U < topo_c0_cap) {
			u32 dyn_promo = (e0 * 90U) / 100U;

			if (dyn_promo < demote_util)
				dyn_promo = demote_util;
			if (dyn_promo < promo_util)
				promo_util = dyn_promo;
		}
		if (e1 <= e0 + 40U) {
			/* C1 is thermally throttled to/below C0 effective capacity: stay on C0. */
			if (umin >= c->c1_promote_uclamp || tctx->util_ewma >= promo_util)
				stat_inc(st, STAT_THERM_C1_AVOID);
			want_c1 = false;
		} else if (c->pmu_synergy && tier != TIER_INTERACTIVE && !vendor_heavy &&
			   !is_game_active(now) && umin < c->c1_promote_uclamp &&
			   task_is_cache_bully(tctx, now)) {
			/* M6 Dual-12MiB-L2 spatial isolation: keep streaming cache bullies off C1's 12 MiB L2. */
			if (tctx->util_ewma >= promo_util)
				stat_inc(st, STAT_L2_BULLY_ISOL);
			want_c1 = false;
		} else if (!mpc_active && c->gpu_synergy && umin < c->c1_promote_uclamp &&
			   task_is_gpu_bound(tctx, now)) {
			if (tctx->util_ewma >= promo_util)
				stat_inc(st, STAT_GPU_BOUND_SAVE);
			want_c1 = false;
		} else if (!mpc_active && c->pmu_synergy && umin < c->c1_promote_uclamp &&
			   tctx->util_ewma < 920U && task_is_pmu_memwall(tctx, now)) {
			if (tctx->util_ewma >= promo_util)
				stat_inc(st, STAT_PMU_MEMWALL_SAVE);
			want_c1 = false;
		} else {
			{
				u32 t_u = (u32)(tier & 3U);
				u32 is_t0_p = (t_u - 1U) >> 31;
				u32 tu_p = is_touch_active(now) & is_t0_p & ((u32)mpc_therm_guard ^ 1U);
				u32 pu_c = promo_util & 0x7ffU;
				u32 du_c = demote_util & 0x7ffU;
				u32 du_lt520 = (du_c - 520U) >> 31;
				u32 tp_fl = (-(du_lt520) & 520U) | (-(du_lt520 ^ 1U) & du_c);
				u32 pu_ge80 = ((pu_c - 80U) >> 31) ^ 1U;
				u32 p_m80 = -(pu_ge80) & (pu_c - 80U);
				u32 sub_lt_fl = (p_m80 - tp_fl) >> 31;
				u32 tp = (-(sub_lt_fl) & tp_fl) | (-(sub_lt_fl ^ 1U) & p_m80);

				promo_util = (-(tu_p) & tp) | (-(tu_p ^ 1U) & promo_util);
				barrier_var(promo_util);
			}
			if (!mpc_therm_guard && vendor_heavy && c->use_vendor_hints) {
				s32 cur_cpu = (s32)bpf_get_smp_processor_id();
				struct cpu_ctx *cur_cctx = get_cctx_cpu(cur_cpu);
				u64 fhint1 = read_vendor_frame_hint(cur_cpu, cur_cctx, 1, now);
				u32 fputil1 = (u32)(fhint1 & 0xffffU);
				u32 fpref1 = (u32)((fhint1 >> 32) & 0xffffU);

				if (((fpref1 & CHAOS_FBG_GRP_GAME) && fputil1 >= 120) ||
				    ((fpref1 & CHAOS_FBG_GRP_SF) && fputil1 >= 420)) {
					promo_util = promo_util > 120 ? promo_util - 120 : 0;
					stat_inc(st, STAT_FRAME_BOOST_HIT);
				}
			}
			if (!mpc_active && c->pmu_synergy && task_is_pmu_compute(tctx, now) &&
			    promo_util > demote_util + 80U) {
				promo_util -= 80U;
				if (tctx->util_ewma >= promo_util &&
				    tctx->util_ewma < promo_util + 80U)
					stat_inc(st, STAT_PMU_COMPUTE_BOOST);
			}
			if (c->vsync_synergy && (tier == TIER_INTERACTIVE || vendor_heavy) &&
			    tctx->util_ewma >= (demote_util >> 1) &&
			    vsync_deadline_urgent(now)) {
				if (promo_util > demote_util)
					promo_util = demote_util;
				if (vendor_heavy || direct_t0 || umin >= c->t0_uclamp_min) {
					want_c1 = true;
					stat_inc(st, STAT_VSYNC_RESCUE);
					CHAOS_WRITE_ONCE(g_vsync.rescues,
							 CHAOS_READ_ONCE(g_vsync.rescues) + 1);
				}
			}
			if (lock_holder_c1 ||
			    (lock_holder_t0 && (vendor_heavy || tctx->util_ewma >= demote_util)) ||
			    umin >= c->c1_promote_uclamp || tctx->util_ewma >= promo_util) {
				want_c1 = true;
			} else if (tctx->last_cluster == 1 &&
				   tctx->util_ewma >= (demote_util >> 1)) {
				u64 stay_ns = (u64)c->c1_stay_ms * 1000000ULL;

				if (tctx->util_ewma >= demote_util ||
				    (now > tctx->c1_enter_ts &&
				     (now - tctx->c1_enter_ts) < stay_ns))
					want_c1 = true;
			}
		}
	}

	if (tctx) {
		tctx->tier = tier;
		tctx->t0_direct = direct_t0 ? 1 : 0;
		tctx->vendor_hot = vendor_crit ? 1 : 0;
		tctx->vendor_heavy = vendor_heavy ? 1 : 0;
		tctx->uclamp_min = (u16)umin;
		tctx->uclamp_max = (u16)umax;
		tctx->last_want_c1 = want_c1 ? 1 : 0;
		tctx->eval_ts = now;
	}

	*out_tier = tier;
	*out_want_c1 = want_c1;
}

static __always_inline u64 slice_for_task(const struct chaos_cfg *c, u8 tier,
					  bool on_c1, bool heavy_game)
{
	if (tier == TIER_BACKGROUND)
		return SLICE_T3_NS;
	if (tier == TIER_BURST)
		return SLICE_T1_NS;
	/* Give heavy/Prime game & compute threads full 6 ms uninterrupted frame slice. */
	if (on_c1)
		return (u64)c->slice_c1_us * 1000ULL;
	if (tier == TIER_INTERACTIVE)
		return heavy_game ? (u64)c->slice_t2_us * 1000ULL
				  : (u64)c->slice_t0_us * 1000ULL;
	return (u64)c->slice_t2_us * 1000ULL;
}

/* M17: Dekker-paired wakeup of tickless Prime CPU running SCX_SLICE_INF. */
static __always_inline bool kick_nohz_inf_mask(u32 allowed, u32 range_mask)
{
	u32 inf = CHAOS_READ_ONCE(cpu_nohz_inf_mask) & allowed & range_mask;

	if (likely(!inf))
		return false;
	s32 victim = first_bit8(inf);

	if (__sync_fetch_and_and(&cpu_nohz_inf_mask, ~(1U << victim)) & (1U << victim)) {
		scx_bpf_kick_cpu(victim, SCX_KICK_PREEMPT);
		return true;
	}
	return false;
}

/* Claim the lowest idle CPU bit in @cand (inlined O(1) bitmask scan, zero subprogs). */
static __always_inline s32 claim_idle_mask(u32 cand)
{
	for (int i = 0; i < CHAOS_NR_CPUS; i++) {
		if (!cand)
			return -1;
		s32 c = first_bit8(cand);

		cand &= cand - 1U;
		if (scx_bpf_test_and_clear_cpu_idle(c))
			return c;
	}
	return -1;
}

/* Try prev_cpu first (hot L1d + L2), then any bit in @cand. */
static __always_inline s32 claim_prev_or_mask(s32 prev_cpu, u32 cand)
{
	if (!cand)
		return -1;
	u32 pbit = 1U << (prev_cpu & 7);

	if ((cand & pbit) && scx_bpf_test_and_clear_cpu_idle(prev_cpu))
		return prev_cpu;
	cand &= ~pbit;
	return claim_idle_mask(cand);
}

s32 BPF_STRUCT_OPS(chaos_select_cpu, struct task_struct *p, s32 prev_cpu, u64 wake_flags)
{
	const struct chaos_cfg *c = get_cfg();

	if (unlikely(!c))
		return prev_cpu;
	struct chaos_stats *st = get_stats();
	struct task_ctx *tctx = get_tctx(p);
	u64 now = bpf_ktime_get_ns();
	u32 allowed = get_allowed_mask(p, tctx);
	u8 tier = TIER_NORMAL;
	bool want_c1 = false;
	u32 umin = 0, umax = 1024;
	s32 cpu = -1;

	eval_task(p, tctx, c, st, allowed, now, true, &tier, &want_c1, &umin, &umax);
	barrier_var(tier);
	barrier_var(want_c1);
	barrier_var(umin);
	barrier_var(umax);

	/* Fast path for per-CPU pinned tasks (kworker/N, ksoftirqd/N): skip idle_cpumask fetch. */
	if (p->nr_cpus_allowed == 1 && prev_cpu >= 0 && prev_cpu < CHAOS_NR_CPUS &&
	    allowed == (1U << prev_cpu)) {
		if (!(CHAOS_READ_ONCE(rt_busy_mask) & (1U << prev_cpu)) &&
		    scx_bpf_test_and_clear_cpu_idle(prev_cpu)) {
			cpu = prev_cpu;
			goto done;
		}
		return prev_cpu;
	}

	const struct cpumask *idle_mask = scx_bpf_get_idle_cpumask();
	if (!idle_mask)
		return prev_cpu;

	u32 rt_busy = CHAOS_READ_ONCE(rt_busy_mask);
	u32 idle_avail = trusted_mask8(idle_mask) & allowed & ~rt_busy;

	scx_bpf_put_cpumask(idle_mask);

	if (!mask_allows_all_c0(allowed)) {
		/* Narrow-cpumask tasks: pack BG onto cpu0..1 when allowed, else prev/any idle. */
		if (tier == TIER_BACKGROUND && c->pack_enable) {
			u32 pm = idle_avail & topo_pack_mask;

			if (pm) {
				cpu = claim_prev_or_mask(prev_cpu, pm);
				if (cpu >= 0)
					stat_inc(st, STAT_PACK_HIT);
			}
		}
		if (cpu < 0 && idle_avail)
			cpu = claim_prev_or_mask(prev_cpu, idle_avail);
		goto done;
	}

	/* M8 Zero-IPI Sync Binder Same-Core Direct Handoff (caller sleeps immediately). */
	if ((wake_flags & SCX_WAKE_SYNC) && c->binder_synergy && tctx &&
	    tctx->binder_until_ts && now < tctx->binder_until_ts &&
	    (tctx->binder_flags & BINDER_META_SYNC_T0)) {
		s32 wcpu = (s32)bpf_get_smp_processor_id();
		u32 dhint_b = CHAOS_READ_ONCE(dsq_hint_mask);
		bool w_c1 = is_c1_cpu(wcpu);
		bool cluster_ok = !want_c1 || w_c1;

		if (wcpu >= 0 && wcpu < CHAOS_NR_CPUS && cluster_ok &&
		    ((allowed & ~rt_busy) & (1U << wcpu)) &&
		    !(dhint_b & (w_c1 ? (1U << DSQ_C1_CRIT) : (1U << DSQ_C0_CRIT)))) {
			struct cpu_ctx *wcctx = get_cctx_cpu(wcpu);
			struct task_struct *waker = bpf_get_current_task_btf();

			if (wcctx->sync_streak < 4U && waker && waker != p &&
			    scx_bpf_dsq_nr_queued(SCX_DSQ_LOCAL_ON | wcpu) == 0) {
				wcctx->sync_streak++;
				cpu = wcpu;
				stat_inc(st, STAT_BINDER_HANDOFF);
				stat_inc(st, STAT_WAKE_SYNC_HIT);
				if (w_c1 == is_c1_cpu(prev_cpu))
					stat_inc(st, STAT_L2_HIT);
				goto done;
			}
		}
	}

	/* M20 (Peak B) Causal-DAG same-L2-cluster pre-alignment for predicted downstream Binder/UI. */
	if (tier != TIER_BACKGROUND && bpf_ksym_exists(scx_bpf_chaos_causal_hint)) {
		u64 ch = scx_bpf_chaos_causal_hint((u32)p->tgid);

		if (ch & 1ULL) {
			bool pref_c1 = ((ch >> 1) & 1ULL) != 0;
			u32 pref_idle = idle_avail & (pref_c1 ? topo_c1_mask : topo_c0_mask);

			if (pref_idle) {
				cpu = claim_prev_or_mask(prev_cpu, pref_idle);
				if (cpu >= 0) {
					stat_inc(st, STAT_L2_HIT);
					goto done;
				}
			}
		}
	}

	if (want_c1) {
		u32 c1_idle = idle_avail & topo_c1_mask;

		if (c1_idle) {
			cpu = claim_prev_or_mask(prev_cpu, c1_idle);
			if (cpu >= 0) {
				if (is_c1_cpu(prev_cpu))
					stat_inc(st, STAT_L2_HIT);
				else
					stat_inc(st, STAT_C1_PROMOTE);
			}
		}
		if (cpu < 0)
			cpu = claim_idle_mask(idle_avail & topo_c0_mask);
		/* Bounded SCX_WAKE_SYNC handoff on C1 when all cores busy. */
		{
			u32 dhint1 = CHAOS_READ_ONCE(dsq_hint_mask);

			if (cpu < 0 && (wake_flags & SCX_WAKE_SYNC) && tier != TIER_BACKGROUND &&
			    !(dhint1 & (1U << DSQ_C1_CRIT))) {
				s32 wcpu = (s32)bpf_get_smp_processor_id();

				if (is_c1_cpu(wcpu) && ((allowed & ~rt_busy) & (1U << wcpu))) {
					struct cpu_ctx *wcctx = get_cctx_cpu(wcpu);

					if (dhint1 == 0 || tier == TIER_INTERACTIVE ||
					    wcctx->sync_streak < WAKE_SYNC_STREAK_MAX) {
						struct task_struct *waker = bpf_get_current_task_btf();

						if (waker && waker != p &&
						    scx_bpf_dsq_nr_queued(SCX_DSQ_LOCAL_ON | wcpu) == 0) {
							if (dhint1 != 0)
								wcctx->sync_streak++;
							cpu = wcpu;
							stat_inc(st, STAT_WAKE_SYNC_HIT);
							if (is_c1_cpu(prev_cpu))
								stat_inc(st, STAT_L2_HIT);
						}
					}
				}
			}
		}
	} else {
		bool do_pack = false;
		u32 dhint = CHAOS_READ_ONCE(dsq_hint_mask);

		/* Early SCX_WAKE_SYNC co-location on waker's hot-L1d C0 core to keep siblings in deep PC idle. */
		if ((wake_flags & SCX_WAKE_SYNC) && !(dhint & (1U << DSQ_C0_CRIT))) {
			s32 wcpu = (s32)bpf_get_smp_processor_id();

			if (is_c0_cpu(wcpu) && ((allowed & ~rt_busy) & (1U << wcpu))) {
				struct cpu_ctx *wcctx = get_cctx_cpu(wcpu);

				if (wcctx->sync_streak < WAKE_SYNC_STREAK_MAX &&
				    (tier == TIER_BACKGROUND || tier == TIER_BURST ||
				     (tctx && tctx->util_ewma < 280))) {
					struct task_struct *waker = bpf_get_current_task_btf();
					struct task_ctx *wctx = waker ? get_tctx(waker) : NULL;

					if (waker && waker != p &&
					    (!wctx || wctx->util_ewma < 450) &&
					    scx_bpf_dsq_nr_queued(SCX_DSQ_LOCAL_ON | wcpu) == 0) {
						wcctx->sync_streak++;
						cpu = wcpu;
						stat_inc(st, STAT_WAKE_SYNC_HIT);
						if (is_c0_cpu(prev_cpu))
							stat_inc(st, STAT_L2_HIT);
					}
				}
			}
		}

		if (cpu < 0 && c->pack_enable) {
			const struct chaos_mpc_lut *lut = get_mpc_lut(now);
			u32 pthresh = (lut && lut->pack_util_thresh >= 120U && lut->pack_util_thresh <= 360U)
				      ? (u32)lut->pack_util_thresh : c->pack_util_thresh;

			/* v11.0: branchlessly zero pthresh on active touch so UI helpers spread on C0. */
			pthresh &= -(is_touch_active(now) ^ 1U);
			barrier_var(pthresh);

			if (tier == TIER_BACKGROUND) {
				do_pack = true;
			} else if (pthresh && tier != TIER_INTERACTIVE && tctx &&
				   !(dhint & ((1U << DSQ_C0_CRIT) | (1U << DSQ_C0_NORM)))) {
				if (c->pmu_synergy && task_is_cache_bully(tctx, now)) {
					do_pack = true;
					stat_inc(st, STAT_L2_BULLY_ISOL);
				} else if (tctx->util_ewma < pthresh) {
					do_pack = true;
				}
			}
		}

		if (do_pack) {
			u32 pm = idle_avail & topo_pack_mask;

			if (pm) {
				/* Consolidate onto lowest pack core (cpu0) so cpu1 stays in deep PC idle. */
				cpu = claim_idle_mask(pm);
				if (cpu >= 0) {
					stat_inc(st, STAT_PACK_HIT);
					if (is_c0_cpu(prev_cpu))
						stat_inc(st, STAT_L2_HIT);
				}
			}
		}

		if (cpu < 0) {
			u32 c0_idle = idle_avail & topo_c0_mask;

			if (c0_idle) {
				cpu = claim_prev_or_mask(prev_cpu, c0_idle);
				if (cpu >= 0 && is_c0_cpu(prev_cpu))
					stat_inc(st, STAT_L2_HIT);
			}
		}

		/* C0 busy: bounded SCX_WAKE_SYNC local handoff on waker CPU. */
		if (cpu < 0 && (wake_flags & SCX_WAKE_SYNC) && tier != TIER_BACKGROUND &&
		    !(dhint & (1U << DSQ_C0_CRIT))) {
			s32 wcpu = (s32)bpf_get_smp_processor_id();

			if (is_c0_cpu(wcpu) && ((allowed & ~rt_busy) & (1U << wcpu))) {
				struct cpu_ctx *wcctx = get_cctx_cpu(wcpu);

				if (dhint == 0 || tier == TIER_INTERACTIVE ||
				    wcctx->sync_streak < WAKE_SYNC_STREAK_MAX) {
					struct task_struct *waker = bpf_get_current_task_btf();

					if (waker && waker != p &&
					    scx_bpf_dsq_nr_queued(SCX_DSQ_LOCAL_ON | wcpu) == 0) {
						if (dhint != 0)
							wcctx->sync_streak++;
						cpu = wcpu;
						stat_inc(st, STAT_WAKE_SYNC_HIT);
						if (is_c0_cpu(prev_cpu))
							stat_inc(st, STAT_L2_HIT);
					}
				}
			}
		}

		/* Overflow to idle C1 only on real C0 backlog (prefer C0 T3 preemption for T0). */
		if (cpu < 0 && tier != TIER_BACKGROUND && c->c1_overflow_t0 &&
		    (idle_avail & topo_c1_mask)) {
			u32 t3_c0 = CHAOS_READ_ONCE(cpu_t3_mask) & topo_c0_mask &
				    allowed & ~rt_busy;
			bool prefer_c0_preempt = (tier == TIER_INTERACTIVE &&
						  task_is_t0_preempt(c, tctx, now) && t3_c0 != 0);

			if (!prefer_c0_preempt &&
			    (((dhint & (1U << DSQ_C0_CRIT)) &&
			      scx_bpf_dsq_nr_queued(DSQ_C0_CRIT) >= (tier == TIER_INTERACTIVE ? 1 : 2)) ||
			     ((dhint & (1U << DSQ_C0_NORM)) &&
			      scx_bpf_dsq_nr_queued(DSQ_C0_NORM) >= 2) ||
			     (tier == TIER_INTERACTIVE && is_game_active(now) &&
			      tctx && tctx->util_ewma >= 350))) {
				cpu = claim_idle_mask(idle_avail & topo_c1_mask);
				if (cpu >= 0)
					stat_inc(st, STAT_C1_PROMOTE);
			}
		}
	}

done:
	if (cpu >= 0) {
		bool heavy_game = tctx && tctx->vendor_heavy && is_game_active(now);
		u64 sl = slice_for_task(c, tier, is_c1_cpu(cpu), heavy_game);

		if (tier == TIER_BACKGROUND && tctx && tctx->l2_bully)
			sl >>= 1;
		if (tctx)
			tctx->enq_ts = now;
		stat_inc(st, STAT_LOCAL_FAST);
		stat_inc_tier(st, tier);
		scx_bpf_dsq_insert(p, SCX_DSQ_LOCAL, sl, 0);
		if (is_c1_cpu(cpu) &&
		    (CHAOS_READ_ONCE(cpu_nohz_inf_mask) & (1U << (cpu & 7))))
			kick_nohz_inf_mask(1U << (cpu & 7), topo_c1_mask);
		return cpu;
	}

	return prev_cpu;
}

/* O(1) idle kick in @range_mask using single-load bitmasks. */
static __always_inline bool kick_idle_mask(u32 allowed, u32 range_mask)
{
	const struct cpumask *idle_mask = scx_bpf_get_idle_cpumask();
	u32 cand;

	if (!idle_mask)
		return false;
	cand = trusted_mask8(idle_mask) & allowed & range_mask & ~CHAOS_READ_ONCE(rt_busy_mask);
	scx_bpf_put_cpumask(idle_mask);

	if (cand) {
		scx_bpf_kick_cpu(first_bit8(cand), SCX_KICK_IDLE);
		return true;
	}
	return false;
}

/* O(1) Tier 3 preemption in @range_mask (atomic bit-claim). */
static __always_inline bool preempt_t3_mask(u32 allowed, u32 range_mask)
{
	u32 t3 = CHAOS_READ_ONCE(cpu_t3_mask);

	if (!t3)
		return false;
	s32 cur_cpu = (s32)bpf_get_smp_processor_id();
	u32 avail = CHAOS_READ_ONCE(online_mask) & ~CHAOS_READ_ONCE(rt_busy_mask) &
		    allowed & range_mask;

	if (cur_cpu >= 0 && cur_cpu < CHAOS_NR_CPUS)
		avail &= ~(1U << cur_cpu);

	u32 cand = t3 & avail;

	if (!cand)
		return false;
	s32 victim = first_bit8(cand);

	if (__sync_fetch_and_and(&cpu_t3_mask, ~(1U << victim)) & (1U << victim)) {
		stat_inc(get_stats(), STAT_T0_PREEMPT);
		scx_bpf_kick_cpu(victim, SCX_KICK_PREEMPT);
		return true;
	}
	return false;
}

/* Record dsq_enq_ts before hint bit to cover deferred direct_dispatch(). */
static __always_inline void dsq_mark_nonempty(u32 id, u64 now)
{
	CHAOS_WRITE_ONCE(dsq_enq_ts[id & 7U], now ? now : 1ULL);
	__sync_fetch_and_or(&dsq_hint_mask, 1U << id);
}

/* Empty-skipping DSQ consumer with 500 us direct_dispatch grace + Dekker re-check. */
static __always_inline bool dsq_try_consume(u32 id, u64 now)
{
	u32 idx = id & 7U;
	u32 bit = 1U << id;

	if (!(CHAOS_READ_ONCE(dsq_hint_mask) & bit))
		return false;
	if (scx_bpf_dsq_move_to_local(id))
		return true;
	if (scx_bpf_dsq_nr_queued(id) == 0) {
		u64 lts = CHAOS_READ_ONCE(dsq_enq_ts[idx]);

		if (lts && now > lts && (now - lts) >= 500000ULL) {
			__sync_fetch_and_and(&dsq_hint_mask, ~bit);
			if (unlikely(scx_bpf_dsq_nr_queued(id) > 0 ||
				     CHAOS_READ_ONCE(dsq_enq_ts[idx]) != lts)) {
				__sync_fetch_and_or(&dsq_hint_mask, bit);
				return scx_bpf_dsq_move_to_local(id);
			}
		}
	}
	return false;
}

void BPF_STRUCT_OPS(chaos_enqueue, struct task_struct *p, u64 enq_flags)
{
	const struct chaos_cfg *c = get_cfg();

	if (unlikely(!c)) {
		scx_bpf_dsq_insert(p, SCX_DSQ_GLOBAL, SCX_SLICE_DFL, enq_flags);
		return;
	}
	struct chaos_stats *st = get_stats();
	struct task_ctx *tctx = get_tctx(p);
	u64 now = bpf_ktime_get_ns();
	u32 allowed = get_allowed_mask(p, tctx);
	u8 tier = TIER_NORMAL;
	bool want_c1 = false;
	u32 umin = 0, umax = 1024;

	/* Reuse fresh select_cpu() classification within 50 us (zero double work). */
	if ((enq_flags & SCX_ENQ_WAKEUP) && tctx && tctx->eval_ts &&
	    now >= tctx->eval_ts && (now - tctx->eval_ts) < EVAL_DEDUP_TTL_NS) {
		tier = tctx->tier;
		want_c1 = tctx->last_want_c1 != 0;
		umin = tctx->uclamp_min;
		umax = tctx->uclamp_max ? tctx->uclamp_max : 1024;
	} else {
		eval_task(p, tctx, c, st, allowed, now, (enq_flags & SCX_ENQ_WAKEUP) != 0,
			  &tier, &want_c1, &umin, &umax);
	}
	if (tctx)
		tctx->enq_ts = now;
	stat_inc_tier(st, tier);

	bool heavy_game = tctx && tctx->vendor_heavy && is_game_active(now);

	/* Per-CPU pinned task fast path -> SCX_DSQ_LOCAL. */
	if (p->nr_cpus_allowed == 1 && !(enq_flags & SCX_ENQ_REENQ)) {
		s32 tcpu = scx_bpf_task_cpu(p);

		if (tcpu >= 0 && tcpu < CHAOS_NR_CPUS && allowed == (1U << tcpu)) {
			stat_inc(st, STAT_PINNED_LOCAL);
			scx_bpf_dsq_insert(p, SCX_DSQ_LOCAL,
					   slice_for_task(c, tier, is_c1_cpu(tcpu), heavy_game),
					   enq_flags);
			if (is_c1_cpu(tcpu))
				kick_nohz_inf_mask(1U << tcpu, topo_c1_mask);
			return;
		}
	}

	/* Multi-CPU narrow-cpumask guard (e.g. cpuset 1-5 / 0-3): safe DSQ_FALLBACK*. */
	if (!mask_allows_all_c0(allowed)) {
		if (tier == TIER_BACKGROUND) {
			stat_inc(st, STAT_ENQ_FALLBACK_BG);
			scx_bpf_dsq_insert(p, DSQ_FALLBACK_BG,
					   slice_for_task(c, tier, false, false), enq_flags);
			dsq_mark_nonempty(DSQ_FALLBACK_BG, now);
			if ((!c->pack_enable || !kick_idle_mask(allowed, topo_pack_mask)) &&
			    !kick_idle_mask(allowed, 0xffU))
				kick_nohz_inf_mask(allowed, topo_c1_mask);
		} else {
			stat_inc(st, STAT_ENQ_FALLBACK);
			scx_bpf_dsq_insert(p, DSQ_FALLBACK,
					   slice_for_task(c, tier, false, heavy_game), enq_flags);
			dsq_mark_nonempty(DSQ_FALLBACK, now);
			if (!kick_idle_mask(allowed, 0xffU))
				kick_nohz_inf_mask(allowed, topo_c1_mask);
		}
		return;
	}

	/* Anti-C1-pileup: steer excess heavy threads to C0 when DSQ_C1_CRIT is queued. */
	if (want_c1 && mask_allows_all_c1(allowed)) {
		if (CHAOS_READ_ONCE(dsq_hint_mask) & (1U << DSQ_C1_CRIT)) {
			s32 c1_q = scx_bpf_dsq_nr_queued(DSQ_C1_CRIT);
			s32 pileup_lim = is_game_active(now) ? 1 : 2;

			if (c1_q >= pileup_lim) {
				stat_inc(st, STAT_C1_ANTI_PILEUP);
				want_c1 = false;
			}
		}
	}

	if (want_c1 && mask_allows_all_c1(allowed)) {
		u64 vnow = CHAOS_READ_ONCE(vtime_c1);
		u64 vtime = tctx ? tctx->vtime : vnow;
		u64 min_vt = vnow > VTIME_MAX_LAG_NS ? vnow - VTIME_MAX_LAG_NS : 0;
		u64 max_vt = vnow + VTIME_MAX_LAG_NS;

		if (time_before(vtime, min_vt))
			vtime = min_vt;
		else if (time_after(vtime, max_vt))
			vtime = max_vt;
		if (tctx)
			tctx->vtime = vtime;

		if (tier == TIER_INTERACTIVE) {
			if (vtime > VTIME_T0_CREDIT_NS)
				vtime -= VTIME_T0_CREDIT_NS;
			stat_inc(st, STAT_ENQ_C1_CRIT);
			scx_bpf_dsq_insert_vtime(p, DSQ_C1_CRIT,
						 slice_for_task(c, tier, true, heavy_game),
						 vtime, enq_flags);
			dsq_mark_nonempty(DSQ_C1_CRIT, now);
		} else {
			if (tier == TIER_BURST && vtime > VTIME_T1_CREDIT_NS)
				vtime -= VTIME_T1_CREDIT_NS;
			stat_inc(st, STAT_ENQ_C1_NORM);
			scx_bpf_dsq_insert_vtime(p, DSQ_C1_NORM,
						 slice_for_task(c, tier, true, heavy_game),
						 vtime, enq_flags);
			dsq_mark_nonempty(DSQ_C1_NORM, now);
		}
		if (!kick_idle_mask(allowed, topo_c1_mask) &&
		    !kick_nohz_inf_mask(allowed, topo_c1_mask) &&
		    tier == TIER_INTERACTIVE && task_is_t0_preempt(c, tctx, now))
			preempt_t3_mask(allowed, topo_c1_mask);
		return;
	}

	/* Default: Cluster 0 (6x Perf, shared 12 MiB L2). */
	{
		u64 vnow = CHAOS_READ_ONCE(vtime_c0);
		u64 vtime = tctx ? tctx->vtime : vnow;
		u64 min_vt = vnow > VTIME_MAX_LAG_NS ? vnow - VTIME_MAX_LAG_NS : 0;
		u64 max_vt = vnow + VTIME_MAX_LAG_NS;

		if (time_before(vtime, min_vt))
			vtime = min_vt;
		else if (time_after(vtime, max_vt))
			vtime = max_vt;
		if (tctx)
			tctx->vtime = vtime;

		if (tier == TIER_INTERACTIVE) {
			if (vtime > VTIME_T0_CREDIT_NS)
				vtime -= VTIME_T0_CREDIT_NS;
			stat_inc(st, STAT_ENQ_C0_CRIT);
			scx_bpf_dsq_insert_vtime(p, DSQ_C0_CRIT,
						 slice_for_task(c, tier, false, heavy_game),
						 vtime, enq_flags);
			dsq_mark_nonempty(DSQ_C0_CRIT, now);
			if (!kick_idle_mask(allowed, topo_c0_mask) &&
			    task_is_t0_preempt(c, tctx, now))
				preempt_t3_mask(allowed, topo_c0_mask);
		} else if (tier == TIER_BACKGROUND) {
			u64 bg_sl = slice_for_task(c, tier, false, false);

			if (tctx && tctx->l2_bully)
				bg_sl >>= 1;
			stat_inc(st, STAT_ENQ_C0_BG);
			scx_bpf_dsq_insert_vtime(p, DSQ_C0_BG, bg_sl, vtime, enq_flags);
			dsq_mark_nonempty(DSQ_C0_BG, now);
			if (!c->pack_enable ||
			    scx_bpf_dsq_nr_queued(DSQ_C0_BG) >= 3 ||
			    !kick_idle_mask(allowed, topo_pack_mask))
				kick_idle_mask(allowed, topo_c0_mask);
		} else {
			if (tier == TIER_BURST && vtime > VTIME_T1_CREDIT_NS)
				vtime -= VTIME_T1_CREDIT_NS;
			stat_inc(st, STAT_ENQ_C0_NORM);
			scx_bpf_dsq_insert_vtime(p, DSQ_C0_NORM,
						 slice_for_task(c, tier, false, heavy_game),
						 vtime, enq_flags);
			dsq_mark_nonempty(DSQ_C0_NORM, now);
			kick_idle_mask(allowed, topo_c0_mask);
		}
		if (unlikely((CHAOS_READ_ONCE(online_mask) & topo_c0_mask) == 0))
			kick_nohz_inf_mask(allowed, topo_c1_mask);
	}
}

static __always_inline bool c0_has_idle_cpu(void)
{
	const struct cpumask *idle_mask = scx_bpf_get_idle_cpumask();
	bool found;

	if (!idle_mask)
		return false;
	found = (trusted_mask8(idle_mask) & topo_c0_mask & ~CHAOS_READ_ONCE(rt_busy_mask)) != 0;
	scx_bpf_put_cpumask(idle_mask);
	return found;
}

void BPF_STRUCT_OPS(chaos_dispatch, s32 cpu, struct task_struct *prev)
{
	struct cpu_ctx *cctx = get_cctx_cpu(cpu);
	struct chaos_stats *st = get_stats();
	u32 dhint = CHAOS_READ_ONCE(dsq_hint_mask);

	/* Reset bounded SCX_WAKE_SYNC budget whenever CPU enters dispatch(). */
	cctx->sync_streak = 0;

	/* Ultra-fast empty path (~89% of daily UI dispatches): zero rhashtable lookups! */
	if (likely(!dhint)) {
		u32 bit = 1U << (cpu & 7);

		if (likely(cctx->last_perf == 0 && cctx->cur_tier == 0 &&
			   cctx->is_busy == 0 && cctx->last_idle_ts != 0 &&
			   !(CHAOS_READ_ONCE(cpu_flush_mask) & bit)))
			return;
		drop_cpuperf_idle(cpu, cctx, st, bpf_ktime_get_ns());
		return;
	}

	u64 now = bpf_ktime_get_ns();

	u32 seq = cctx->disp_seq++;

	if (is_c1_cpu(cpu)) {
		const struct chaos_mpc_lut *dlut = get_mpc_lut(now);
		bool c1_sanc = is_game_active(now) ||
			       (dlut && (dlut->flags & CHAOS_MPC_F_C1_SANCTUARY));

		/* M18: Dynamic C1 sanctuary skips periodic BG pull while game/T0 pressure active. */
		if (!c1_sanc && (seq & 7) == 0 && dsq_try_consume(DSQ_FALLBACK_BG, now))
			return;
		if ((seq & 7) == 4 && dsq_try_consume(DSQ_C1_NORM, now))
			return;

		if (dsq_try_consume(DSQ_C1_CRIT, now))
			return;
		if (dsq_try_consume(DSQ_C1_NORM, now))
			return;
		if (dsq_try_consume(DSQ_FALLBACK, now))
			return;

		if ((dhint & ((1U << DSQ_C0_CRIT) | (1U << DSQ_C0_NORM))) &&
		    !c0_has_idle_cpu()) {
			const struct chaos_cfg *c = get_cfg();

			if (c && c->c1_overflow_t0 &&
			    (is_game_active(now) || scx_bpf_dsq_nr_queued(DSQ_C0_CRIT) >= 2) &&
			    dsq_try_consume(DSQ_C0_CRIT, now)) {
				stat_inc(st, STAT_C1_STEAL);
				return;
			}

			if (dhint & (1U << DSQ_C0_NORM)) {
				s32 c0_norm_nr = scx_bpf_dsq_nr_queued(DSQ_C0_NORM);
				s32 steal_min = c1_sanc ? 4 : 2;

				if (c0_norm_nr > 0) {
					if (c1_sanc) {
						/* Keep C1 12 MiB L2 & tickless Prime pure for game/T0 threads. */
						steal_min = 4;
					} else if (c->profile_id == PROFILE_AUTO) {
						if (c->use_vendor_hints) {
							u64 fhint1 = read_vendor_frame_hint(cpu, cctx, 1,
											    now);
							u32 fputil1 = (u32)(fhint1 & 0xffffU);
							u32 fpref1 = (u32)((fhint1 >> 32) & 0xffffU);

							if ((fpref1 & CHAOS_FBG_GRP_CRIT_MASK) &&
							    fputil1 >= 420)
								steal_min = 1;
						}
					} else if (c->c1_overflow_t0) {
						steal_min = 0;
					}
					if (c0_norm_nr > steal_min &&
					    dsq_try_consume(DSQ_C0_NORM, now)) {
						stat_inc(st, STAT_C1_STEAL);
						return;
					}
				} else {
					u64 lts = CHAOS_READ_ONCE(dsq_enq_ts[DSQ_C0_NORM]);

					if (lts && now > lts && (now - lts) >= 500000ULL) {
						__sync_fetch_and_and(&dsq_hint_mask, ~(1U << DSQ_C0_NORM));
						if (unlikely(scx_bpf_dsq_nr_queued(DSQ_C0_NORM) > 0 ||
							     CHAOS_READ_ONCE(dsq_enq_ts[DSQ_C0_NORM]) != lts))
							__sync_fetch_and_or(&dsq_hint_mask, 1U << DSQ_C0_NORM);
					}
				}
			}
		}

		if (dsq_try_consume(DSQ_FALLBACK_BG, now))
			return;
		if ((CHAOS_READ_ONCE(online_mask) & topo_c0_mask) == 0) {
			if (dsq_try_consume(DSQ_C0_CRIT, now))
				return;
			if (dsq_try_consume(DSQ_C0_NORM, now))
				return;
			if (dsq_try_consume(DSQ_C0_BG, now))
				return;
		}

		drop_cpuperf_idle(cpu, cctx, st, now);
		return;
	}

	/* Cluster 0 (cpu0..5) starvation-free fair slots (O(1) bitmask gated). */
	if ((seq & 15) == 0 && dsq_try_consume(DSQ_FALLBACK_BG, now))
		return;
	if ((seq & 15) == 8 && dsq_try_consume(DSQ_C0_BG, now))
		return;
	if ((seq & 7) == 3 && dsq_try_consume(DSQ_FALLBACK, now))
		return;
	if ((seq & 7) == 6 && dsq_try_consume(DSQ_C0_NORM, now))
		return;

	if (dsq_try_consume(DSQ_C0_CRIT, now))
		return;
	if (dsq_try_consume(DSQ_C0_NORM, now))
		return;
	if (dsq_try_consume(DSQ_FALLBACK, now))
		return;
	if (dsq_try_consume(DSQ_C0_BG, now))
		return;
	if (dsq_try_consume(DSQ_FALLBACK_BG, now))
		return;
	if (dsq_try_consume(DSQ_C1_CRIT, now))
		return;
	if (dsq_try_consume(DSQ_C1_NORM, now))
		return;

	drop_cpuperf_idle(cpu, cctx, st, now);
}

static __always_inline void maybe_emit_soc_hint(const struct task_struct *p,
						const struct task_ctx *tctx,
						struct cpu_ctx *cctx,
						const struct chaos_cfg *c,
						u64 now, u32 mclass,
						bool emit_gpu_ctrl)
{
	if (!bpf_ksym_exists(scx_bpf_chaos_soc_hint) || !cctx || !tctx)
		return;
	if (cctx->last_soc_ts && now > cctx->last_soc_ts &&
	    (now - cctx->last_soc_ts) < CHAOS_SOC_HINT_MIN_NS)
		return;

	{
		const struct chaos_mpc_lut *lut = get_mpc_lut(now);
		u32 mpc_ddr = 0U, mpc_llcc = 0U, bus_flags = 0U;
		bool vsync_urgent = c->vsync_synergy &&
				    (tctx->tier == TIER_INTERACTIVE || tctx->vendor_heavy) &&
				    vsync_deadline_urgent(now);

		if (lut) {
			u32 d = lut->soc_ddr_floor_pct;
			u32 l = lut->llcc_boost;

			mpc_ddr = d <= 90U ? d : 0U;
			mpc_llcc = l <= 2U ? l : 0U;
			bus_flags = lut->flags;
			if (emit_gpu_ctrl && bpf_ksym_exists(scx_bpf_chaos_gpu_ctrl)) {
				cctx->last_soc_ts = now;
				scx_bpf_chaos_gpu_ctrl(lut->gpu_min_mhz, lut->gpu_max_mhz,
						       lut->gpu_headroom_pct,
						       CHAOS_READ_ONCE(g_vsync.period_ns),
						       CHAOS_READ_ONCE(g_vsync.last_vsync_ns));
			}
		}
		/* Pure zero-branch bit-twiddling (BPF ISA lacks cmov/cset): 1 verifier path! */
		u32 mc = mclass & 3U;
		u32 tier_u = (u32)(tctx->tier & 3U);
		u32 is_t0_tier = (tier_u - 1U) >> 31;
		u32 is_t0 = is_t0_tier & (u32)(tctx->t0_direct & 1U);
		u32 not_bg = (((tier_u ^ TIER_BACKGROUND) + 3U) >> 2);
		u32 v_hot = (u32)(tctx->vendor_hot & 1U);
		u32 v_hvy = (u32)(tctx->vendor_heavy & 1U);
		u32 uw = tctx->util_ewma & 0xfffU;
		u32 u_520 = (519U - uw) >> 31;
		u32 u_760 = (759U - uw) >> 31;
		u32 gb = ((mc ^ CHAOS_MCLASS_GPU) - 1U) >> 31;
		u32 mw = ((mc ^ CHAOS_MCLASS_MEMWALL) - 1U) >> 31;
		u32 vu = (u32)vsync_urgent & 1U;
		u32 tu = is_touch_active(now);
		u32 l2b = (u32)(tctx->l2_bully & 1U) & is_t0_tier;
		u32 d_50 = (49U - mpc_ddr) >> 31;
		u32 l_nz = (0U - mpc_llcc) >> 31;
		u32 bus_gate = (bus_flags >> 6) & 1U;
		u32 need_kgsl = gb | vu | (tu & is_t0_tier) | (v_hvy & u_520);
		u32 need_dcvs = bus_gate | mw | vu | d_50;
		u32 need_fgate = vu | (is_t0 & (v_hot | v_hvy | gb));
		u32 need_llcc = mw | l_nz | l2b;
		u32 flags = (-(is_t0) & CHAOS_SOC_EN_ADIOS) |
			    (-(need_kgsl) & CHAOS_SOC_EN_KGSL) |
			    (-(need_dcvs) & CHAOS_SOC_EN_DCVS) |
			    (-(need_fgate) & CHAOS_SOC_EN_FRAME_GATE) |
			    (-(need_llcc) & CHAOS_SOC_EN_LLCC);

		/* Branchless 7/8 duty-cycle guard (235ms on, 33.5ms open breath). */
		flags &= ~((((u32)(now >> 25) & 7U) + 1U) & CHAOS_SOC_EN_FRAME_GATE);
		if (flags) {
			u32 kgsl_lvl = 1U + (gb | vu);
			u32 llcc_lvl = mpc_llcc | (l_nz ^ 1U);
			u32 gpu_boost = (-(need_kgsl) & kgsl_lvl) |
					(-((need_kgsl ^ 1U) & need_llcc) & llcc_lvl);
			/* M18: when MPC publishes 4-rail bus gate, send packed discrete OPP + ceiling word
			 * (ext.c suppresses redundant irq_work when unchanged, keeping C1 IPI5 quiet). */
			u32 ddr_idx = (bus_flags >> 8) & 0xfU;
			u32 llcc_idx = (bus_flags >> 12) & 0xfU;
			u32 ddr_ceil = (bus_flags >> 16) & 0xfU;
			u32 llcc_ceil = (bus_flags >> 20) & 0xfU;
			u32 react_bump = not_bg & (mw | vu);
			u32 di_eff = (-(not_bg) & ddr_idx) + react_bump;
			u32 li_eff = (-(not_bg) & llcc_idx) + react_bump;
			u32 di_hi = (7U - di_eff) >> 31;
			u32 li_hi = (5U - li_eff) >> 31;
			di_eff = (-(di_hi) & 8U) | (-(di_hi ^ 1U) & di_eff);
			li_eff = (-(li_hi) & 6U) | (-(li_hi ^ 1U) & li_eff);
			/* Ensure ceiling never sits below fast-path reactive boost target (or 3686MHz on touch). */
			u32 ceil_lt = ((ddr_ceil - 1U) >> 31) ^ 1U;
			u32 need_lift = ceil_lt & ((ddr_ceil - (di_eff + 1U)) >> 31);
			u32 dc_eff = (-(need_lift) & (di_eff + 1U)) | (-(need_lift ^ 1U) & ddr_ceil);
			u32 touch_lift = tu & not_bg & ceil_lt & ((dc_eff - 8U) >> 31);
			dc_eff = (-(touch_lift) & 8U) | (-(touch_lift ^ 1U) & dc_eff);
			u32 packed_bus = CHAOS_DCVS_PACK_FLAG | CHAOS_DCVS_PACK_GATE |
					 (di_eff & 0xfU) | ((li_eff & 0xfU) << 4) |
					 ((dc_eff & 0xfU) << 8) | ((llcc_ceil & 0xfU) << 12);

			u32 ddr_base = 35U + (-(u_760 | vu) & 15U);
			u32 m_gt_b = (ddr_base - mpc_ddr) >> 31;
			u32 ddr_max = (-(m_gt_b) & mpc_ddr) | (-(m_gt_b ^ 1U) & ddr_base);
			u32 ddr_legacy = -(need_dcvs) & ddr_max;
			u32 ddr_arg = (-(bus_gate) & packed_bus) | (-(bus_gate ^ 1U) & ddr_legacy);
			u32 t0_tgid = -(is_t0) & (u32)p->tgid;

			cctx->last_soc_ts = now;
			scx_bpf_chaos_soc_hint(flags, gpu_boost, ddr_arg, t0_tgid);
		}
	}
}

void BPF_STRUCT_OPS(chaos_running, struct task_struct *p)
{
	const struct chaos_cfg *c = get_cfg();
	struct chaos_stats *st = get_stats();
	s32 cpu = scx_bpf_task_cpu(p);
	u64 now = bpf_ktime_get_ns();
	struct task_ctx *tctx = get_tctx(p);
	struct cpu_ctx *cctx;

	if (unlikely(!c) || cpu < 0 || cpu >= CHAOS_NR_CPUS)
		return;
	cctx = get_cctx_cpu(cpu);
	u32 umin = p->uclamp[0].active ? p->uclamp[0].value
				       : (tctx ? tctx->uclamp_min : 0);
	u32 umax = p->uclamp[1].active ? p->uclamp[1].value
				       : (tctx && tctx->uclamp_max ? tctx->uclamp_max : 1024);

	if (umin > 1024)
		umin = 1024;
	if (umax == 0 || umax > 1024)
		umax = 1024;
	if (c->binder_synergy && tctx && tctx->binder_until_ts &&
	    now < tctx->binder_until_ts &&
	    (tctx->binder_flags & BINDER_META_SYNC_T0) &&
	    tctx->binder_uclamp > umin)
		umin = tctx->binder_uclamp;
	barrier_var(umin);

	set_cpu_tier_mask(cpu, cctx, tctx ? tctx->tier : TIER_NORMAL);

	/* Decay per-CPU EWMA across idle gap and mark CPU busy. */
	{
		u64 idle_ts = cctx->last_idle_ts;

		if (!cctx->is_busy && idle_ts && now > idle_ts) {
			u64 idle_ns = now - idle_ts;

			if (idle_ns >= UTIL_WINDOW_NS * 2)
				cctx->util_ewma = 0;
			else if (idle_ns >= UTIL_WINDOW_NS)
				cctx->util_ewma >>= 2;
			else if (idle_ns >= (UTIL_WINDOW_NS >> 1))
				cctx->util_ewma >>= 1;

			if (cctx->win_start_ns && now > cctx->win_start_ns &&
			    (now - cctx->win_start_ns) >= UTIL_WINDOW_NS) {
				cctx->win_start_ns = now;
				cctx->busy_ns = 0;
			}
		}
		cctx->last_idle_ts = 0;
		if (!cctx->win_start_ns)
			cctx->win_start_ns = now;
		cctx->last_busy_ts = now;
		if (!cctx->is_busy) {
			cctx->is_busy = 1;
			__sync_fetch_and_or(&cpu_busy_mask, 1U << (cpu & 7));
		}
	}

	if (tctx) {
		u8 cur_cluster = is_c1_cpu(cpu) ? 1 : 0;

		if (cur_cluster == 1) {
			if (time_before(CHAOS_READ_ONCE(vtime_c1), tctx->vtime))
				CHAOS_WRITE_ONCE(vtime_c1, tctx->vtime);
		} else {
			if (time_before(CHAOS_READ_ONCE(vtime_c0), tctx->vtime))
				CHAOS_WRITE_ONCE(vtime_c0, tctx->vtime);
		}

		/* Decay per-task util_ewma before C1-stay latching and DVFS. */
		decay_task_util(tctx, now);

		if (cur_cluster == 1 && tctx->last_cluster == 0 &&
		    (tctx->util_ewma >= c->c1_demote_util ||
		     umin >= c->c1_promote_uclamp))
			tctx->c1_enter_ts = now;
		tctx->last_cluster = cur_cluster;
		tctx->last_run_ts = now;

		if (tctx->enq_ts && now > tctx->enq_ts) {
			if (tctx->tier == TIER_INTERACTIVE)
				record_t0_latency(st, now - tctx->enq_ts);
			tctx->enq_ts = 0;
		}
		/* M17: Grant SCX_SLICE_INF on solo settled Prime tasks so NO_HZ_FULL halts 250Hz ticks.
		 * Branchless + barrier_var() before update_cpuperf(): zero cpu/umin range split & zero live-reg leak. */
		{
			u32 cbit = 1U << (cpu & 7);
			u32 is_c1 = ((u32)(cpu - 6) >> 31) ^ 1U;
			u32 not_bg = (((u32)(tctx->tier & 3U) ^ TIER_BACKGROUND) + 3U) >> 2;
			u32 not_kt = ((p->flags & CHAOS_PF_KTHREAD) - 1U) >> 31;
			u32 u_hi = (579U - (u32)(tctx->util_ewma & 0xfffU)) >> 31;
			u32 v_hvy = (u32)(tctx->vendor_heavy & 1U);
			u32 cp = c->c1_promote_uclamp & 0xfffU;
			u32 um_hi = (((umin & 0xfffU) - cp) >> 31) ^ 1U;
			u32 r_hi = (u32)((2999999ULL - (tctx->run_avg_ns & 0x3fffffffULL)) >> 63);
			u32 want_inf = is_c1 & not_bg & not_kt & (u_hi | v_hvy | um_hi | r_hi);

			barrier_var(want_inf);
			if (want_inf) {
				u32 c1_comp = (1U << DSQ_C1_CRIT) | (1U << DSQ_C1_NORM) |
					      (1U << DSQ_FALLBACK) | (1U << DSQ_FALLBACK_BG);

				/* Dekker: publish bit BEFORE checking competing DSQs/local queue. */
				__sync_fetch_and_or(&cpu_nohz_inf_mask, cbit);
				if (!(CHAOS_READ_ONCE(dsq_hint_mask) & c1_comp) &&
				    scx_bpf_dsq_nr_queued(SCX_DSQ_LOCAL_ON | cpu) == 0) {
					p->scx.slice = SCX_SLICE_INF;
					stat_inc(st, STAT_NOHZ_INF);
				} else {
					__sync_fetch_and_and(&cpu_nohz_inf_mask, ~cbit);
					if (p->scx.slice == SCX_SLICE_INF)
						p->scx.slice = (u64)c->slice_c1_us * 1000ULL;
				}
			} else if (unlikely(p->scx.slice == SCX_SLICE_INF)) {
				__sync_fetch_and_and(&cpu_nohz_inf_mask, ~cbit);
				p->scx.slice = (u64)c->slice_c1_us * 1000ULL;
			}
		}
		{
			bool frame_elig = (tctx->vendor_hot != 0) || (umin > 0) ||
					  (tctx->lat_sens != 0 && tctx->t0_direct != 0);
			u32 mclass = CHAOS_MCLASS_BALANCED;

			if (c->gpu_synergy && task_is_gpu_bound(tctx, now))
				mclass = CHAOS_MCLASS_GPU;
			else if (c->pmu_synergy && tctx->util_ewma >= 320U &&
				 task_is_pmu_memwall(tctx, now))
				mclass = CHAOS_MCLASS_MEMWALL;
			else if (c->pmu_synergy && tctx->pmu_samples >= 3 &&
				 tctx->pmu_ts && now > tctx->pmu_ts &&
				 (now - tctx->pmu_ts) < 200000000ULL &&
				 tctx->ipc_ewma_x100 >= 185U && tctx->mem_stall_pct <= 22U)
				mclass = CHAOS_MCLASS_COMPUTE;

			barrier_var(frame_elig);
			barrier_var(mclass);
			update_cpuperf(cpu, c, cctx, st, now, tctx->util_ewma, umin, umax,
				       tctx->tier, frame_elig, mclass, true);
			maybe_emit_soc_hint(p, tctx, cctx, c, now, mclass, false);
		}
	} else {
		if (unlikely(p->scx.slice == SCX_SLICE_INF)) {
			__sync_fetch_and_and(&cpu_nohz_inf_mask, ~(1U << (cpu & 7)));
			p->scx.slice = (u64)c->slice_c1_us * 1000ULL;
		}
		update_cpuperf(cpu, c, cctx, st, now, 64, umin, umax, TIER_NORMAL, umin > 0,
			       CHAOS_MCLASS_BALANCED, false);
	}
}

void BPF_STRUCT_OPS(chaos_stopping, struct task_struct *p, bool runnable)
{
	s32 cpu = scx_bpf_task_cpu(p);
	u64 now = bpf_ktime_get_ns();
	struct task_ctx *tctx = get_tctx(p);
	struct cpu_ctx *cctx = get_cctx_cpu(cpu);
	u64 dur = 0;

	if (is_c1_cpu(cpu) && (CHAOS_READ_ONCE(cpu_nohz_inf_mask) & (1U << (cpu & 7))))
		__sync_fetch_and_and(&cpu_nohz_inf_mask, ~(1U << (cpu & 7)));
	set_cpu_tier_mask(cpu, cctx, 0);
	cctx_account_busy(cctx, cpu, now, true, false);

	if (tctx && tctx->last_run_ts && now > tctx->last_run_ts) {
		u64 raw_dur = now - tctx->last_run_ts;
		u64 win_dur = raw_dur > 2000000000ULL ? MAX_DUR_CLAMP_NS : raw_dur;

		dur = raw_dur > MAX_DUR_CLAMP_NS ? MAX_DUR_CLAMP_NS : raw_dur;

		tctx->run_avg_ns = tctx->run_avg_ns
			? (tctx->run_avg_ns * 3 + dur) >> 2
			: dur;

		if (!tctx->win_start_ns || now < tctx->win_start_ns) {
			tctx->win_start_ns = now - win_dur;
			tctx->win_busy_ns = win_dur;
		} else {
			tctx->win_busy_ns += win_dur;
			u64 elapsed = now - tctx->win_start_ns;

			if (elapsed >= UTIL_WINDOW_NS) {
				u32 cap_cur = cpu_cap_cur(cpu);
				u32 cluster_cap = cluster_eff_cap(cpu);
				u64 raw = (tctx->win_busy_ns << 10) / elapsed;
				u32 sample;

				if (raw > 1024)
					raw = 1024;
				sample = (u32)((raw * cap_cur) >> 10);

				if (runnable && raw >= 850) {
					u32 sat = cap_cur + (cap_cur >> 3) + 48;

					if (sat > cluster_cap)
						sat = cluster_cap;
					if (sample < sat)
						sample = sat;
				}

				if (sample > tctx->util_ewma)
					tctx->util_ewma = (tctx->util_ewma + sample) >> 1;
				else
					tctx->util_ewma = (tctx->util_ewma * 3 + sample) >> 2;

				tctx->win_start_ns = now;
				tctx->win_busy_ns = 0;
			}
		}

		tctx->last_stop_ts = now;
	}

	if (!dur) {
		const struct chaos_cfg *c = get_cfg();
		u64 def_slice = c ? ((u64)c->slice_t2_us * 1000ULL) : 5000000ULL;

		dur = def_slice > p->scx.slice ? (def_slice - p->scx.slice) : 0;
	}

	if (tctx) {
		u64 delta = scale_by_task_weight_inverse(p, dur);

		tctx->vtime += delta;
	}
	sample_native_amu_task(cpu, cctx, tctx, now, dur >= 300000ULL);
	maybe_export_cpu_snap(cpu, cctx, tctx, now, cctx->snap_busy != 0);
}

void BPF_STRUCT_OPS(chaos_tick, struct task_struct *p)
{
	const struct chaos_cfg *c = get_cfg();
	struct chaos_stats *st = get_stats();
	s32 cpu = scx_bpf_task_cpu(p);
	u64 now = bpf_ktime_get_ns();
	struct task_ctx *tctx = get_tctx(p);
	struct cpu_ctx *cctx;

	if (unlikely(!c) || cpu < 0 || cpu >= CHAOS_NR_CPUS)
		return;
	cctx = get_cctx_cpu(cpu);
	u32 umin = p->uclamp[0].active ? p->uclamp[0].value
				       : (tctx ? tctx->uclamp_min : 0);
	u32 umax = p->uclamp[1].active ? p->uclamp[1].value
				       : (tctx && tctx->uclamp_max ? tctx->uclamp_max : 1024);
	u32 cap_cur = cpu_cap_cur(cpu);
	u32 cluster_cap = cluster_eff_cap(cpu);
	bool heavy_sat = (cctx->util_ewma >= 580) || (tctx && tctx->util_ewma >= 580);
	u32 sat = heavy_sat ? (cap_cur + (cap_cur >> 2) + 80)
			    : (cap_cur + (cap_cur >> 3) + 48);

	if (umin > 1024)
		umin = 1024;
	if (umax == 0 || umax > 1024)
		umax = 1024;
	if (sat > cluster_cap)
		sat = cluster_cap;
	barrier_var(umin);
	barrier_var(umax);
	barrier_var(sat);

	u64 run_ns = (tctx && tctx->last_run_ts && now > tctx->last_run_ts)
		     ? (now - tctx->last_run_ts) : 0;
	u64 c_elapsed = (cctx->win_start_ns && now > cctx->win_start_ns)
			? (now - cctx->win_start_ns) : 0;
	u64 c_busy_est = cctx->busy_ns;
	bool cpu_hot;
	bool sustained;

	if (cctx->is_busy && cctx->last_busy_ts && now > cctx->last_busy_ts) {
		u64 d = now - cctx->last_busy_ts;

		if (d > MAX_DUR_CLAMP_NS)
			d = MAX_DUR_CLAMP_NS;
		c_busy_est += d;
	}
	cpu_hot = c_elapsed >= 6000000ULL && (c_busy_est * 100ULL >= c_elapsed * 85ULL);
	sustained = run_ns >= 3500000ULL || cpu_hot;
	barrier_var(cpu_hot);
	barrier_var(sustained);

	maybe_refresh_therm_caps(now);
	cctx_account_busy(cctx, cpu, now, false, sustained);
	sample_native_amu_task(cpu, cctx, tctx, now, run_ns >= 300000ULL);

	if (cpu_hot && sat > cctx->util_ewma) {
		cctx->util_ewma = heavy_sat
			? ((cctx->util_ewma + sat) >> 1)
			: ((cctx->util_ewma * 3 + sat) >> 2);
	}

	if (tctx) {
		u8 eff_tier = tctx->tier;

		/* Mid-slice proxy-like escalation: ramp lock holder freq & kick C0->C1. */
		if (c->lock_synergy && !(p->flags & CHAOS_PF_KTHREAD)) {
			s32 tid = p->pid;
			u64 *l_until = bpf_map_lookup_elem(&lock_boost_tid, &tid);

			if (l_until) {
				u64 raw_u = *l_until;

				if (now < (raw_u & ~1ULL)) {
					u32 am = (p->nr_cpus_allowed >= CHAOS_NR_CPUS)
						 ? CHAOS_READ_ONCE(online_mask)
						 : tctx->allowed_mask;

					eff_tier = TIER_INTERACTIVE;
					if ((raw_u & 1ULL) && !is_c1_cpu(cpu) &&
					    !p->migration_disabled &&
					    mask_allows_all_c1(am))
						p->scx.slice = 0;
				}
			}
		}
		barrier_var(eff_tier);
		if (eff_tier == TIER_BACKGROUND &&
		    (CHAOS_READ_ONCE(dsq_hint_mask) &
		     (is_c1_cpu(cpu) ? (1U << DSQ_C1_CRIT) : (1U << DSQ_C0_CRIT))))
			p->scx.slice = 0;
		if (sustained && sat > tctx->util_ewma) {
			tctx->util_ewma = heavy_sat
				? ((tctx->util_ewma + sat) >> 1)
				: ((tctx->util_ewma * 3 + sat) >> 2);
		}
		{
			if (c->binder_synergy && tctx->binder_until_ts &&
			    now < tctx->binder_until_ts &&
			    (tctx->binder_flags & BINDER_META_SYNC_T0) &&
			    tctx->binder_uclamp > umin)
				umin = tctx->binder_uclamp;
			barrier_var(umin);
			{
				bool frame_elig = (tctx->vendor_hot != 0) || (umin > 0) ||
						  (tctx->lat_sens != 0 && tctx->t0_direct != 0);
				u32 mclass = CHAOS_MCLASS_BALANCED;

				if (c->gpu_synergy && task_is_gpu_bound(tctx, now))
					mclass = CHAOS_MCLASS_GPU;
				else if (c->pmu_synergy && tctx->util_ewma >= 320U &&
					 task_is_pmu_memwall(tctx, now))
					mclass = CHAOS_MCLASS_MEMWALL;
				else if (c->pmu_synergy && tctx->pmu_samples >= 3 &&
					 tctx->pmu_ts && now > tctx->pmu_ts &&
					 (now - tctx->pmu_ts) < 200000000ULL &&
					 tctx->ipc_ewma_x100 >= 185U && tctx->mem_stall_pct <= 22U)
					mclass = CHAOS_MCLASS_COMPUTE;

				barrier_var(frame_elig);
				barrier_var(mclass);
				update_cpuperf(cpu, c, cctx, st, now, tctx->util_ewma, umin, umax,
					       eff_tier, frame_elig, mclass, false);
				maybe_emit_soc_hint(p, tctx, cctx, c, now, mclass, true);
			}
			maybe_export_cpu_snap(cpu, cctx, tctx, now, false);
		}
	}

	/* One-shot post-attach kick to clear initial cpuperf_target=1024 without bpf_timer. */
	{
		u64 its = CHAOS_READ_ONCE(init_flush_ts);

		if (unlikely(its && now > its && (now - its) >= INIT_FLUSH_NS)) {
			u32 fm;

			CHAOS_WRITE_ONCE(init_flush_ts, 0);
			fm = CHAOS_READ_ONCE(cpu_flush_mask) &
			     CHAOS_READ_ONCE(online_mask);
			if (fm) {
				for (s32 k = 0; k < CHAOS_NR_CPUS; k++) {
					if ((fm & (1U << k)) && k != cpu)
						scx_bpf_kick_cpu(k, SCX_KICK_IDLE);
				}
			}
		}
	}
}

s32 BPF_STRUCT_OPS_SLEEPABLE(chaos_init_task, struct task_struct *p,
			     struct scx_init_task_args *args)
{
	if (!bpf_task_storage_get(&task_stor, p, 0, BPF_LOCAL_STORAGE_GET_F_CREATE))
		return -ENOMEM;
	return 0;
}

void BPF_STRUCT_OPS(chaos_enable, struct task_struct *p)
{
	struct task_ctx *tctx = get_tctx(p);

	if (tctx)
		tctx->vtime = CHAOS_READ_ONCE(vtime_c0);
}

bool BPF_STRUCT_OPS(chaos_yield, struct task_struct *from,
		    struct task_struct *to)
{
	struct task_ctx *tctx = get_tctx(from);
	struct chaos_stats *st = get_stats();

	if (tctx) {
		u64 vnow = tctx->last_cluster ? CHAOS_READ_ONCE(vtime_c1)
					      : CHAOS_READ_ONCE(vtime_c0);
		u64 max_vt = vnow + VTIME_MAX_LAG_NS;

		tctx->vtime += (SLICE_T1_NS >> 1);
		if (time_after(tctx->vtime, max_vt))
			tctx->vtime = max_vt;
	}
	stat_inc(st, STAT_YIELD);
	return false;
}

void BPF_STRUCT_OPS(chaos_set_cpumask, struct task_struct *p,
		    const struct cpumask *mask)
{
	struct task_ctx *tctx = get_tctx(p);

	if (tctx && mask) {
		tctx->allowed_mask = (u8)(trusted_mask8(mask) & CHAOS_READ_ONCE(online_mask));
		tctx->cpumask_gen = CHAOS_READ_ONCE(hotplug_gen);
	}
}

void BPF_STRUCT_OPS(chaos_cpu_acquire, s32 cpu,
		    struct scx_cpu_acquire_args *args)
{
	if (cpu >= 0 && cpu < CHAOS_NR_CPUS)
		__sync_fetch_and_and(&rt_busy_mask, ~(1U << cpu));
}

void BPF_STRUCT_OPS(chaos_cpu_release, s32 cpu,
		    struct scx_cpu_release_args *args)
{
	struct chaos_stats *st = get_stats();
	u32 moved;

	if (cpu >= 0 && cpu < CHAOS_NR_CPUS) {
		__sync_fetch_and_or(&rt_busy_mask, 1U << cpu);
		if (CHAOS_READ_ONCE(cpu_nohz_inf_mask) & (1U << cpu))
			__sync_fetch_and_and(&cpu_nohz_inf_mask, ~(1U << cpu));
	}

	stat_inc(st, STAT_RT_PREEMPT);
	moved = scx_bpf_reenqueue_local();
	if (moved)
		stat_add(st, STAT_RT_REENQ, moved);
}

void BPF_STRUCT_OPS(chaos_cpu_online, s32 cpu)
{
	if (cpu >= 0 && cpu < CHAOS_NR_CPUS) {
		u32 bit = 1U << cpu;

		__sync_fetch_and_or(&online_mask, bit);
		__sync_fetch_and_or(&cpu_flush_mask, bit);
		__sync_fetch_and_add(&hotplug_gen, 1U);
	}
}

void BPF_STRUCT_OPS(chaos_cpu_offline, s32 cpu)
{
	if (cpu >= 0 && cpu < CHAOS_NR_CPUS) {
		u32 bit = 1U << cpu;

		__sync_fetch_and_and(&online_mask, ~bit);
		__sync_fetch_and_and(&rt_busy_mask, ~bit);
		__sync_fetch_and_and(&cpu_t3_mask, ~bit);
		__sync_fetch_and_and(&cpu_busy_mask, ~bit);
		__sync_fetch_and_and(&cpu_nohz_inf_mask, ~bit);
		__sync_fetch_and_add(&hotplug_gen, 1U);
	}
}

s32 BPF_STRUCT_OPS_SLEEPABLE(chaos_init)
{
	const struct cpumask *om;
	s32 err;

	/* Seed default_cfg once if userspace did not pre-populate cfg[0]. */
	{
		u32 zero = 0;
		struct chaos_cfg *c = bpf_map_lookup_elem(&cfg, &zero);

		if (c && c->headroom_pct < 100)
			*c = default_cfg;
	}

	/* Snapshot actual online CPUs at attach time. */
	om = scx_bpf_get_online_cpumask();
	if (om) {
		u32 mask = trusted_mask8(om);

		scx_bpf_put_cpumask(om);
		if (mask)
			online_mask = mask;
	}

	c0_eff_cap = topo_c0_cap;
	c1_eff_cap = topo_c1_cap;

	/* Sweep all 8 CPUs' default scx_enable() cpuperf_target=1024 5 ms after attach. */
	cpu_nohz_inf_mask = 0;
	cpu_flush_mask = online_mask;
	init_flush_ts = bpf_ktime_get_ns();

	err = scx_bpf_create_dsq(DSQ_C0_CRIT, -1);
	if (err)
		return err;
	err = scx_bpf_create_dsq(DSQ_C0_NORM, -1);
	if (err)
		return err;
	err = scx_bpf_create_dsq(DSQ_C0_BG, -1);
	if (err)
		return err;
	err = scx_bpf_create_dsq(DSQ_C1_CRIT, -1);
	if (err)
		return err;
	err = scx_bpf_create_dsq(DSQ_C1_NORM, -1);
	if (err)
		return err;
	err = scx_bpf_create_dsq(DSQ_FALLBACK, -1);
	if (err)
		return err;
	err = scx_bpf_create_dsq(DSQ_FALLBACK_BG, -1);
	if (err)
		return err;
	return 0;
}

void BPF_STRUCT_OPS(chaos_exit, struct scx_exit_info *ei)
{
	UEI_RECORD(uei, ei);
}

SCX_OPS_DEFINE(chaos_ops,
	       .select_cpu		= (void *)chaos_select_cpu,
	       .enqueue			= (void *)chaos_enqueue,
	       .dispatch		= (void *)chaos_dispatch,
	       .running			= (void *)chaos_running,
	       .stopping		= (void *)chaos_stopping,
	       .tick			= (void *)chaos_tick,
	       .yield			= (void *)chaos_yield,
	       .set_cpumask		= (void *)chaos_set_cpumask,
	       .cpu_acquire		= (void *)chaos_cpu_acquire,
	       .cpu_release		= (void *)chaos_cpu_release,
	       .init_task		= (void *)chaos_init_task,
	       .enable			= (void *)chaos_enable,
	       .cpu_online		= (void *)chaos_cpu_online,
	       .cpu_offline		= (void *)chaos_cpu_offline,
	       .init			= (void *)chaos_init,
	       .exit			= (void *)chaos_exit,
	       .timeout_ms		= 5000U,
	       .name			= "chaos");
