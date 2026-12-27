#![allow(dead_code)]

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};

pub const CHAOS_NR_CPUS: usize = 8;
pub const CHAOS_C0_START: u32 = 0;
pub const CHAOS_C1_START: u32 = 6;
pub const CHAOS_C0_CAP: u32 = 836;
pub const CHAOS_C1_CAP: u32 = 1024;
pub const CHAOS_C0_MASK: u32 = 0x3f;
pub const CHAOS_C1_MASK: u32 = 0xc0;
pub const CHAOS_PACK_MASK: u32 = 0x03;

pub const CHAOS_PIN_DIR: &str = "/sys/fs/bpf/chaos";
pub const CHAOS_PIN_LINK: &str = "/sys/fs/bpf/chaos/link";
pub const CHAOS_PIN_STATS: &str = "/sys/fs/bpf/chaos/stats";
pub const CHAOS_PIN_CFG: &str = "/sys/fs/bpf/chaos/cfg";
pub const CHAOS_PIN_GPU: &str = "/sys/fs/bpf/chaos/gpu";
pub const CHAOS_PIN_PMU: &str = "/sys/fs/bpf/chaos/pmu";
pub const CHAOS_PIN_BINDER: &str = "/sys/fs/bpf/chaos/binder";
pub const CHAOS_PIN_VSYNC: &str = "/sys/fs/bpf/chaos/vsync";
pub const CHAOS_PIN_LOCK: &str = "/sys/fs/bpf/chaos/lock";
pub const CHAOS_PIN_MPC_LUT: &str = "/sys/fs/bpf/chaos/mpc_lut";
pub const CHAOS_PIN_CPU_SNAP: &str = "/sys/fs/bpf/chaos/cpu_snap";
pub const CHAOS_PIN_FRAME_HDR: &str = "/sys/fs/bpf/chaos/frame_hdr";
pub const CHAOS_PIN_FRAME_RING: &str = "/sys/fs/bpf/chaos/frame_ring";
pub const CHAOS_PIN_TOUCH: &str = "/sys/fs/bpf/chaos/touch";
pub const CHAOS_PIN_KP_TOUCH: &str = "/sys/fs/bpf/chaos/kp_touch";
pub const CHAOS_FRAME_RING_SIZE: usize = 64;

pub const CHAOS_MPC_F_ACTIVE: u32 = 1 << 0;
pub const CHAOS_MPC_F_THERM_GUARD: u32 = 1 << 1;
pub const CHAOS_MPC_F_LAT_BOOST: u32 = 1 << 2;
pub const CHAOS_MPC_F_RLS_LIVE: u32 = 1 << 3;
pub const CHAOS_MPC_F_FRAME_LIVE: u32 = 1 << 4;
pub const CHAOS_MPC_F_PARETO: u32 = 1 << 5;
pub const CHAOS_MPC_F_BUS_GATE: u32 = 1 << 6;
pub const CHAOS_MPC_F_C1_SANCTUARY: u32 = 1 << 7;

#[inline]
pub fn pack_bus_policy_flags(ddr_idx: u8, llcc_idx: u8, ddr_ceil_p1: u8, llcc_ceil_p1: u8) -> u32 {
    CHAOS_MPC_F_BUS_GATE
        | (((ddr_idx as u32) & 0xf) << 8)
        | (((llcc_idx as u32) & 0xf) << 12)
        | (((ddr_ceil_p1 as u32) & 0xf) << 16)
        | (((llcc_ceil_p1 as u32) & 0xf) << 20)
}

#[inline]
pub fn decode_bus_policy_flags(flags: u32) -> (u8, u8, u8, u8) {
    (
        ((flags >> 8) & 0xf) as u8,
        ((flags >> 12) & 0xf) as u8,
        ((flags >> 16) & 0xf) as u8,
        ((flags >> 20) & 0xf) as u8,
    )
}

pub const CHAOS_MCLASS_BALANCED: usize = 0;
pub const CHAOS_MCLASS_COMPUTE: usize = 1;
pub const CHAOS_MCLASS_MEMWALL: usize = 2;
pub const CHAOS_MCLASS_GPU: usize = 3;

