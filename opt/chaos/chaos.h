/* SPDX-License-Identifier: GPL-2.0 */
/* chaos.h - Shared definitions for chaos sched_ext scheduler (SM8750 Oryon 2+6). */
#ifndef __CHAOS_H
#define __CHAOS_H

#define CHAOS_NR_CPUS		8
#define CHAOS_C0_START		0
#define CHAOS_C0_END		5	/* 6x Perf @ 3.53 GHz, shared 12 MiB L2, cap 836 */
#define CHAOS_C1_START		6
#define CHAOS_C1_END		7	/* 2x Prime @ 4.09 GHz, shared 12 MiB L2, cap 1024 */
#define CHAOS_C0_CAP		836U
#define CHAOS_C1_CAP		1024U
#define CHAOS_C0_MASK		0x3fU
#define CHAOS_C1_MASK		0xc0U
#define CHAOS_PACK_MASK		0x03U	/* cpu0..1 for light-load / background packing */

#define CHAOS_PIN_DIR		"/sys/fs/bpf/chaos"
#define CHAOS_PIN_LINK		"/sys/fs/bpf/chaos/link"
#define CHAOS_PIN_STATS		"/sys/fs/bpf/chaos/stats"
#define CHAOS_PIN_CFG		"/sys/fs/bpf/chaos/cfg"
#define CHAOS_PIN_GPU		"/sys/fs/bpf/chaos/gpu"
#define CHAOS_PIN_TP_BUSY	"/sys/fs/bpf/chaos/tp_gpu_busy"
#define CHAOS_PIN_TP_PWR	"/sys/fs/bpf/chaos/tp_gpu_pwr"
#define CHAOS_PIN_TP_ISSUE	"/sys/fs/bpf/chaos/tp_gpu_issue"
#define CHAOS_PIN_TP_WENT	"/sys/fs/bpf/chaos/tp_gpu_went"
#define CHAOS_PIN_TP_WEXIT	"/sys/fs/bpf/chaos/tp_gpu_wexit"
#define CHAOS_PIN_TP_THERM	"/sys/fs/bpf/chaos/tp_gpu_therm"
#define CHAOS_PIN_PMU		"/sys/fs/bpf/chaos/pmu"
#define CHAOS_PIN_PMU_CYC	"/sys/fs/bpf/chaos/pmu_cyc"
#define CHAOS_PIN_PMU_INST	"/sys/fs/bpf/chaos/pmu_inst"
#define CHAOS_PIN_PMU_STALL	"/sys/fs/bpf/chaos/pmu_stall"
#define CHAOS_PIN_PMU_L2R	"/sys/fs/bpf/chaos/pmu_l2r"
#define CHAOS_PIN_TP_PMU	"/sys/fs/bpf/chaos/tp_pmu_sw"
#define CHAOS_PIN_BINDER	"/sys/fs/bpf/chaos/binder"
#define CHAOS_PIN_TP_BTRANS	"/sys/fs/bpf/chaos/tp_b_trans"
#define CHAOS_PIN_TP_BSEL	"/sys/fs/bpf/chaos/tp_b_sel"
#define CHAOS_PIN_TP_BRECV	"/sys/fs/bpf/chaos/tp_b_recv"
#define CHAOS_PIN_TP_BWAIT	"/sys/fs/bpf/chaos/tp_b_wait"
#define CHAOS_PIN_VSYNC		"/sys/fs/bpf/chaos/vsync"
#define CHAOS_PIN_TP_VBLANK	"/sys/fs/bpf/chaos/tp_drm_vblank"
#define CHAOS_PIN_LOCK		"/sys/fs/bpf/chaos/lock"
#define CHAOS_PIN_TP_LBEG	"/sys/fs/bpf/chaos/tp_lock_beg"
#define CHAOS_PIN_TP_LEND	"/sys/fs/bpf/chaos/tp_lock_end"
#define CHAOS_PIN_TP_FUTEX	"/sys/fs/bpf/chaos/tp_sys_futex"
#define CHAOS_PIN_MPC_LUT	"/sys/fs/bpf/chaos/mpc_lut"
#define CHAOS_PIN_CPU_SNAP	"/sys/fs/bpf/chaos/cpu_snap"
#define CHAOS_PIN_FRAME_HDR	"/sys/fs/bpf/chaos/frame_hdr"
#define CHAOS_PIN_FRAME_RING	"/sys/fs/bpf/chaos/frame_ring"
#define CHAOS_PIN_TOUCH		"/sys/fs/bpf/chaos/touch"
#define CHAOS_PIN_KP_TOUCH	"/sys/fs/bpf/chaos/kp_touch"
#define CHAOS_FRAME_RING_SIZE	64U