pub const ALL_PIN_FILES: &[&str] = &[
    CHAOS_PIN_LINK,
    CHAOS_PIN_STATS,
    CHAOS_PIN_CFG,
    CHAOS_PIN_GPU,
    "/sys/fs/bpf/chaos/tp_gpu_busy",
    "/sys/fs/bpf/chaos/tp_gpu_pwr",
    "/sys/fs/bpf/chaos/tp_gpu_issue",
    "/sys/fs/bpf/chaos/tp_gpu_went",
    "/sys/fs/bpf/chaos/tp_gpu_wexit",
    "/sys/fs/bpf/chaos/tp_gpu_therm",
    "/sys/fs/bpf/chaos/tp_pmu_sw",
    CHAOS_PIN_PMU,
    "/sys/fs/bpf/chaos/pmu_cyc",
    "/sys/fs/bpf/chaos/pmu_inst",
    "/sys/fs/bpf/chaos/pmu_stall",
    "/sys/fs/bpf/chaos/pmu_l2r",
    CHAOS_PIN_BINDER,
    "/sys/fs/bpf/chaos/tp_b_trans",
    "/sys/fs/bpf/chaos/tp_b_sel",
    "/sys/fs/bpf/chaos/tp_b_recv",
    "/sys/fs/bpf/chaos/tp_b_wait",
    CHAOS_PIN_VSYNC,
    "/sys/fs/bpf/chaos/tp_drm_vblank",
    CHAOS_PIN_LOCK,
    "/sys/fs/bpf/chaos/tp_lock_beg",
    "/sys/fs/bpf/chaos/tp_lock_end",
    "/sys/fs/bpf/chaos/tp_sys_futex",
    CHAOS_PIN_MPC_LUT,
    CHAOS_PIN_CPU_SNAP,
    CHAOS_PIN_FRAME_HDR,
    CHAOS_PIN_FRAME_RING,
    CHAOS_PIN_TOUCH,
    CHAOS_PIN_KP_TOUCH,
    "/sys/fs/bpf/chaos/timer",
];

pub const PROFILE_BALANCED: u32 = 0;
pub const PROFILE_PERFORMANCE: u32 = 1;
pub const PROFILE_POWERSAVE: u32 = 2;
pub const PROFILE_CUSTOM: u32 = 3;
pub const PROFILE_AUTO: u32 = 4;

pub const STAT_NR: usize = 58;
pub const STAT_TIER0: usize = 2;
pub const STAT_TIER1: usize = 3;
pub const STAT_TIER2: usize = 4;
pub const STAT_TIER3: usize = 5;
pub const STAT_C1_PROMOTE: usize = 19;
pub const STAT_DVFS_SET: usize = 23;
pub const STAT_DVFS_SKIP: usize = 24;
pub const STAT_DVFS_RATELIMIT: usize = 25;
pub const STAT_LAT_LT50: usize = 29;
pub const STAT_LAT_LT200: usize = 30;
pub const STAT_LAT_LT500: usize = 31;
pub const STAT_LAT_LT2M: usize = 32;
pub const STAT_LAT_LT8M: usize = 33;
pub const STAT_LAT_GE8M: usize = 34;
pub const STAT_PMU_MEMWALL_SAVE: usize = 44;
pub const STAT_MPC_LUT_HIT: usize = 52;
pub const STAT_MPC_FALLBACK: usize = 53;
pub const STAT_L2_BULLY_ISOL: usize = 54;
pub const STAT_BINDER_HANDOFF: usize = 55;
pub const STAT_NOHZ_INF: usize = 56;
pub const STAT_TOUCH_BOOST: usize = 57;