/* MPC LUT flags & micro-architecture classes (0..3). */
#define CHAOS_MPC_F_ACTIVE	(1U << 0)
#define CHAOS_MPC_F_THERM_GUARD	(1U << 1)
#define CHAOS_MPC_F_LAT_BOOST	(1U << 2)
#define CHAOS_MPC_F_RLS_LIVE	(1U << 3)
#define CHAOS_MPC_F_FRAME_LIVE	(1U << 4)
#define CHAOS_MPC_F_PARETO	(1U << 5)
#define CHAOS_MPC_F_BUS_GATE	(1U << 6)	/* M18: authoritative 4-rail DDR/LLCC fast-path + gate */
#define CHAOS_MPC_F_C1_SANCTUARY (1U << 7)	/* M18: dynamic Prime C1 sanctuary under game/frame pressure */
/* M18 packed 4-rail bus policy in lut.flags[8..23]:
 * [8..11]=ddr_idx(0..9) [12..15]=llcc_idx(0..6) [16..19]=ddr_ceil+1(0=uncapped) [20..23]=llcc_ceil+1
 */

#define CHAOS_MCLASS_BALANCED	0U
#define CHAOS_MCLASS_COMPUTE	1U
#define CHAOS_MCLASS_MEMWALL	2U
#define CHAOS_MCLASS_GPU	3U

/* 4-Tier autonomous task classification. */
enum chaos_tier {
	TIER_INTERACTIVE = 0,	/* Tier 0: UI/render/uclamp/1-hop waker -> low lat + modest C0 floor */
	TIER_BURST       = 1,	/* Tier 1: short pulse -> low latency, NO artificial perf floor */
	TIER_NORMAL      = 2,	/* Tier 2: regular compute / balanced workloads */
	TIER_BACKGROUND  = 3,	/* Tier 3: background / throttled -> pack cpu0..1, capped perf, no C1 */
};

/* Active tuning profile IDs. */
enum chaos_profile_id {
	PROFILE_BALANCED    = 0,
	PROFILE_PERFORMANCE = 1,
	PROFILE_POWERSAVE   = 2,
	PROFILE_CUSTOM      = 3,
	PROFILE_AUTO        = 4,	/* Single adaptive brain (sensor-driven) */
};

/* Custom user DSQ IDs. */
enum chaos_dsq_id {
	DSQ_C0_CRIT     = 0,
	DSQ_C0_NORM     = 1,
	DSQ_C0_BG       = 2,
	DSQ_C1_CRIT     = 3,
	DSQ_C1_NORM     = 4,
	DSQ_FALLBACK    = 5,	/* Narrow-cpumask Tier 0/1/2 */
	DSQ_FALLBACK_BG = 6,	/* Narrow-cpumask Tier 3 */
};