pub const STAT_NAMES: [&str; STAT_NR] = [
    "local_fast",
    "l2_cluster_hit",
    "tier0_interactive",
    "tier1_burst",
    "tier2_normal",
    "tier3_background",
    "t0_why_uclamp",
    "t0_why_latsens",
    "t0_why_nice",
    "t0_why_inherit",
    "t0_why_vendor",
    "frame_boost_hit",
    "enq_c0_crit",
    "enq_c0_norm",
    "enq_c0_bg",
    "enq_c1_crit",
    "enq_c1_norm",
    "enq_fallback",
    "enq_fallback_bg",
    "c1_promote",
    "c1_steal_c0_crit",
    "pack_hit",
    "waker_1hop_inherit",
    "dvfs_set",
    "dvfs_skip_deadband",
    "dvfs_skip_ratelimit",
    "rt_preempt",
    "rt_reenq_local",
    "task_yield",
    "t0_lat_lt50us",
    "t0_lat_50_200us",
    "t0_lat_200_500us",
    "t0_lat_500_2000us",
    "t0_lat_2_8ms",
    "t0_lat_ge8ms",
    "t0_preempt",
    "pinned_local_fast",
    "wake_sync_hit",
    "c1_anti_pileup",
    "game_boost_hit",
    "therm_c1_avoid",
    "gpu_submit_t0",
    "gpu_fence_boost",
    "gpu_bound_save",
    "pmu_memwall_save",
    "pmu_compute_boost",
    "binder_sync_boost",
    "binder_chain_hop",
    "binder_async_deprio",
    "vsync_rescue",
    "lock_owner_boost",
    "lock_futex_handoff",
    "mpc_lut_hit",
    "mpc_fallback",
    "l2_bully_isol",
    "binder_handoff",
    "nohz_prime_inf",
    "touch_boost",
];

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ChaosCfg {
    pub profile_id: u32,
    pub headroom_pct: u32,
    pub c0_t0_floor: u32,
    pub c1_min_perf: u32,
    pub c1_promote_util: u32,
    pub c1_demote_util: u32,
    pub c1_promote_uclamp: u32,
    pub c1_stay_ms: u32,
    pub t0_uclamp_min: u32,
    pub t1_burst_us: u32,
    pub t3_uclamp_max: u32,
    pub t3_perf_cap: u32,
    pub slice_t0_us: u32,
    pub slice_t2_us: u32,
    pub slice_c1_us: u32,
    pub crit_inherit_ms: u32,
    pub pack_util_thresh: u32,
    pub pack_enable: u32,
    pub c1_overflow_t0: u32,
    pub dvfs_deadband: u32,
    pub t3_cpuset_bg: u32,
    pub use_vendor_hints: u32,
    pub gpu_synergy: u32,
    pub pmu_synergy: u32,
    pub binder_synergy: u32,
    pub vsync_synergy: u32,
    pub lock_synergy: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ChaosLockState {
    pub kernel_boosts: u64,
    pub futex_boosts: u64,
    pub futex_handoffs: u64,
    pub lock_clears: u64,
    pub owner_eval_hits: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ChaosVsyncState {
    pub last_vsync_ns: u64,
    pub pulses: u64,
    pub rescues: u64,
    pub period_ns: u32,
    pub hz: u32,
    pub crtc: u32,
    pub urgent_hits: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ChaosPmuState {
    pub samples: u64,
    pub memwall_hits: u64,
    pub compute_hits: u64,
    pub last_ipc_x100: u32,
    pub last_mem_pct: u32,
    pub avg_ipc_x100: u32,
    pub avg_mem_pct: u32,
    pub l2_bully_hits: u64,
    pub last_l2_mpki: u32,
    pub avg_l2_mpki: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ChaosBinderState {
    pub sync_txns: u64,
    pub chain_hops: u64,
    pub async_bg_txns: u64,
    pub sel_hits: u64,
    pub recv_hits: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ChaosGpuState {
    pub last_busy_ts: u64,
    pub last_submit_ts: u64,
    pub busy_pct: u32,
    pub util_ewma: u32,
    pub freq_mhz: u32,
    pub pwrlevel: u32,
    pub therm_max_mhz: u32,
    pub active_waiters: u32,
    pub submit_cnt: u64,
    pub wait_cnt: u64,
    pub busy_samples: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ChaosMpcLut {
    pub lease_expire_ns: u64,
    pub seq: u32,
    pub flags: u32,
    pub c1_promo_util: [[u16; 4]; 4],
    pub headroom_pct: [u16; 4],
    pub c0_perf_cap: [u16; 4],
    pub c1_demote_offset: u16,
    pub c0_t0_floor: u16,
    pub c1_min_perf: u16,
    pub c1_perf_cap: u16,
    pub pack_util_thresh: u16,
    pub dvfs_deadband: u16,
    pub soc_ddr_floor_pct: u16,
    pub regime_id: u16,
    pub pred_power_mw: u32,
    pub meas_power_mw: u32,
    pub dual_lat_x1000: u32,
    pub dual_therm_x1000: u32,
    pub gpu_min_mhz: u16,
    pub gpu_max_mhz: u16,
    pub gpu_headroom_pct: u16,
    pub llcc_boost: u16,
    pub reserved: [u64; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ChaosCpuSnap {
    pub update_ns: u64,
    pub util_ewma: u32,
    pub last_perf: u32,
    pub ipc_x100: u16,
    pub mem_stall_pct: u8,
    pub active_tier: u8,
    pub is_busy: u8,
    pub pad: [u8; 3],
    pub busy_total_ns: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct ChaosTouchState {
    pub last_touch_ns: u64,
    pub touch_until_ns: u64,
    pub pulses: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ChaosStats {
    pub cnt: [u64; STAT_NR],
}

impl Default for ChaosStats {
    fn default() -> Self {
        Self { cnt: [0u64; STAT_NR] }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ChaosTopo {
    pub c0_mask: u32,
    pub c1_mask: u32,
    pub pack_mask: u32,
    pub c0_cap: u32,
    pub c1_cap: u32,
    pub c0_scale: u32,
    pub c0_fmin_perf: u32,
    pub c1_fmin_perf: u32,
    pub c0_rep_cpu: u32,
    pub c1_rep_cpu: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct ChaosFrameSample {
    pub seq: u64,
    pub done_ns: u64,
    pub dt_us: u32,
    pub gpu_e2e_us: u32,
    pub ctx_id: u32,
    pub tgid_flags: u32,
}

impl ChaosFrameSample {
    #[inline]
    pub fn tgid(&self) -> u32 {
        self.tgid_flags & 0x00ff_ffff
    }
    #[inline]
    pub fn is_comp(&self) -> bool {
        (self.tgid_flags & (1u32 << 24)) != 0
    }
    #[inline]
    pub fn valid_dt(&self) -> bool {
        (self.tgid_flags & (1u32 << 25)) != 0
    }
    #[inline]
    pub fn is_sde_crtc(&self) -> bool {
        (self.tgid_flags & (1u32 << 26)) != 0
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct ChaosFrameHdr {
    pub write_idx: u64,
    pub eof_queued: u64,
    pub eof_done: u64,
    pub rej_non_eof: u64,
    pub rej_marker_sync: u64,
    pub rej_dup_eof: u64,
    pub rej_gap_pause: u64,
    pub sde_underruns: u64,
    pub sde_commits: u64,
    pub last_crtc_ns: u64,
    pub last_vk_ts_ns: u64,
    pub last_vk_tgid: u32,
    pub pad0: u32,
}

const _: () = assert!(size_of::<ChaosCfg>() == 108);
const _: () = assert!(size_of::<ChaosPmuState>() == 56);
const _: () = assert!(size_of::<ChaosBinderState>() == 40);
const _: () = assert!(size_of::<ChaosVsyncState>() == 40);
const _: () = assert!(size_of::<ChaosLockState>() == 40);
const _: () = assert!(size_of::<ChaosMpcLut>() == 128);
const _: () = assert!(size_of::<ChaosCpuSnap>() == 32);
const _: () = assert!(size_of::<ChaosGpuState>() == 64);
const _: () = assert!(size_of::<ChaosTouchState>() == 24);
const _: () = assert!(size_of::<ChaosStats>() == 464);
const _: () = assert!(size_of::<ChaosTopo>() == 40);
const _: () = assert!(size_of::<ChaosFrameSample>() == 32);
const _: () = assert!(size_of::<ChaosFrameHdr>() == 96);

pub const PRESET_AUTO: ChaosCfg = ChaosCfg {
    profile_id: PROFILE_AUTO,
    headroom_pct: 112,
    c0_t0_floor: 0,
    c1_min_perf: 0,
    c1_promote_util: 660,
    c1_demote_util: 480,
    c1_promote_uclamp: 640,
    c1_stay_ms: 20,
    t0_uclamp_min: 128,
    t1_burst_us: 1500,
    t3_uclamp_max: 384,
    t3_perf_cap: 520,
    slice_t0_us: 3000,
    slice_t2_us: 5000,
    slice_c1_us: 6000,
    crit_inherit_ms: 8,
    pack_util_thresh: 240,
    pack_enable: 1,
    c1_overflow_t0: 1,
    dvfs_deadband: 52,
    t3_cpuset_bg: 1,
    use_vendor_hints: 1,
    gpu_synergy: 1,
    pmu_synergy: 1,
    binder_synergy: 1,
    vsync_synergy: 1,
    lock_synergy: 1,
};

pub const PRESET_BALANCED: ChaosCfg = ChaosCfg {
    profile_id: PROFILE_BALANCED,
    headroom_pct: 110,
    c0_t0_floor: 235,
    c1_min_perf: 0,
    c1_promote_util: 760,
    c1_demote_util: 520,
    c1_promote_uclamp: 560,
    c1_stay_ms: 32,
    t0_uclamp_min: 128,
    t1_burst_us: 1500,
    t3_uclamp_max: 384,
    t3_perf_cap: 580,
    slice_t0_us: 3000,
    slice_t2_us: 5000,
    slice_c1_us: 6000,
    crit_inherit_ms: 8,
    pack_util_thresh: 220,
    pack_enable: 1,
    c1_overflow_t0: 1,
    dvfs_deadband: 24,
    t3_cpuset_bg: 1,
    use_vendor_hints: 1,
    gpu_synergy: 1,
    pmu_synergy: 1,
    binder_synergy: 1,
    vsync_synergy: 1,
    lock_synergy: 1,
};

pub const PRESET_PERFORMANCE: ChaosCfg = ChaosCfg {
    profile_id: PROFILE_PERFORMANCE,
    headroom_pct: 125,
    c0_t0_floor: 390,
    c1_min_perf: 280,
    c1_promote_util: 640,
    c1_demote_util: 420,
    c1_promote_uclamp: 440,
    c1_stay_ms: 48,
    t0_uclamp_min: 96,
    t1_burst_us: 2000,
    t3_uclamp_max: 384,
    t3_perf_cap: 760,
    slice_t0_us: 2500,
    slice_t2_us: 5000,
    slice_c1_us: 8000,
    crit_inherit_ms: 12,
    pack_util_thresh: 140,
    pack_enable: 0,
    c1_overflow_t0: 1,
    dvfs_deadband: 18,
    t3_cpuset_bg: 1,
    use_vendor_hints: 1,
    gpu_synergy: 1,
    pmu_synergy: 1,
    binder_synergy: 1,
    vsync_synergy: 1,
    lock_synergy: 1,
};

pub const PRESET_POWERSAVE: ChaosCfg = ChaosCfg {
    profile_id: PROFILE_POWERSAVE,
    headroom_pct: 104,
    c0_t0_floor: 165,
    c1_min_perf: 0,
    c1_promote_util: 810,
    c1_demote_util: 600,
    c1_promote_uclamp: 700,
    c1_stay_ms: 24,
    t0_uclamp_min: 192,
    t1_burst_us: 1200,
    t3_uclamp_max: 384,
    t3_perf_cap: 450,
    slice_t0_us: 3500,
    slice_t2_us: 5000,
    slice_c1_us: 5000,
    crit_inherit_ms: 6,
    pack_util_thresh: 280,
    pack_enable: 1,
    c1_overflow_t0: 0,
    dvfs_deadband: 28,
    t3_cpuset_bg: 1,
    use_vendor_hints: 1,
    gpu_synergy: 1,
    pmu_synergy: 1,
    binder_synergy: 1,
    vsync_synergy: 1,
    lock_synergy: 1,
};

pub struct TuneField {
    pub name: &'static str,
    pub min_val: u32,
    pub max_val: u32,
    pub get: fn(&ChaosCfg) -> u32,
    pub set: fn(&mut ChaosCfg, u32),
}

macro_rules! tune_field {
    ($f:ident, $lo:expr, $hi:expr) => {
        TuneField {
            name: stringify!($f),
            min_val: $lo,
            max_val: $hi,
            get: |c| c.$f,
            set: |c, v| c.$f = v,
        }
    };
}

pub const TUNE_TABLE: &[TuneField] = &[
    tune_field!(headroom_pct, 100, 150),
    tune_field!(c0_t0_floor, 0, 1024),
    tune_field!(c1_min_perf, 0, 1024),
    tune_field!(c1_promote_util, 128, 1024),
    tune_field!(c1_demote_util, 0, 1024),
    tune_field!(c1_promote_uclamp, 0, 1024),
    tune_field!(c1_stay_ms, 0, 500),
    tune_field!(t0_uclamp_min, 1, 1024),
    tune_field!(t1_burst_us, 200, 10000),
    tune_field!(t3_uclamp_max, 0, 1024),
    tune_field!(t3_perf_cap, 0, 1024),
    tune_field!(slice_t0_us, 500, 20000),
    tune_field!(slice_t2_us, 1000, 20000),
    tune_field!(slice_c1_us, 1000, 30000),
    tune_field!(crit_inherit_ms, 0, 100),
    tune_field!(pack_util_thresh, 0, 1024),
    tune_field!(pack_enable, 0, 1),
    tune_field!(c1_overflow_t0, 0, 1),
    tune_field!(dvfs_deadband, 0, 128),
    tune_field!(t3_cpuset_bg, 0, 1),
    tune_field!(use_vendor_hints, 0, 1),
    tune_field!(gpu_synergy, 0, 1),
    tune_field!(pmu_synergy, 0, 1),
    tune_field!(binder_synergy, 0, 1),
    tune_field!(vsync_synergy, 0, 1),
    tune_field!(lock_synergy, 0, 1),
];

pub fn profile_name(id: u32) -> &'static str {
    match id {
        PROFILE_AUTO => "auto",
        PROFILE_BALANCED => "balanced",
        PROFILE_PERFORMANCE => "performance",
        PROFILE_POWERSAVE => "powersave",
        _ => "custom",
    }
}

pub fn get_profile_preset(name: &str) -> Option<ChaosCfg> {
    match name {
        "auto" => Some(PRESET_AUTO),
        "balanced" => Some(PRESET_BALANCED),
        "performance" | "perf" => Some(PRESET_PERFORMANCE),
        "powersave" | "eco" => Some(PRESET_POWERSAVE),
        _ => None,
    }
}

pub const SIGINT: i32 = 2;
pub const SIGTERM: i32 = 15;
pub const O_RDWR: i32 = 2;
pub const PERF_TYPE_RAW: u32 = 4;

#[cfg(target_arch = "aarch64")]
const SYS_PERF_EVENT_OPEN: isize = 241;
#[cfg(target_arch = "x86_64")]
const SYS_PERF_EVENT_OPEN: isize = 298;

#[repr(C, align(8))]
struct PerfEventAttrRaw {
    buf: [u8; 144],
}

pub fn open_pmu_event(cpu: i32, pmu_type: u32, config: u64) -> i32 {
    let mut a = PerfEventAttrRaw { buf: [0u8; 144] };
    a.buf[0..4].copy_from_slice(&pmu_type.to_ne_bytes());
    a.buf[4..8].copy_from_slice(&144u32.to_ne_bytes());
    a.buf[8..16].copy_from_slice(&config.to_ne_bytes());
    // bitfield at offset 40: exclude_hv is bit 6 (0x40) on little-endian Linux perf_event_attr
    a.buf[40] = 0x40;
    unsafe { syscall(SYS_PERF_EVENT_OPEN, &a as *const PerfEventAttrRaw, -1i32, cpu, -1i32, 0usize) as i32 }
}

static STOP_REQ: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_sig(_s: i32) {
    STOP_REQ.store(true, Ordering::Relaxed);
}

pub fn reset_and_install_signals() {
    STOP_REQ.store(false, Ordering::Relaxed);
    unsafe {
        signal(SIGTERM, handle_sig);
        signal(SIGINT, handle_sig);
    }
}

pub fn stop_requested() -> bool {
    STOP_REQ.load(Ordering::Relaxed)
}

extern "C" {
    pub fn syscall(num: isize, ...) -> isize;
    pub fn close(fd: i32) -> i32;
    pub fn kill(pid: i32, sig: i32) -> i32;
    pub fn fork() -> i32;
    pub fn setsid() -> i32;
    pub fn open(path: *const u8, flags: i32, ...) -> i32;
    pub fn dup2(oldfd: i32, newfd: i32) -> i32;
    pub fn nice(inc: i32) -> i32;
    pub fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

#[cfg(not(test))]
extern "C" {
    pub fn chaos_ffi_open_load(topo: *const ChaosTopo, err_out: *mut i32) -> *mut c_void;
    pub fn chaos_ffi_destroy(skel: *mut c_void);
    pub fn chaos_ffi_seed_cfg(skel: *mut c_void, cfg: *const ChaosCfg) -> i32;
    pub fn chaos_ffi_attach_ops(skel: *mut c_void) -> *mut c_void;
    pub fn chaos_ffi_link_pin(link: *mut c_void, path: *const u8) -> i32;
    pub fn chaos_ffi_link_destroy(link: *mut c_void);
    pub fn chaos_ffi_pin_core_maps(skel: *mut c_void);
    pub fn chaos_ffi_attach_gpu(skel: *mut c_void, links: *mut *mut c_void, pin: bool) -> i32;
    pub fn chaos_ffi_attach_binder(skel: *mut c_void, links: *mut *mut c_void, pin: bool) -> i32;
    pub fn chaos_ffi_update_pmu_cpu(skel: *mut c_void, cpu: u32, fd_c: i32, fd_i: i32, fd_s: i32, fd_l2: i32) -> i32;
    pub fn chaos_ffi_attach_pmu(skel: *mut c_void, pin: bool) -> *mut c_void;
    pub fn chaos_ffi_attach_vsync(skel: *mut c_void, pin: bool) -> *mut c_void;
    pub fn chaos_ffi_attach_touch(skel: *mut c_void, pin: bool) -> *mut c_void;
    pub fn chaos_ffi_attach_lock(skel: *mut c_void, links: *mut *mut c_void, pin: bool) -> i32;
    pub fn chaos_ffi_read_states(
        skel: *mut c_void,
        gs: *mut ChaosGpuState,
        ps: *mut ChaosPmuState,
        bs: *mut ChaosBinderState,
        vs: *mut ChaosVsyncState,
        ls: *mut ChaosLockState,
    );
    pub fn chaos_ffi_obj_get(path: *const u8) -> i32;
    pub fn chaos_ffi_map_lookup(fd: i32, key: *const c_void, val: *mut c_void) -> i32;
    pub fn chaos_ffi_map_lookup_compat(fd: i32, key: *const c_void, val: *mut c_void, val_sz: u32) -> i32;
    pub fn chaos_ffi_stats_sum_compat(fd: i32, sums: *mut u64, nr_stats: u32) -> i32;
    pub fn chaos_ffi_map_update(fd: i32, key: *const c_void, val: *const c_void) -> i32;
    pub fn chaos_ffi_num_possible_cpus() -> i32;
    pub fn chaos_ffi_frame_open_attach(pin_maps: bool, attached_out: *mut i32) -> *mut c_void;
    pub fn chaos_ffi_frame_detach(handle: *mut c_void);
    pub fn chaos_ffi_frame_read_hdr(handle: *mut c_void, out: *mut ChaosFrameHdr) -> i32;
    pub fn chaos_ffi_frame_read_slot(handle: *mut c_void, idx: u32, out: *mut ChaosFrameSample) -> i32;
}

#[cfg(test)]
pub unsafe fn chaos_ffi_open_load(_: *const ChaosTopo, _: *mut i32) -> *mut c_void { std::ptr::null_mut() }
#[cfg(test)]
pub unsafe fn chaos_ffi_destroy(_: *mut c_void) {}
#[cfg(test)]
pub unsafe fn chaos_ffi_seed_cfg(_: *mut c_void, _: *const ChaosCfg) -> i32 { -1 }
#[cfg(test)]
pub unsafe fn chaos_ffi_attach_ops(_: *mut c_void) -> *mut c_void { std::ptr::null_mut() }
#[cfg(test)]
pub unsafe fn chaos_ffi_link_pin(_: *mut c_void, _: *const u8) -> i32 { -1 }
#[cfg(test)]
pub unsafe fn chaos_ffi_link_destroy(_: *mut c_void) {}
#[cfg(test)]
pub unsafe fn chaos_ffi_pin_core_maps(_: *mut c_void) {}
#[cfg(test)]
pub unsafe fn chaos_ffi_attach_gpu(_: *mut c_void, _: *mut *mut c_void, _: bool) -> i32 { 0 }
#[cfg(test)]
pub unsafe fn chaos_ffi_attach_binder(_: *mut c_void, _: *mut *mut c_void, _: bool) -> i32 { 0 }
#[cfg(test)]
pub unsafe fn chaos_ffi_update_pmu_cpu(_: *mut c_void, _: u32, _: i32, _: i32, _: i32, _: i32) -> i32 { -1 }
#[cfg(test)]
pub unsafe fn chaos_ffi_attach_pmu(_: *mut c_void, _: bool) -> *mut c_void { std::ptr::null_mut() }
#[cfg(test)]
pub unsafe fn chaos_ffi_attach_vsync(_: *mut c_void, _: bool) -> *mut c_void { std::ptr::null_mut() }
#[cfg(test)]
pub unsafe fn chaos_ffi_attach_touch(_: *mut c_void, _: bool) -> *mut c_void { std::ptr::null_mut() }
#[cfg(test)]
pub unsafe fn chaos_ffi_attach_lock(_: *mut c_void, _: *mut *mut c_void, _: bool) -> i32 { 0 }
#[cfg(test)]
pub unsafe fn chaos_ffi_read_states(_: *mut c_void, _: *mut ChaosGpuState, _: *mut ChaosPmuState, _: *mut ChaosBinderState, _: *mut ChaosVsyncState, _: *mut ChaosLockState) {}
#[cfg(test)]
pub unsafe fn chaos_ffi_obj_get(_: *const u8) -> i32 { -1 }
#[cfg(test)]
pub unsafe fn chaos_ffi_map_lookup(_: i32, _: *const c_void, _: *mut c_void) -> i32 { -1 }
#[cfg(test)]
pub unsafe fn chaos_ffi_map_lookup_compat(_: i32, _: *const c_void, _: *mut c_void, _: u32) -> i32 { -1 }
#[cfg(test)]
pub unsafe fn chaos_ffi_stats_sum_compat(_: i32, _: *mut u64, _: u32) -> i32 { -1 }
#[cfg(test)]
pub unsafe fn chaos_ffi_map_update(_: i32, _: *const c_void, _: *const c_void) -> i32 { -1 }
#[cfg(test)]
pub unsafe fn chaos_ffi_num_possible_cpus() -> i32 { CHAOS_NR_CPUS as i32 }
#[cfg(test)]
pub unsafe fn chaos_ffi_frame_open_attach(_: bool, attached_out: *mut i32) -> *mut c_void {
    if !attached_out.is_null() { *attached_out = 0; }
    std::ptr::null_mut()
}
#[cfg(test)]
pub unsafe fn chaos_ffi_frame_detach(_: *mut c_void) {}
#[cfg(test)]
pub unsafe fn chaos_ffi_frame_read_hdr(_: *mut c_void, _: *mut ChaosFrameHdr) -> i32 { -1 }
#[cfg(test)]
pub unsafe fn chaos_ffi_frame_read_slot(_: *mut c_void, _: u32, _: *mut ChaosFrameSample) -> i32 { -1 }