/* Hot-tunable runtime configuration (pinned at /sys/fs/bpf/chaos/cfg). */
struct chaos_cfg {
	__u32 profile_id;		/* enum chaos_profile_id */
	__u32 headroom_pct;		/* Single-layer DVFS headroom % (100..150) */
	__u32 c0_t0_floor;		/* Tier 0 C0 scx_perf floor (0..1024; 280 ~= 960 MHz) */
	__u32 c1_min_perf;		/* Active C1 min scx_perf (only when demand >= c1_demote_util) */
	__u32 c1_promote_util;		/* System util (0..1024) to promote to C1 */
	__u32 c1_demote_util;		/* System util (0..1024) hysteresis floor on C1 */
	__u32 c1_promote_uclamp;	/* Effective uclamp_min to promote to C1 */
	__u32 c1_stay_ms;		/* Anti-ping-pong minimum stay on C1 (ms) */
	__u32 t0_uclamp_min;		/* Effective uclamp_min threshold for Tier 0 */
	__u32 t1_burst_us;		/* Max run_avg_us for Tier 1 short burst */
	__u32 t3_uclamp_max;		/* Effective uclamp_max threshold for Tier 3 */
	__u32 t3_perf_cap;		/* Max C0 scx_perf for Tier 3 tasks (0 = uncapped) */
	__u32 slice_t0_us;		/* Tier 0 time slice (us) */
	__u32 slice_t2_us;		/* Tier 2 C0 time slice (us) */
	__u32 slice_c1_us;		/* C1 heavy time slice (us) */
	__u32 crit_inherit_ms;		/* Strict 1-hop Tier 0 wakeup inheritance TTL (ms) */
	__u32 pack_util_thresh;		/* Max task util for light-load packing onto cpu0..1 */
	__u32 pack_enable;		/* 1 = enable cpu0..1 packing for light/BG tasks */
	__u32 c1_overflow_t0;		/* 1 = allow Tier 0 overflow to idle C1 when C0 busy */
	__u32 dvfs_deadband;		/* Skip scx_bpf_cpuperf_set if |delta| < deadband */
	__u32 t3_cpuset_bg;		/* 1 = treat non-kthread !ls C0-only cpuset tasks as T3 */
	__u32 use_vendor_hints;		/* 1 = consume ColorOS task/frame sensor bridge kfuncs */
	__u32 gpu_synergy;		/* 1 = CPU-GPU KGSL tracepoint co-scheduling */
	__u32 pmu_synergy;		/* 1 = hardware PMU IPC/memory-wall scheduling */
	__u32 binder_synergy;		/* 1 = Rust Binder multi-hop sync IPC synergy */
	__u32 vsync_synergy;		/* 1 = DRM hardware VSYNC frame-deadline rescue */
	__u32 lock_synergy;		/* 1 = eBPF lock-chain holder boost (mutex/rwsem/futex) */
};

/* Per-CPU telemetry counters (BPF_MAP_TYPE_PERCPU_ARRAY, pinned at /sys/fs/bpf/chaos/stats). */
enum chaos_stat_idx {
	STAT_LOCAL_FAST = 0,	/* Direct select_cpu -> SCX_DSQ_LOCAL */
	STAT_L2_HIT,		/* Placed on same L2 cluster as prev_cpu */
	STAT_TIER0,		/* Dispatched/enqueued as Tier 0 (interactive) */
	STAT_TIER1,		/* Dispatched/enqueued as Tier 1 (short burst) */
	STAT_TIER2,		/* Dispatched/enqueued as Tier 2 (normal) */
	STAT_TIER3,		/* Dispatched/enqueued as Tier 3 (background) */
	STAT_T0_UCLAMP,		/* T0 reason: uclamp_min >= t0_uclamp_min */
	STAT_T0_LATSENS,	/* T0 reason: latency_sensitive && (umin > 0 || nice < 0) */
	STAT_T0_NICE,		/* T0 reason: static nice <= -4 (kthread <= -10) */
	STAT_T0_INHERIT,	/* T0 reason: active 1-hop wakeup inheritance */
	STAT_T0_VENDOR,		/* T0 reason: ColorOS UX/IM/FBG semantic hint */
	STAT_FRAME_BOOST_HIT,	/* Active frame_group hint triggered boost/C1 promo */
	STAT_ENQ_C0_CRIT,
	STAT_ENQ_C0_NORM,
	STAT_ENQ_C0_BG,
	STAT_ENQ_C1_CRIT,
	STAT_ENQ_C1_NORM,
	STAT_ENQ_FALLBACK,
	STAT_ENQ_FALLBACK_BG,
	STAT_C1_PROMOTE,	/* Promoted to Prime cluster */
	STAT_C1_STEAL,		/* C1 helped drain C0 critical queue */
	STAT_PACK_HIT,		/* Light/BG task packed onto cpu0..1 */
	STAT_WAKER_INHERIT,	/* 1-hop Tier 0 criticality inherited from waker */
	STAT_DVFS_SET,		/* scx_bpf_cpuperf_set() kfunc issued */
	STAT_DVFS_SKIP,		/* Skipped by deadband */
	STAT_DVFS_RATELIMIT,	/* Skipped by 250 us rate-limit gate */
	STAT_RT_PREEMPT,	/* cpu_release() invoked by RT/DL/STOP preemption */
	STAT_RT_REENQ,		/* Tasks flushed from local DSQ on cpu_release() */
	STAT_YIELD,		/* Task yielded slice cleanly */
	STAT_LAT_LT50,		/* Interactive wakeup->run < 50 us */
	STAT_LAT_LT200,		/* 50..200 us */
	STAT_LAT_LT500,		/* 200..500 us */
	STAT_LAT_LT2M,		/* 500..2000 us */
	STAT_LAT_LT8M,		/* 2..8 ms */
	STAT_LAT_GE8M,		/* >= 8 ms */
	STAT_T0_PREEMPT,	/* Tier 0 preempted lower-tier CPU via SCX_KICK_PREEMPT */
	STAT_PINNED_LOCAL,	/* Per-CPU pinned task fast-pathed to SCX_DSQ_LOCAL */
	STAT_WAKE_SYNC_HIT,	/* Synchronous wakeup placed directly on waker CPU */
	STAT_C1_ANTI_PILEUP,	/* 3rd+ heavy thread steered to C0 when C1_CRIT queued */
	STAT_GAME_BOOST_HIT,	/* ColorOS FRAME_GROUP_GAME active adaptive synergy */
	STAT_THERM_C1_AVOID,	/* C1 promotion suppressed due to thermal throttling */
	STAT_GPU_SUBMIT_T0,
	STAT_GPU_FENCE_BOOST,
	STAT_GPU_BOUND_SAVE,
	STAT_PMU_MEMWALL_SAVE,
	STAT_PMU_COMPUTE_BOOST,
	STAT_BINDER_SYNC_BOOST,
	STAT_BINDER_CHAIN_HOP,
	STAT_BINDER_ASYNC_DEPRIO,
	STAT_VSYNC_RESCUE,
	STAT_LOCK_OWNER_BOOST,
	STAT_LOCK_FUTEX_HANDOFF,
	STAT_MPC_LUT_HIT,
	STAT_MPC_FALLBACK,
	STAT_L2_BULLY_ISOL,
	STAT_BINDER_HANDOFF,
	STAT_NOHZ_INF,		/* M17: Prime-core solo tickless SCX_SLICE_INF grants */
	STAT_TOUCH_BOOST,	/* v11.0: Touch-to-Photon interactive DVFS/C1 boosts */
	STAT_NR,
};

/* 128B cacheline-aligned MPC policy LUT hot-swapped every 100ms by Rust control plane. */
struct chaos_mpc_lut {
	__u64 lease_expire_ns;		/* CLOCK_MONOTONIC ns; 0 or expired => static cfg fallback */
	__u32 seq;			/* monotonic solve counter */
	__u32 flags;			/* CHAOS_MPC_F_* bitmask */
	__u16 c1_promo_util[4][4];	/* [c0_sib_bucket 0..3][mclass 0..3], 380..920 */
	__u16 headroom_pct[4];		/* [mclass 0..3], 100..135 */
	__u16 c0_perf_cap[4];		/* [mclass 0..3], 0=uncapped or 500..1024 */
	__u16 c1_demote_offset;		/* hysteresis below promo_util (120..260) */
	__u16 c0_t0_floor;		/* dynamic T0 C0 perf floor (0..480) */
	__u16 c1_min_perf;		/* dynamic C1 min perf (0..420) */
	__u16 c1_perf_cap;		/* thermal/energy C1 ceiling (0=uncapped or 500..1024) */
	__u16 pack_util_thresh;		/* dynamic light-load packing threshold (120..360) */
	__u16 dvfs_deadband;		/* dynamic deadband (16..72) */
	__u16 soc_ddr_floor_pct;	/* chaos_soc DCVS DDR floor hint (0..90) */
	__u16 regime_id;		/* 0=idle 1=ui 2=mixed 3=compute 4=memwall 5=game 6=thermal */
	__u32 pred_power_mw;		/* MPC predicted SoC power (mW) */
	__u32 meas_power_mw;		/* live 2S battery power (mW, 0 if USB/charging) */
	__u32 dual_lat_x1000;		/* Lagrangian deadline dual * 1000 */
	__u32 dual_therm_x1000;		/* Lagrangian thermal dual * 1000 */
	__u16 gpu_min_mhz;		/* M7: MPC Adreno 830 min floor (MHz, 0=auto) */
	__u16 gpu_max_mhz;		/* M7: MPC Adreno 830 thermal cap (MHz, 0=uncapped) */
	__u16 gpu_headroom_pct;		/* M7: MPC GPU headroom % (100..145, 0=default) */
	__u16 llcc_boost;		/* M6: LLCC_CPUSS SCID 32 boost level (0..2) */
	/* M12 packed observability inside reserved[0..2] (exact 128B, zero BPF ABI break):
	 * [0]: target_fps(u16) | actual_fps_x10(u16)<<16 | dt_p95_us(u32)<<32
	 * [1]: gpu_e2e_p95_us(u32) | jank_pm(u16)<<32 | pareto_trim_pct(u8)<<48 | bn(u8)<<56
	 * [2]: dom_tgid(u32) | m12_state_flags(u16)<<32 | rej_total_u16(u16)<<48
	 */
	__u64 reserved[3];		/* reserved to exact 128B */
};

/* 32B lockless per-frame EOF/CRTC sample published by standalone frame_obs.bpf.c. */
struct chaos_frame_sample {
	__u64 seq;			/* 1-based monotonic seq (committed last) */
	__u64 done_ns;			/* CLOCK_MONOTONIC ns on retire / CRTC commit */
	__u32 dt_us;			/* present-to-present interval (us), 0 if first */
	__u32 gpu_e2e_us;		/* submit-to-done GPU frame latency (us, 0 on SDE fallback) */
	__u32 ctx_id;			/* KGSL context ID or 0xffff0000|crtc */
	__u32 tgid_flags;		/* [0..23]=tgid, [24]=is_comp, [25]=valid_dt, [26]=is_sde_crtc */
};

/* 96B header + BPF-side noise rejection & Vulkan/SDE state for frame_obs.bpf.c. */
struct chaos_frame_hdr {
	__u64 write_idx;		/* total samples allocated in frame_ring */
	__u64 eof_queued;
	__u64 eof_done;
	__u64 rej_non_eof;
	__u64 rej_marker_sync;
	__u64 rej_dup_eof;
	__u64 rej_gap_pause;
	__u64 sde_underruns;
	__u64 sde_commits;
	__u64 last_crtc_ns;
	__u64 last_vk_ts_ns;
	__u32 last_vk_tgid;
	__u32 pad0;
};

/* 32B per-CPU live telemetry snapshot exported by kernel fast path (4ms throttled). */
struct chaos_cpu_snap {
	__u64 update_ns;
	__u32 util_ewma;
	__u32 last_perf;
	__u16 ipc_x100;
	__u8  mem_stall_pct;
	__u8  active_tier;
	__u8  is_busy;
	__u8  pad[3];
	__u64 busy_total_ns;
};

struct chaos_lock_state {
	__u64 kernel_boosts;
	__u64 futex_boosts;
	__u64 futex_handoffs;
	__u64 lock_clears;
	__u64 owner_eval_hits;
};

struct chaos_vsync_state {
	__u64 last_vsync_ns;
	__u64 pulses;
	__u64 rescues;
	__u32 period_ns;	/* Live ADFR frame period (ns, e.g. 8333333 @ 120Hz) */
	__u32 hz;		/* Live rounded refresh rate (Hz) */
	__u32 crtc;
	__u32 urgent_hits;
};

struct chaos_pmu_state {
	__u64 samples;
	__u64 memwall_hits;
	__u64 compute_hits;
	__u32 last_ipc_x100;
	__u32 last_mem_pct;
	__u32 avg_ipc_x100;
	__u32 avg_mem_pct;
	__u64 l2_bully_hits;
	__u32 last_l2_mpki;
	__u32 avg_l2_mpki;
};

struct chaos_binder_state {
	__u64 sync_txns;
	__u64 chain_hops;
	__u64 async_bg_txns;
	__u64 sel_hits;
	__u64 recv_hits;
};

struct chaos_gpu_state {
	__u64 last_busy_ts;
	__u64 last_submit_ts;
	__u32 busy_pct;
	__u32 util_ewma;
	__u32 freq_mhz;
	__u32 pwrlevel;
	__u32 therm_max_mhz;
	__u32 active_waiters;
	__u64 submit_cnt;
	__u64 wait_cnt;
	__u64 busy_samples;
};

/* 24B lockless touch-pulse state populated by kprobe/chaos_causal_on_trigger. */
struct chaos_touch_state {
	__u64 last_touch_ns;
	__u64 touch_until_ns;
	__u64 pulses;
};

/* Single-entry per-CPU stats block (1 lookup per callback, zero helper storm). */
struct chaos_stats {
	__u64 cnt[STAT_NR];
};

#endif /* __CHAOS_H */
