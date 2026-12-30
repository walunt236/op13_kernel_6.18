//! 3-step receding-horizon constrained MPC optimizer + coupled-rail C0<->C1 LUT synthesizer.

use crate::abi::{
    pack_bus_policy_flags, ChaosMpcLut, CHAOS_MCLASS_BALANCED, CHAOS_MCLASS_COMPUTE,
    CHAOS_MCLASS_GPU, CHAOS_MCLASS_MEMWALL, CHAOS_MPC_F_ACTIVE, CHAOS_MPC_F_C1_SANCTUARY,
    CHAOS_MPC_F_FRAME_LIVE, CHAOS_MPC_F_LAT_BOOST, CHAOS_MPC_F_PARETO, CHAOS_MPC_F_RLS_LIVE,
    CHAOS_MPC_F_THERM_GUARD,
};
use crate::energy::{
    bus_rail_power_mw, freq_elasticity, oled_display_power_mw, EnergyModel, RLS_STATE_PATH,
    SM8750_DDR_OPPS_MHZ, SM8750_LLCC_OPPS_MHZ,
};
use crate::frame::{Bottleneck, FrameClosedLoop, FrameControlOut, FrameInput, FramePackedSummary};
use crate::sensors::TickTelemetry;

pub const MPC_LEASE_NS: u64 = 1_200_000_000; // 1.2 s fail-safe lease (absorbs PMIC glink read jitter)
pub const MPC_SOFT_SOC_TEMP_C: f64 = 78.0; // Oryon SM8750 bursts hit 70-75C with cool skin
pub const MPC_SOFT_SKIN_TEMP_C: f64 = 42.0;
const LAT_TARGET_RATE: f64 = 0.015; // Target <= 1.5% weighted T0 wakeups >= 500us

/// Regime IDs exported in `chaos_mpc_lut.regime_id`.
pub const REGIME_IDLE: u16 = 0;
pub const REGIME_UI: u16 = 1;
pub const REGIME_MIXED: u16 = 2;
pub const REGIME_COMPUTE: u16 = 3;
pub const REGIME_MEMWALL: u16 = 4;
pub const REGIME_GAME: u16 = 5;
pub const REGIME_THERMAL: u16 = 6;

pub fn regime_name(id: u16) -> &'static str {
    match id {
        REGIME_IDLE => "idle",
        REGIME_UI => "ui",
        REGIME_MIXED => "mixed",
        REGIME_COMPUTE => "compute",
        REGIME_MEMWALL => "memwall",
        REGIME_GAME => "game",
        REGIME_THERMAL => "thermal",
        _ => "unknown",
    }
}

/// Canonical micro-architecture class descriptors: (ipc, mem_stall_frac).
const MCLASS_PROFILES: [(f64, f64); 4] = [
    (1.35, 0.08), // 0: BALANCED
    (2.35, 0.04), // 1: COMPUTE (high IPC, low stall -> high freq elasticity)
    (0.85, 0.38), // 2: MEMWALL (DRAM stalled -> low freq elasticity)
    (1.15, 0.22), // 3: GPU-BOUND (GPU frame paced -> extra CPU MHz wasted)
];

/// Sibling-bucket models: (n_other_c0_cores, per_sibling_baseline_util).
const SIB_BUCKETS: [(f64, f64); 4] = [
    (0.0, 0.0),   // 0: solo on C0 (no sibling rail penalty!)
    (1.0, 240.0), // 1: 1 active sibling
    (2.5, 290.0), // 2: 2..3 active siblings
    (4.0, 330.0), // 3: 4..5 active siblings (severe C0 shared-rail coupling!)
];

pub struct MpcController {
    pub em: EnergyModel,
    pub dual_lat: f64,
    pub dual_therm: f64,
    pub solve_seq: u32,
    pub last_pred_mw: f64,
    pub last_meas_mw: f64,
    pub last_regime: u16,
    prev_t_c0: f64,
    prev_t_c1: f64,
    therm_seeded: bool,
    therm_dt_s: f64,
    last_d_tc0: f64,
    last_d_tc1: f64,
    prev_lut: ChaosMpcLut,
    saved_rls_updates: u64,
    // 1Hz fuel-gauge synchronized RLS accumulator (prevents 10Hz-vs-1Hz lag corruption).
    rls_phi_sum: [f64; crate::energy::RLS_DIM],
    rls_off_sum: f64,
    rls_phi_n: u32,
    rls_window_s: f64,
    rls_c01_min: f64,
    rls_c01_max: f64,
    rls_prev_meas_mw: f64,
    last_ddr_idx: usize,
    last_llcc_idx: usize,
    // Display/suspend sampling hygiene (prevents screen-off & OLED step bias in RLS).
    prev_screen_on: bool,
    prev_brightness_norm: f64,
    bl_settle_ticks: u32,
    display_seeded: bool,
    // M11 Race-to-Pace GPU effective-work tracker & steady high-cliff counter.
    gpu_work_ewma_mhz: f64,
    gpu_pace_streak: u8,
    // Hysteresis dwell counter for REGIME_GAME (prevents single-tick flapping on inter-frame dips).
    game_hold_ticks: u8,
    // M12 Frame-Time Closed-Loop Full-SoC Pareto controller.
    pub frame: FrameClosedLoop,
    // M18 kernel capability: true only when /proc/chaos_soc exposes dcvs_fp= (safe on M17 kernels).
    pub has_dcvs_fp: bool,
    // True when Oryon-1 Prime C1 4.20/4.32 GHz boost OPPs are unlocked via cpufreq/boost=1.
    // Guarded to cool non-game bursts only (caps to 4.09 GHz perf=969 when warm or in REGIME_GAME).
    pub c1_boost_unlocked: bool,
}

impl MpcController {
    pub fn new(em: EnergyModel) -> Self {
        let saved_rls_updates = em.rls_updates;
        Self {
            em,
            dual_lat: 0.0,
            dual_therm: 0.0,
            solve_seq: 0,
            last_pred_mw: 0.0,
            last_meas_mw: 0.0,
            last_regime: REGIME_IDLE,
            prev_t_c0: 38.0,
            prev_t_c1: 38.0,
            therm_seeded: false,
            therm_dt_s: 0.0,
            last_d_tc0: 0.0,
            last_d_tc1: 0.0,
            prev_lut: ChaosMpcLut::default(),
            saved_rls_updates,
            rls_phi_sum: [0.0; crate::energy::RLS_DIM],
            rls_off_sum: 0.0,
            rls_phi_n: 0,
            rls_window_s: 0.0,
            rls_c01_min: f64::MAX,
            rls_c01_max: 0.0,
            rls_prev_meas_mw: 0.0,
            last_ddr_idx: 0,
            last_llcc_idx: 0,
            prev_screen_on: true,
            prev_brightness_norm: 0.5,
            bl_settle_ticks: 0,
            display_seeded: false,
            gpu_work_ewma_mhz: 0.0,
            gpu_pace_streak: 0,
            game_hold_ticks: 0,
            frame: FrameClosedLoop::new(),
            has_dcvs_fp: true,
            c1_boost_unlocked: false,
        }
    }

    pub fn reset_rls_window(&mut self) {
        self.rls_phi_sum = [0.0; crate::energy::RLS_DIM];
        self.rls_off_sum = 0.0;
        self.rls_phi_n = 0;
        self.rls_window_s = 0.0;
        self.rls_c01_min = f64::MAX;
        self.rls_c01_max = 0.0;
        self.rls_prev_meas_mw = 0.0;
    }

    pub fn reset_rls_live(&mut self) {
        self.em.reset_rls();
        self.reset_rls_window();
        self.saved_rls_updates = 0;
    }

    pub fn maybe_persist_rls(&mut self) {
        if self.em.rls_updates >= self.saved_rls_updates + 5 {
            self.em.save_rls_state(RLS_STATE_PATH);
            self.saved_rls_updates = self.em.rls_updates;
        }
    }

    /// Execute one closed-loop MPC tick (100ms):
    /// 1) Online RLS energy-model identification (strictly frozen on USB/charging).
    /// 2) 3-step receding-horizon thermal & latency prediction + Lagrangian dual update.
    /// 3) Coupled-rail C0<->C1 marginal-energy 4x4 LUT synthesis + smooth DVFS control law.
    pub fn step(&mut self, tel: &TickTelemetry) -> ChaosMpcLut {
        self.solve_seq = self.solve_seq.wrapping_add(1);

        // 0. Suspend-resume & display/backlight transient hygiene.
        if tel.resumed_from_suspend {
            self.reset_rls_window();
            self.therm_seeded = false;
            self.gpu_work_ewma_mhz = 0.0;
            self.gpu_pace_streak = 0;
            self.game_hold_ticks = 0;
            self.last_regime = REGIME_IDLE;
            self.bl_settle_ticks = 20; // 2.0s settle after S3 suspend wakeup
        }
        if !self.display_seeded {
            self.prev_screen_on = tel.screen_on;
            self.prev_brightness_norm = tel.brightness_norm;
            self.display_seeded = true;
        } else if tel.screen_on != self.prev_screen_on
            || (tel.brightness_norm - self.prev_brightness_norm).abs() > 0.08
        {
            self.reset_rls_window();
            self.bl_settle_ticks = 20; // 2.0s settle while 1Hz fuel gauge adapts to OLED step
            self.prev_screen_on = tel.screen_on;
            self.prev_brightness_norm = tel.brightness_norm;
        } else if self.bl_settle_ticks > 0 {
            let step_ticks = ((tel.dt_s / 0.1).round() as u32).max(1);
            self.bl_settle_ticks = self.bl_settle_ticks.saturating_sub(step_ticks);
        }

        // 0b. M12 frame-time closed-loop hygiene, bottleneck attribution & AIMD Pareto trim.
        let fctl = self.frame.step(&FrameInput {
            now_ns: tel.now_ns,
            screen_on: tel.screen_on,
            resumed_from_suspend: tel.resumed_from_suspend,
            bl_settle_ticks: self.bl_settle_ticks,
            vsync_hz: tel.vsync_hz,
            gpu_busy_pct: tel.gpu_busy_pct,
            c0_busy_cores: tel.c0_busy_cores,
            c1_busy_cores: tel.c1_busy_cores,
            mem_stall_frac: tel.mem_stall_frac,
            avg_l2_mpki: tel.avg_l2_mpki,
            d_sde_underruns: tel.d_sde_underruns,
            obs_attached: tel.frame_obs_attached,
            m12_enabled: tel.m12_enabled,
            touch_active: tel.touch_active,
            samples: &tel.frame_samples,
        });
        let f_target_fps = FramePackedSummary::unpack(fctl.packed).target_fps;

        // 1. Physical energy prediction + bounded online RLS calibration
        //    (strictly frozen on USB/charging, screen-off standby, suspend wakeup, or OLED step).
        let phi = self.em.build_features(
            &tel.c0_tis_delta,
            &tel.c1_tis_delta,
            tel.c0_busy_cores,
            tel.c1_busy_cores,
            tel.gpu_freq_mhz,
            tel.gpu_busy_pct,
            tel.therm.c0_max_c,
            tel.therm.c1_max_c,
            tel.therm.gpu_c,
            tel.ipc,
            tel.mem_stall_frac,
        );
        let bus_traffic = (0.12 * (tel.c0_busy_cores + tel.c1_busy_cores)
            + 0.35 * tel.mem_stall_frac
            + (tel.gpu_busy_pct as f64 / 200.0))
            .clamp(0.05, 1.0);
        let offset_mw = oled_display_power_mw(tel.screen_on, tel.brightness_norm)
            + bus_rail_power_mw(self.last_ddr_idx, self.last_llcc_idx, bus_traffic);
        let pred_mw = self.em.predict_total_mw(&phi, offset_mw);
        let rls_allowed = tel.power.discharging
            && tel.power.meas_power_mw > 150.0
            && tel.screen_on
            && !tel.resumed_from_suspend
            && self.bl_settle_ticks == 0;
        if rls_allowed {
            let c01 = phi[0] + phi[1];
            for i in 0..crate::energy::RLS_DIM {
                self.rls_phi_sum[i] += phi[i];
            }
            self.rls_off_sum += offset_mw;
            self.rls_phi_n += 1;
            self.rls_window_s += tel.dt_s.clamp(0.05, 1.0);
            self.rls_c01_min = self.rls_c01_min.min(c01);
            self.rls_c01_max = self.rls_c01_max.max(c01);

            // Fuel gauge (battery/current_now) refreshes at ~1Hz (~10 ticks of 100ms or ~4 ticks of 250ms).
            // Update RLS once per ~1s window using 1s-averaged phi + OLED/bus offset, rejecting
            // workload step-edges where the fuel gauge's 1s integration window lags behind CPU state.
            let fg_changed = self.rls_prev_meas_mw > 0.0
                && (tel.power.meas_power_mw - self.rls_prev_meas_mw).abs() > 2.0;
            if self.rls_phi_n >= 10
                || self.rls_window_s >= 0.95
                || (fg_changed && (self.rls_phi_n >= 7 || self.rls_window_s >= 0.65))
            {
                let n = self.rls_phi_n as f64;
                let mut phi_avg = [0.0; crate::energy::RLS_DIM];
                for i in 0..crate::energy::RLS_DIM {
                    phi_avg[i] = self.rls_phi_sum[i] / n;
                }
                let off_avg = self.rls_off_sum / n;
                let avg_c01 = phi_avg[0] + phi_avg[1];
                let phi_steady = (self.rls_c01_max - self.rls_c01_min) <= 0.45 * avg_c01 + 140.0;
                let fg_steady = self.rls_prev_meas_mw <= 0.0
                    || (tel.power.meas_power_mw - self.rls_prev_meas_mw).abs() <= 900.0;
                if phi_steady && fg_steady {
                    let _ = self.em.update_rls_with_offset(
                        &phi_avg,
                        tel.power.meas_power_mw,
                        off_avg,
                        true,
                    );
                }
                self.rls_phi_sum = [0.0; crate::energy::RLS_DIM];
                self.rls_off_sum = 0.0;
                self.rls_phi_n = 0;
                self.rls_window_s = 0.0;
                self.rls_c01_min = f64::MAX;
                self.rls_c01_max = 0.0;
                self.rls_prev_meas_mw = tel.power.meas_power_mw;
            }
        } else {
            self.rls_phi_sum = [0.0; crate::energy::RLS_DIM];
            self.rls_off_sum = 0.0;
            self.rls_phi_n = 0;
            self.rls_window_s = 0.0;
            self.rls_c01_min = f64::MAX;
            self.rls_c01_max = 0.0;
            self.rls_prev_meas_mw = 0.0;
        }
        self.last_pred_mw = pred_mw;
        self.last_meas_mw = if tel.power.discharging {
            tel.power.meas_power_mw
        } else {
            0.0
        };

        // 2. 3-step thermal horizon prediction (H=3 -> 300ms lookahead).
        // Sensors decimate thermal sysfs reads to ~300ms and signal `therm_updated`;
        // accumulate dt across held ticks so dT/dt uses the exact measurement interval.
        let dt = tel.dt_s.clamp(0.05, 1.0);
        if !self.therm_seeded {
            self.prev_t_c0 = tel.therm.c0_max_c;
            self.prev_t_c1 = tel.therm.c1_max_c;
            self.therm_dt_s = 0.0;
            self.last_d_tc0 = 0.0;
            self.last_d_tc1 = 0.0;
            self.therm_seeded = true;
        } else {
            self.therm_dt_s = (self.therm_dt_s + dt).clamp(0.05, 2.0);
            let therm_changed = (tel.therm.c0_max_c - self.prev_t_c0).abs() > 1e-4
                || (tel.therm.c1_max_c - self.prev_t_c1).abs() > 1e-4;
            if tel.therm_updated || therm_changed {
                self.last_d_tc0 =
                    ((tel.therm.c0_max_c - self.prev_t_c0) / self.therm_dt_s).clamp(-6.0, 12.0);
                self.last_d_tc1 =
                    ((tel.therm.c1_max_c - self.prev_t_c1) / self.therm_dt_s).clamp(-6.0, 12.0);
                self.prev_t_c0 = tel.therm.c0_max_c;
                self.prev_t_c1 = tel.therm.c1_max_c;
                self.therm_dt_s = 0.0;
            }
        }
        let d_tc0 = self.last_d_tc0;
        let d_tc1 = self.last_d_tc1;

        // First-order thermal dynamics rollout over H=3 steps (0.3s) + power-to-heat drive.
        let p_kw = (pred_mw / 1000.0).clamp(0.2, 8.0);
        let mut pred_t_soc = tel.therm.c0_max_c.max(tel.therm.c1_max_c);
        let slope_soc = d_tc0.max(d_tc1);
        for _h in 0..3 {
            let heat_drive = 0.35 * (p_kw - 2.2).max(0.0) - 0.04 * (pred_t_soc - tel.therm.skin_c).max(0.0);
            pred_t_soc += 0.1 * (0.6 * slope_soc + heat_drive);
        }

        // 3. Lagrangian dual updates for T0/VSYNC deadline & thermal soft-wall constraints.
        let lat_n = tel.d_lat_lt50
            + tel.d_lat_lt200
            + tel.d_lat_lt500
            + tel.d_lat_lt2m
            + tel.d_lat_lt8m
            + tel.d_lat_ge8m;
        let active_load = (tel.c0_busy_cores + tel.c1_busy_cores) >= 0.35;
        // Count true frame-threatening stalls (>= 2ms) plus light weight on 500us..2ms only under
        // real interactive load (lat_n >= 25 => >= 250 T0 wakeups/s). Deep-idle / Dozing wakeups
        // naturally take 400..1200us from PC C-state exit and must never inflate dual_lat.
        let lat_violation = if lat_n >= 25 && active_load {
            let weighted_tail = 0.15 * tel.d_lat_lt2m as f64
                + 2.0 * tel.d_lat_lt8m as f64
                + 6.0 * tel.d_lat_ge8m as f64;
            weighted_tail / lat_n as f64
        } else {
            0.0
        };
        // v7.0 g_vsync.rescues counts per-task wakeups in the last 35% of a frame (normal smooth
        // scrolling produces 0.3..0.6 rescues/pulse). Only treat VSYNC as overload when BOTH
        // rescues/pulse > 1.5 (multi-thread frame squeeze) AND real T0 tail latency is rising.
        let vsync_overload = if tel.d_vsync_pulses >= 3 && lat_violation > 0.01 {
            let ratio = tel.d_vsync_rescues as f64 / tel.d_vsync_pulses as f64;
            ((ratio - 1.5).max(0.0) * 0.04).min(0.08)
        } else {
            0.0
        };
        let lat_err = (lat_violation + vsync_overload) - LAT_TARGET_RATE;
        // Fast boost on real stall; crisp 0.06/tick decay when calm (~2-3s recovery, never latches).
        if lat_err > 0.0 {
            self.dual_lat = (self.dual_lat + 1.5 * lat_err).clamp(0.0, 2.0);
        } else {
            self.dual_lat = (self.dual_lat - 0.06).max(0.0);
        }
        // Orthogonal CPU-only frame boost (never leaks into GPU headroom/spike or DDR floor!).
        let cpu_frame_boost = if fctl.actuate && fctl.bottleneck == Bottleneck::Cpu {
            (0.45 * fctl.jank_severity).clamp(0.10, 0.85)
        } else {
            0.0
        };

        let soc_over = pred_t_soc - MPC_SOFT_SOC_TEMP_C;
        let skin_over = 2.5 * (tel.therm.skin_c - MPC_SOFT_SKIN_TEMP_C);
        let therm_err = soc_over.max(skin_over);
        let therm_step = if therm_err > 0.0 { 0.08 } else { 0.04 };
        self.dual_therm = (self.dual_therm + therm_step * therm_err).clamp(0.0, 3.0);

        // 4. Track live GPU active work (MHz = freq * busy) & classify workload regime via
        //    multi-signal Schmitt-trigger hysteresis model (no 222MHz 2D UI -> GAME false positives).
        let inst_gpu_work_mhz = (tel.gpu_freq_mhz as f64) * (tel.gpu_busy_pct as f64 / 100.0);
        if tel.gpu_freq_mhz == 0 || tel.gpu_busy_pct == 0 {
            self.gpu_work_ewma_mhz *= 0.65;
            if self.gpu_work_ewma_mhz < 15.0 {
                self.gpu_work_ewma_mhz = 0.0;
            }
            self.gpu_pace_streak = 0;
        } else if self.gpu_work_ewma_mhz < 1.0 {
            self.gpu_work_ewma_mhz = inst_gpu_work_mhz;
        } else {
            // Fast attack on load spikes (0.50), gentle decay when steady (0.25).
            let alpha = if inst_gpu_work_mhz > self.gpu_work_ewma_mhz { 0.50 } else { 0.25 };
            self.gpu_work_ewma_mhz += alpha * (inst_gpu_work_mhz - self.gpu_work_ewma_mhz);
        }

        let regime = self.classify_regime(tel, &fctl, inst_gpu_work_mhz);
        self.last_regime = regime;

        // 5. Coupled-rail C0 <-> C1 marginal-energy LUT synthesis across [sib_bucket][mclass].
        let mut c1_promo_util = self.solve_c1_promo_matrix(tel);
        if cpu_frame_boost > 0.0 {
            let bal_drop = (85.0 * cpu_frame_boost).round() as u16;
            let cmp_drop = (55.0 * cpu_frame_boost).round() as u16;
            for s in 0..4 {
                c1_promo_util[s][CHAOS_MCLASS_BALANCED] =
                    c1_promo_util[s][CHAOS_MCLASS_BALANCED].saturating_sub(bal_drop).max(460);
                c1_promo_util[s][CHAOS_MCLASS_COMPUTE] =
                    c1_promo_util[s][CHAOS_MCLASS_COMPUTE].saturating_sub(cmp_drop).max(440);
            }
        }
        if tel.touch_active && self.dual_therm < 0.55 {
            for s in 0..4 {
                c1_promo_util[s][CHAOS_MCLASS_BALANCED] =
                    c1_promo_util[s][CHAOS_MCLASS_BALANCED].saturating_sub(40).max(520);
                c1_promo_util[s][CHAOS_MCLASS_GPU] =
                    c1_promo_util[s][CHAOS_MCLASS_GPU].saturating_sub(40).max(560);
            }
        }

        // 6. 3-step receding-horizon optimal DVFS headroom & per-mclass frequency ceilings.
        let (mut headroom_pct, c0_perf_cap, c1_perf_cap) = self.solve_dvfs_controls(tel, regime);
        if cpu_frame_boost > 0.0 {
            let hr_bump = (4.0 * cpu_frame_boost).round() as u16;
            headroom_pct[CHAOS_MCLASS_BALANCED] =
                (headroom_pct[CHAOS_MCLASS_BALANCED] + hr_bump).min(124);
            headroom_pct[CHAOS_MCLASS_COMPUTE] =
                (headroom_pct[CHAOS_MCLASS_COMPUTE] + hr_bump).min(128);
        } else if fctl.actuate
            && fctl.pareto_trim > 0.0
            && !tel.touch_active
            && f_target_fps >= 60
        {
            let hr_trim = (2.0 * fctl.pareto_trim).round() as u16;
            headroom_pct[CHAOS_MCLASS_BALANCED] =
                headroom_pct[CHAOS_MCLASS_BALANCED].saturating_sub(hr_trim).max(108);
            headroom_pct[CHAOS_MCLASS_COMPUTE] =
                headroom_pct[CHAOS_MCLASS_COMPUTE].saturating_sub(hr_trim).max(112);
        }
        if regime == REGIME_IDLE && !tel.touch_active && self.dual_lat < 0.05 && cpu_frame_boost == 0.0 {
            headroom_pct[CHAOS_MCLASS_BALANCED] = headroom_pct[CHAOS_MCLASS_BALANCED].min(104);
            headroom_pct[CHAOS_MCLASS_COMPUTE] = headroom_pct[CHAOS_MCLASS_COMPUTE].min(106);
            headroom_pct[CHAOS_MCLASS_GPU] = headroom_pct[CHAOS_MCLASS_GPU].min(104);
        }
        if tel.touch_active && self.dual_therm < 0.55 {
            headroom_pct[CHAOS_MCLASS_BALANCED] = headroom_pct[CHAOS_MCLASS_BALANCED].max(116);
            headroom_pct[CHAOS_MCLASS_GPU] = headroom_pct[CHAOS_MCLASS_GPU].max(116);
        }

        // 7. Auxiliary continuous controls (T0 floor, C1 min, deadband, packing, DDR hint).
        // When GPU-heavy in a game with light CPU demand and clean T0 latency (and NOT actively
        // touching/panning camera), avoid over-provisioning CPU floors/C1 min while waiting on GPU.
        let gpu_bound_cpu_light = regime == REGIME_GAME
            && !tel.touch_active
            && self.dual_lat < 0.25
            && (tel.gpu_busy_pct >= 65 || self.gpu_work_ewma_mhz >= 350.0)
            && tel.c0_busy_cores < 2.5
            && tel.c1_busy_cores < 0.5;
        let mut raw_t0_floor = if regime == REGIME_GAME {
            if gpu_bound_cpu_light {
                (220.0 - 35.0 * self.dual_therm).clamp(140.0, 240.0)
            } else {
                (290.0 + 60.0 * self.dual_lat - 45.0 * self.dual_therm).clamp(160.0, 390.0)
            }
        } else if regime != REGIME_IDLE && tel.d_t0 >= 25 && self.dual_lat > 0.30 {
            (180.0 + 120.0 * (self.dual_lat - 0.25) - 40.0 * self.dual_therm).clamp(0.0, 360.0)
        } else {
            0.0
        };
        if cpu_frame_boost > 0.0 && self.dual_therm < 0.6 {
            raw_t0_floor = (raw_t0_floor.max(240.0) + 130.0 * cpu_frame_boost).min(420.0);
        } else if fctl.actuate
            && fctl.pareto_trim > 0.0
            && raw_t0_floor > 0.0
            && !tel.touch_active
            && f_target_fps >= 60
        {
            let min_f = if regime == REGIME_GAME { 140.0 } else { 0.0 };
            raw_t0_floor = (raw_t0_floor - 45.0 * fctl.pareto_trim).max(min_f);
        }
        if tel.touch_active && self.dual_therm < 0.55 {
            let touch_floor = if regime == REGIME_GAME { 320.0 } else { 240.0 };
            raw_t0_floor = raw_t0_floor.max(touch_floor);
        }

        let raw_c1_min = if regime == REGIME_GAME
            && self.dual_therm < 0.5
            && !gpu_bound_cpu_light
            && !(fctl.actuate && fctl.pareto_trim >= 0.35)
        {
            (280.0 + 40.0 * self.dual_lat).clamp(260.0, 360.0)
        } else if f_target_fps >= 90 && cpu_frame_boost >= 0.35 && self.dual_therm < 0.45 {
            // Pre-warm C1 Prime on severe 120Hz UI CPU jank so promoted UI threads don't cold-wake at 1.02GHz.
            220.0
        } else {
            0.0
        };

        // Preserve v8.0's proven 52-unit deadband sweet spot (~78% DVFS set reduction) in normal UI;
        // tighten to 36 only during active gaming or sustained severe latency pressure.
        let raw_deadband: f64 = if regime == REGIME_IDLE {
            64.0
        } else if regime == REGIME_GAME || self.dual_lat > 0.60 {
            36.0
        } else if self.dual_therm > 0.5 {
            58.0
        } else {
            52.0
        };

        let raw_pack: f64 = if regime == REGIME_IDLE || self.dual_therm > 0.4 {
            280.0
        } else if self.dual_lat > 0.5 {
            170.0
        } else {
            240.0
        };

        let mut raw_ddr = if regime == REGIME_MEMWALL || tel.mem_stall_frac >= 0.25 {
            (65.0 + 15.0 * self.dual_lat - 10.0 * self.dual_therm).clamp(40.0, 85.0)
        } else if regime == REGIME_GAME {
            (55.0 + 15.0 * self.dual_lat).clamp(40.0, 80.0)
        } else {
            0.0
        };
        if fctl.actuate && fctl.bottleneck == Bottleneck::Mem {
            raw_ddr = (raw_ddr.max(55.0) + 18.0 * fctl.jank_severity).clamp(60.0, 85.0);
        } else if fctl.actuate
            && fctl.pareto_trim > 0.0
            && regime == REGIME_GAME
            && tel.mem_stall_frac < 0.14
            && tel.avg_l2_mpki < 14
        {
            raw_ddr = (raw_ddr - 25.0 * fctl.pareto_trim).max(30.0);
        }

        let demote_off = (180.0 + 25.0 * self.dual_therm - 20.0 * self.dual_lat).clamp(140.0, 230.0);

        // 8. Joint CPU + GPU Race-to-Pace (M11a) + M12 Frame Pareto + LLCC_CPUSS SCID 32 (M6).
        let gpu_spike = tel.gpu_busy_pct >= 88
            || self.dual_lat >= 0.25
            || (fctl.actuate && fctl.bottleneck == Bottleneck::Gpu);
        let pace_min_freq = if fctl.actuate
            && fctl.pareto_trim >= 0.40
            && fctl.gpu_budget_ratio <= 0.65
        {
            607
        } else if fctl.actuate
            && fctl.pareto_trim >= 0.25
            && fctl.gpu_budget_ratio <= 0.72
        {
            734
        } else {
            850
        };
        if regime == REGIME_GAME
            && !tel.touch_active
            && tel.gpu_freq_mhz >= pace_min_freq
            && tel.gpu_busy_pct <= 70
            && !gpu_spike
        {
            self.gpu_pace_streak = self.gpu_pace_streak.saturating_add(1).min(20);
        } else if tel.gpu_busy_pct >= 86 || gpu_spike || tel.touch_active || regime != REGIME_GAME {
            self.gpu_pace_streak = 0;
        }

        let mut raw_gpu_hr = if regime == REGIME_GAME {
            if gpu_spike {
                (120.0 + 8.0 * self.dual_lat - 5.0 * self.dual_therm).clamp(112.0, 132.0)
            } else if tel.touch_active && self.dual_therm < 0.55 {
                (118.0 + 6.0 * self.dual_lat - 4.0 * self.dual_therm).clamp(114.0, 126.0)
            } else if tel.gpu_freq_mhz >= 850 {
                (110.0 + 6.0 * self.dual_lat - 4.0 * self.dual_therm).clamp(104.0, 118.0)
            } else if tel.gpu_freq_mhz >= 650 {
                (113.0 + 7.0 * self.dual_lat - 5.0 * self.dual_therm).clamp(105.0, 122.0)
            } else {
                (117.0 + 7.0 * self.dual_lat - 5.0 * self.dual_therm).clamp(106.0, 126.0)
            }
        } else if regime == REGIME_IDLE || regime == REGIME_THERMAL {
            106.0
        } else {
            (113.0 + 6.0 * self.dual_lat - 5.0 * self.dual_therm).clamp(105.0, 126.0)
        };
        if fctl.actuate && fctl.bottleneck == Bottleneck::Gpu {
            raw_gpu_hr = (raw_gpu_hr + (6.0 * fctl.jank_severity).clamp(3.0, 10.0)).min(134.0);
        } else if fctl.actuate
            && fctl.pareto_trim > 0.0
            && regime != REGIME_IDLE
            && !tel.touch_active
            && f_target_fps >= 60
        {
            raw_gpu_hr = (raw_gpu_hr - 3.0 * fctl.pareto_trim).max(108.0);
        }

        // Work-driven floor: prevents idle dips without forcing light 2D/menu scenes to 420+ MHz.
        let mut raw_gpu_min: f64 = if regime == REGIME_GAME && self.dual_therm < 0.45 {
            let base_floor = (self.gpu_work_ewma_mhz * 0.85).clamp(240.0, 480.0);
            let lat_bump = if self.dual_lat > 0.35 { 40.0 } else { 0.0 };
            (base_floor + lat_bump).min(520.0)
        } else {
            0.0
        };
        if fctl.actuate && fctl.bottleneck == Bottleneck::Gpu && self.dual_therm < 0.45 {
            let bump = (45.0 * fctl.jank_severity).clamp(25.0, 65.0);
            raw_gpu_min = (raw_gpu_min.max(260.0) + bump).min(540.0);
        } else if fctl.actuate && fctl.pareto_trim > 0.0 && raw_gpu_min > 0.0 {
            raw_gpu_min = (raw_gpu_min * (1.0 - 0.15 * fctl.pareto_trim)).max(220.0);
        }

        // Bit 0 encodes ceiling kind without changing 128B LUT / kfunc ABI:
        // even = hard thermal ceiling (always enforced), odd = soft pace ceiling (5ms spike bypass).
        let therm_gpu_max = if self.dual_therm >= 0.45 || tel.therm.gpu_c >= 76.0 {
            let therm_drive = self.dual_therm.max((tel.therm.gpu_c - 72.0).max(0.0) * 0.25);
            ((1100.0 - 180.0 * (therm_drive - 0.35).max(0.0)).clamp(420.0, 950.0).round() as u16) & !1u16
        } else {
            0u16
        };
        // Thermal cap always takes precedence (even parity -> never bypassed by 5ms spike escape).
        // Soft pace targets ~76% busy (10pp below the 86% abort threshold -> zero self-reset ping-pong),
        // snapped cleanly onto SM8750 Bin-2 RPMh voltage-cliff edges (525/660/832/967 MHz) for max V^2 savings.
        let pace_gpu_max = if therm_gpu_max == 0 && self.gpu_pace_streak >= 5 {
            let min_pace = if fctl.actuate && fctl.pareto_trim >= 0.40 { 525.0 } else { 620.0 };
            let raw_pace = (self.gpu_work_ewma_mhz / 0.76).clamp(min_pace, 967.0);
            (snap_gpu_bin2_cliff(raw_pace) as u16) | 1u16
        } else {
            0u16
        };
        let raw_gpu_max_u16 = if therm_gpu_max > 0 { therm_gpu_max } else { pace_gpu_max };
        let raw_llcc: u16 = if regime == REGIME_MEMWALL
            || tel.mem_stall_frac >= 0.25
            || (fctl.actuate && fctl.bottleneck == Bottleneck::Mem)
            || (regime == REGIME_GAME && self.dual_lat > 0.25)
        {
            2
        } else if regime == REGIME_GAME
            || ((regime == REGIME_MIXED || regime == REGIME_COMPUTE)
                && (tel.c0_busy_cores + tel.c1_busy_cores) >= 1.5)
        {
            1
        } else {
            0
        };

        // M18: 4-rail Lagrangian DDR + LLCC solver (explicit discrete OPPs + memlat/bwmon cliff ceiling)
        // and dynamic Prime C1 sanctuary flag (active under heavy game / frame jank pressure).
        let (ddr_idx, llcc_idx, ddr_ceil_p1, llcc_ceil_p1) = self.solve_bus_rails(tel, regime, &fctl);
        self.last_ddr_idx = ddr_idx as usize;
        self.last_llcc_idx = llcc_idx as usize;
        let c1_sanctuary = (regime == REGIME_GAME && (tel.gpu_busy_pct >= 45 || fctl.active))
            || (fctl.actuate && fctl.jank_severity >= 0.25);

        // Smooth slew-rate damping (w_S control effort regularizer) against previous LUT to eliminate oscillation.
        let lease_ns = if tel.screen_on { MPC_LEASE_NS } else { 2_500_000_000 };
        let mut lut = ChaosMpcLut {
            lease_expire_ns: tel.now_ns.saturating_add(lease_ns),
            seq: self.solve_seq,
            flags: CHAOS_MPC_F_ACTIVE
                | if self.has_dcvs_fp {
                    pack_bus_policy_flags(ddr_idx, llcc_idx, ddr_ceil_p1, llcc_ceil_p1)
                } else {
                    0
                }
                | if c1_sanctuary { CHAOS_MPC_F_C1_SANCTUARY } else { 0 }
                | if self.dual_therm >= 0.35 { CHAOS_MPC_F_THERM_GUARD } else { 0 }
                | if self.dual_lat >= 0.35 { CHAOS_MPC_F_LAT_BOOST } else { 0 }
                | if self.em.rls_updates >= 10 { CHAOS_MPC_F_RLS_LIVE } else { 0 }
                | if fctl.active { CHAOS_MPC_F_FRAME_LIVE } else { 0 }
                | if fctl.actuate && fctl.pareto_trim > 0.05 { CHAOS_MPC_F_PARETO } else { 0 },
            c1_promo_util,
            headroom_pct,
            c0_perf_cap,
            c1_demote_offset: demote_off.round() as u16,
            c0_t0_floor: raw_t0_floor.round() as u16,
            c1_min_perf: raw_c1_min.round() as u16,
            c1_perf_cap,
            pack_util_thresh: raw_pack.round() as u16,
            dvfs_deadband: raw_deadband.round() as u16,
            soc_ddr_floor_pct: raw_ddr.round() as u16,
            regime_id: regime,
            pred_power_mw: pred_mw.round().clamp(0.0, u32::MAX as f64) as u32,
            meas_power_mw: self.last_meas_mw.round().clamp(0.0, u32::MAX as f64) as u32,
            dual_lat_x1000: (self.dual_lat * 1000.0).round() as u32,
            dual_therm_x1000: (self.dual_therm * 1000.0).round() as u32,
            gpu_min_mhz: raw_gpu_min.round() as u16,
            gpu_max_mhz: raw_gpu_max_u16,
            gpu_headroom_pct: raw_gpu_hr.round() as u16,
            llcc_boost: raw_llcc,
            reserved: fctl.packed,
        };

        if self.solve_seq > 1 {
            lut = smooth_lut(&self.prev_lut, &lut);
        }
        let max_eff = lut.gpu_max_mhz & !1u16;
        if max_eff > 0 && lut.gpu_min_mhz > max_eff {
            lut.gpu_min_mhz = max_eff;
        }
        self.prev_lut = lut;
        lut
    }

    /// Multi-signal Schmitt-trigger workload regime classifier.
    /// Uses physical GPU work (freq * busy), screen/touch state, IPC, memory stall + L2 MPKI,
    /// and M12 frame bottleneck with enter/stay hysteresis to prevent single-tick flapping and
    /// eliminate 160-222 MHz 2D UI/video false-positive GAME classification.
    fn classify_regime(
        &mut self,
        tel: &TickTelemetry,
        fctl: &FrameControlOut,
        inst_gpu_work_mhz: f64,
    ) -> u16 {
        let prev = self.last_regime;
        let total_busy = tel.c0_busy_cores + tel.c1_busy_cores;
        let eff_gpu_work = inst_gpu_work_mhz.max(self.gpu_work_ewma_mhz);

        // 1. Thermal protection (enter >= 0.45, hold >= 0.32).
        if self.dual_therm >= 0.45 || (prev == REGIME_THERMAL && self.dual_therm >= 0.32) {
            self.game_hold_ticks = 0;
            return REGIME_THERMAL;
        }

        // 2. Game / heavy 3D (screen-on + physical GPU work floor + brief inter-frame hold).
        if tel.screen_on {
            let enter_game = (tel.gpu_freq_mhz >= 342
                && tel.gpu_busy_pct >= 45
                && eff_gpu_work >= 150.0)
                || (tel.gpu_waiters > 0 && tel.gpu_freq_mhz >= 342 && eff_gpu_work >= 110.0)
                || (fctl.actuate && fctl.bottleneck == Bottleneck::Gpu && tel.gpu_freq_mhz >= 342);
            let stay_game = prev == REGIME_GAME
                && ((tel.gpu_freq_mhz >= 280
                    && eff_gpu_work >= 105.0
                    && tel.gpu_busy_pct >= 28)
                    || (tel.gpu_waiters > 0 && tel.gpu_freq_mhz >= 280));
            if enter_game || stay_game {
                self.game_hold_ticks = 3; // 300ms grace across brief inter-frame dips
                return REGIME_GAME;
            }
            if prev == REGIME_GAME
                && self.game_hold_ticks > 0
                && !(tel.gpu_freq_mhz <= 222 && tel.gpu_busy_pct < 20)
            {
                self.game_hold_ticks -= 1;
                return REGIME_GAME;
            }
        }
        self.game_hold_ticks = 0;

        // 3. Screen-off idle / low-activity idle (touch immediately wakes IDLE -> UI).
        if !tel.screen_on && total_busy < 1.20 {
            return REGIME_IDLE;
        }
        let enter_idle = total_busy < 0.35
            && tel.d_t0 < 20
            && !tel.touch_active
            && eff_gpu_work < 60.0;
        let stay_idle = prev == REGIME_IDLE
            && total_busy < 0.50
            && tel.d_t0 < 30
            && !tel.touch_active
            && eff_gpu_work < 85.0;
        if enter_idle || stay_idle {
            return REGIME_IDLE;
        }

        // 4. Memory-wall (DRAM stall + L2 MPKI / native AMU / M12 Mem bottleneck with hysteresis).
        let enter_memwall = (tel.mem_stall_frac >= 0.24 && tel.ipc <= 1.25 && total_busy >= 0.40)
            || (tel.mem_stall_frac >= 0.20
                && tel.avg_l2_mpki >= 18
                && tel.ipc <= 1.30
                && total_busy >= 0.60)
            || (tel.amu_active && tel.amu_memwall_cpus >= 1 && total_busy >= 0.60)
            || (fctl.actuate && fctl.bottleneck == Bottleneck::Mem);
        let stay_memwall = prev == REGIME_MEMWALL
            && ((tel.mem_stall_frac >= 0.18 && tel.ipc <= 1.35 && total_busy >= 0.35)
                || (tel.amu_active && tel.amu_memwall_cpus >= 1 && total_busy >= 0.35));
        if enter_memwall || stay_memwall {
            return REGIME_MEMWALL;
        }

        // 5. Compute-bound (high IPC, low memory stall, active core work).
        let enter_compute = tel.ipc >= 1.85 && total_busy >= 1.20 && tel.mem_stall_frac < 0.18;
        let stay_compute = prev == REGIME_COMPUTE
            && tel.ipc >= 1.65
            && total_busy >= 0.95
            && tel.mem_stall_frac < 0.22;
        if enter_compute || stay_compute {
            return REGIME_COMPUTE;
        }

        // 6. Mixed multi-threaded vs Interactive UI (screen-off heavy work is MIXED, never UI).
        if !tel.screen_on {
            return REGIME_MIXED;
        }
        let enter_mixed = (!tel.touch_active && (tel.c0_busy_cores >= 2.0 || total_busy >= 2.40))
            || (tel.touch_active && total_busy >= 3.20);
        let stay_mixed = prev == REGIME_MIXED
            && (tel.c0_busy_cores >= 1.50 || total_busy >= 1.90);
        if enter_mixed || stay_mixed {
            return REGIME_MIXED;
        }

        REGIME_UI
    }

    /// Solve exact SM8750 coupled-rail C0<->C1 marginal-energy crossover threshold
    /// `c1_promo_util[sib_bucket][mclass]`.
    fn solve_c1_promo_matrix(&self, tel: &TickTelemetry) -> [[u16; 4]; 4] {
        let mut mat = [[760u16; 4]; 4];
        let t_c0 = tel.therm.c0_max_c;
        let t_c1 = tel.therm.c1_max_c;
        // Live sibling util calibration (blends canonical bucket floor with live C0 avg util).
        let live_c0_u = tel.c0_avg_util.clamp(160.0, 520.0);

        for (s_idx, &(n_sib, base_sib_u)) in SIB_BUCKETS.iter().enumerate() {
            let sib_u = if n_sib > 0.0 {
                0.65 * base_sib_u + 0.35 * live_c0_u
            } else {
                0.0
            };
            let sum_sib_u = n_sib * sib_u;

            for (m_idx, &(m_ipc, m_stall)) in MCLASS_PROFILES.iter().enumerate() {
                let alpha = freq_elasticity(m_ipc, m_stall);
                // Effective C1 benefit factor: high-IPC compute tasks gain full C1 IPC/clock advantage;
                // memwall/GPU tasks get poor return on C1's extra voltage/frequency.
                let c1_eff_gain = match m_idx {
                    CHAOS_MCLASS_COMPUTE => 1.12 * alpha,
                    CHAOS_MCLASS_BALANCED => 1.00 * alpha,
                    CHAOS_MCLASS_GPU => 0.72 * alpha,
                    CHAOS_MCLASS_MEMWALL => 0.62 * alpha,
                    _ => alpha,
                };

                // Deadline urgency discounts C1 cost; thermal pressure & hot C1 penalize C1 wake.
                let deadline_discount = (1.0 - 0.14 * self.dual_lat).clamp(0.72, 1.0);
                let therm_c1_pen = 1.0
                    + 0.16 * self.dual_therm
                    + 0.015 * (t_c1 - t_c0).max(0.0);

                // Fixed C1 cluster wakeup / L2 migration overhead (mW-equivalent).
                let c1_wake_overhead_mw = if tel.c1_busy_cores < 0.15 { 130.0 } else { 35.0 };

                let p_sib_only = self.em.coupled_cluster_power_mw(
                    0, sib_u, sum_sib_u, n_sib, t_c0, 1.35, 0.08,
                );

                let mut chosen = 900u16;
                // Sweep candidate task demand u from 480 to 900 in steps of 20.
                let mut u = 480u32;
                while u <= 900 {
                    let uf = u as f64;
                    // Cost of keeping task on C0 (drags all n_sib siblings' shared voltage rail!).
                    let rail_c0 = uf.max(sib_u).min(836.0);
                    let p_stay_total = self.em.coupled_cluster_power_mw(
                        0,
                        rail_c0,
                        sum_sib_u + uf,
                        n_sib + 1.0,
                        t_c0,
                        m_ipc,
                        m_stall,
                    );
                    let dp_c0 = (p_stay_total - p_sib_only).max(1.0);
                    // Overflow penalty if task demand exceeds C0's 836 ceiling (deadline risk!).
                    let c0_sat_pen = if uf > 810.0 {
                        1.0 + 0.018 * (uf - 810.0) * c1_eff_gain
                    } else {
                        1.0
                    };
                    let cost_stay_c0 = dp_c0 * c0_sat_pen;

                    // Cost of placing task on C1 (C0 siblings stay at low sib_u!).
                    let p_move_c1 = self.em.coupled_cluster_power_mw(
                        1, uf, uf, 1.0, t_c1, m_ipc, m_stall,
                    ) + c1_wake_overhead_mw;
                    // Adjust C1 effective cost inversely by c1_eff_gain (low elasticity -> C1 looks expensive!).
                    let cost_move_c1 =
                        (p_move_c1 / c1_eff_gain.max(0.35)) * deadline_discount * therm_c1_pen;

                    if cost_move_c1 <= cost_stay_c0 {
                        chosen = u as u16;
                        break;
                    }
                    u += 20;
                }

                // Enforce physical guardrails per microarch class.
                // v11.0: Unlock our 0-IRQ 4.09 GHz Prime cores (CPU 6-7) for crisp UI/app launches:
                // - BALANCED drops from [775,730,660,580] -> [660,620,560,520] (~79%->62% of C0 cap)
                // - COMPUTE drops to [600,560,520,520] so heavy foreground threads jump smoothly to C1
                // - MEMWALL/GPU stay >= 800..840 to prevent wasteful C1 migration of stalled threads.
                let (lo, hi) = match m_idx {
                    CHAOS_MCLASS_COMPUTE => (480u16, if s_idx == 0 { 600 } else if s_idx == 1 { 560 } else { 520 }),
                    CHAOS_MCLASS_BALANCED => (500u16, if s_idx == 0 { 660 } else if s_idx == 1 { 620 } else if s_idx == 2 { 560 } else { 520 }),
                    CHAOS_MCLASS_GPU => (600u16, if s_idx == 0 { 740 } else if s_idx == 1 { 680 } else if s_idx == 2 { 640 } else { 600 }),
                    CHAOS_MCLASS_MEMWALL => (840u16, 920u16),
                    _ => (500u16, 660u16),
                };
                mat[s_idx][m_idx] = chosen.clamp(lo, hi);
            }
        }
        mat
    }

    /// Solve 3-step MPC continuous DVFS headroom[mclass] and cluster ceilings.
    fn solve_dvfs_controls(&self, tel: &TickTelemetry, regime: u16) -> ([u16; 4], [u16; 4], u16) {
        let mut headroom = [106u16; 4];
        let mut c0_cap = [0u16; 4];

        for (m_idx, &(m_ipc, m_stall)) in MCLASS_PROFILES.iter().enumerate() {
            let alpha = freq_elasticity(m_ipc, m_stall);
            // Optimal headroom increases with frequency elasticity & latency dual, decreases with thermal dual.
            let base_hr = match m_idx {
                CHAOS_MCLASS_COMPUTE => 116.0 + 4.5 * self.dual_lat - 2.5 * self.dual_therm,
                CHAOS_MCLASS_BALANCED => 112.0 + 4.0 * self.dual_lat - 2.0 * self.dual_therm,
                CHAOS_MCLASS_MEMWALL => 101.0 + 1.5 * self.dual_lat - 1.0 * self.dual_therm,
                CHAOS_MCLASS_GPU => 111.0 + 3.0 * self.dual_lat - 1.5 * self.dual_therm,
                _ => 112.0,
            };
            let hr = (base_hr * (0.95 + 0.06 * alpha)).round().clamp(100.0, 128.0) as u16;
            headroom[m_idx] = hr;

            // Solve C0 perf ceiling for low-elasticity tasks (or thermal derating):
            // Live SM8750 32MB memory-chase OPP sweep: 2.40GHz (perf=567) peaks at 30.9 Mops/W
            // (2143mW), while 2.92GHz (perf=690) jumps +1010mW (3153mW, 23.9 Mops/W). Cap MEMWALL
            // at 575 (~2.40GHz) when cool and <= 650 (2.75GHz, perf=649) under latency pressure,
            // never stepping onto the 2.92..3.53GHz +1.0-1.5W memory-bound cliff.
            // Keep CHAOS_MCLASS_GPU uncapped when cool so BPF touch/game frame boosts never get
            // masked by !(c0_cap | c1_cap), engaging smooth derating only under thermal pressure.
            c0_cap[m_idx] = match m_idx {
                CHAOS_MCLASS_MEMWALL => {
                    let cap = 575.0 + 65.0 * self.dual_lat - 40.0 * self.dual_therm;
                    cap.round().clamp(520.0, 650.0) as u16
                }
                CHAOS_MCLASS_GPU => {
                    if self.dual_therm >= 0.35 {
                        let cap = 720.0 + 35.0 * self.dual_lat - 45.0 * self.dual_therm;
                        cap.round().clamp(560.0, 760.0) as u16
                    } else {
                        0
                    }
                }
                CHAOS_MCLASS_BALANCED | CHAOS_MCLASS_COMPUTE => {
                    if self.dual_therm >= 0.40 {
                        // Predictive smooth thermal derating in system-capacity units (0..836).
                        let cap = 836.0 - 90.0 * (self.dual_therm - 0.35);
                        cap.round().clamp(520.0, 790.0) as u16
                    } else {
                        0 // uncapped
                    }
                }
                _ => 0,
            };
        }

        // Predictive smooth C1 ceiling when SoC die temp approaches/exceeds soft wall,
        // plus burst-only guardrail for unlocked 4.20/4.32 GHz Prime OPPs (caps back to 4.09 GHz
        // perf=969 when C1 >= 70C, skin >= 38C, or during sustained REGIME_GAME).
        let c1_cap = if self.dual_therm >= 0.35 || tel.therm.c1_max_c >= MPC_SOFT_SOC_TEMP_C {
            let cap = 1000.0 - 115.0 * self.dual_therm;
            cap.round().clamp(640.0, 960.0) as u16
        } else if self.c1_boost_unlocked
            && (tel.therm.c1_max_c >= 70.0 || tel.therm.skin_c >= 38.0 || regime == REGIME_GAME)
        {
            969 // 4.09 GHz (exact SM8750 C1 OPP below the +21.6% power 4.32 GHz cliff)
        } else {
            0
        };

        (headroom, c0_cap, c1_cap)
    }

    /// M18 4-rail Lagrangian solver for discrete SM8750 DDR (0..9) + LLCC (0..6) OPPs and
    /// memlat/bwmon ceilings (`ceil_p1`: 0=uncapped, 1..N = max OPP index + 1).
    /// Exploits clean screen-off symmetric SM8750 physics:
    /// - DDR is flat 547..3686 MHz (idx 0..7), stepping +~75 mW at 4224 MHz and +~180 mW at 4761 MHz.
    /// - LLCC is flat 350..933 MHz (idx 0..4), then crosses a +~200 mW MX/CX voltage cliff at 1066/1211 MHz.
    fn solve_bus_rails(
        &self,
        tel: &TickTelemetry,
        regime: u16,
        fctl: &crate::frame::FrameControlOut,
    ) -> (u8, u8, u8, u8) {
        let busy = (tel.c0_busy_cores + tel.c1_busy_cores).clamp(0.0, 8.0);
        let mem_bn = fctl.actuate && fctl.bottleneck == Bottleneck::Mem;
        let mem_drive = (tel.mem_stall_frac * 2.2
            + (tel.avg_l2_mpki as f64 / 32.0).min(0.8)
            + if mem_bn { 0.45 + 0.35 * fctl.jank_severity } else { 0.0 }
            + if regime == REGIME_MEMWALL { 0.35 } else { 0.0 })
            .clamp(0.0, 1.8);
        let traffic = (0.12 * busy + 0.35 * tel.mem_stall_frac + (tel.gpu_busy_pct as f64 / 200.0))
            .clamp(0.05, 1.0);

        // Shadow price of bus power (mW -> utility units): calibrated to true 25..500 mW 2S rail scale.
        let pareto_pen = if fctl.actuate && !mem_bn { 0.45 * fctl.pareto_trim } else { 0.0 };
        let lambda_mw = (0.0022 + 0.0022 * self.dual_therm + 0.0012 * pareto_pen
            - 0.0011 * self.dual_lat.min(1.0))
            .clamp(0.0006, 0.0065);

        // Determine regime ceiling first so memlat/bwmon cannot jump DDR/LLCC voltage cliffs needlessly.
        // Only apply screen-off standby cap in REGIME_IDLE; active screen-off workloads (dex2oat,
        // updates, backups, benchmarks) must race-to-idle cleanly instead of stalling at 1555 MHz DDR.
        let ddr_ceil_idx: usize = if !tel.screen_on && regime == REGIME_IDLE {
            2 // 1555 MHz screen-off standby ceiling
        } else if regime == REGIME_IDLE {
            4 // 2092 MHz flat-floor idle ceiling (zero static mW delta vs 1708 MHz)
        } else if regime == REGIME_THERMAL {
            5 // 2736 MHz thermal guard ceiling
        } else if regime == REGIME_MEMWALL || mem_bn {
            if tel.mem_stall_frac >= 0.26
                || tel.amu_memwall_cpus >= 2
                || self.dual_lat >= 0.45
                || (mem_bn && fctl.jank_severity >= 0.35)
            {
                9 // 4761 MHz unlocked for genuine heavy memwall / mem-jank
            } else if tel.mem_stall_frac >= 0.18 || tel.amu_memwall_cpus >= 1 {
                8 // 4224 MHz (+~75 mW static step) for moderate-heavy memwall
            } else {
                7 // 3686 MHz flat-floor edge
            }
        } else if regime == REGIME_GAME {
            if fctl.actuate && fctl.pareto_trim >= 0.30 && tel.mem_stall_frac < 0.14 {
                6 // 3187 MHz clean GPU-paced Pareto cap
            } else if tel.mem_stall_frac >= 0.22 || self.dual_lat >= 0.40 {
                8 // 4224 MHz under memory-heavy gaming
            } else {
                7 // 3686 MHz flat-floor edge
            }
        } else if regime == REGIME_COMPUTE || busy >= 3.0 {
            7 // 3686 MHz flat-floor multi-core burst ceiling
        } else {
            // v11.0 UI / MIXED: SM8750 DDR 547..3686 MHz sits on a flat ~0 mW static rail
            // (voltage cliff begins at 4224 MHz +75 mW). Unlock 3187 MHz normal / 3686 MHz
            // touch-active for zero-lag bitmap/texture/scroll bandwidth without touching the cliff!
            if tel.touch_active || self.dual_lat >= 0.25 || tel.mem_stall_frac >= 0.14 {
                7 // 3686 MHz flat-floor edge
            } else {
                6 // 3187 MHz crisp UI ceiling
            }
        };

        // LLCC sweet spot is 933 MHz (idx 4): flat up to 933 MHz, +~200 mW MX/CX voltage cliff at 1066/1211 MHz.
        let llcc_ceil_idx: usize = if !tel.screen_on && regime == REGIME_IDLE {
            2 // 600 MHz screen-off standby ceiling
        } else if regime == REGIME_IDLE {
            3 // 806 MHz
        } else if regime == REGIME_THERMAL {
            4 // 933 MHz (exact pre-cliff edge)
        } else if regime == REGIME_MEMWALL || mem_bn {
            if tel.mem_stall_frac >= 0.26
                || tel.amu_memwall_cpus >= 2
                || self.dual_lat >= 0.40
                || (mem_bn && fctl.jank_severity >= 0.30)
            {
                6 // 1211 MHz unlocked when severe memwall justifies +200 mW cliff
            } else {
                4 // 933 MHz pre-cliff sweet spot
            }
        } else if regime == REGIME_GAME {
            if tel.mem_stall_frac >= 0.22 || self.dual_lat >= 0.38 {
                6 // 1211 MHz under bandwidth-bound gaming
            } else {
                4 // 933 MHz: avoids +200 mW 1066 MHz cliff while keeping full pre-cliff L3 shield
            }
        } else {
            4 // 933 MHz for UI/MIXED/COMPUTE
        };

        // Solve discrete Lagrangian floor target (only raise floor when demand justifies mW cost;
        // light UI/idle keeps floor at idx 0 so memlat_fp scales smoothly within [547, ddr_ceil]).
        let mut best_ddr = 0usize;
        let mut best_llcc = 0usize;
        if regime == REGIME_MEMWALL || regime == REGIME_GAME || mem_bn || tel.mem_stall_frac >= 0.18 {
            let mut best_obj = f64::NEG_INFINITY;
            let u_scale = (0.55 + 0.95 * mem_drive + 0.45 * self.dual_lat).min(2.6);
            let llcc_w = 0.52 + 0.28 * (tel.gpu_busy_pct as f64 / 100.0).clamp(0.0, 1.0);
            for di in 0..=ddr_ceil_idx {
                let f_ddr = SM8750_DDR_OPPS_MHZ[di] as f64 / 4761.0;
                // Diminishing throughput return vs DDR frequency (sqrt-like latency curve).
                let u_ddr = f_ddr.powf(0.55) * (0.70 + 0.30 * if regime == REGIME_GAME { 1.0 } else { 0.0 });
                for li in 0..=llcc_ceil_idx {
                    let f_llcc = SM8750_LLCC_OPPS_MHZ[li] as f64 / 1211.0;
                    let u_llcc = llcc_w * f_llcc.powf(0.60);
                    let p_mw = bus_rail_power_mw(di, li, traffic);
                    let obj = u_scale * (u_ddr + u_llcc) - lambda_mw * p_mw;
                    if obj > best_obj {
                        best_obj = obj;
                        best_ddr = di;
                        best_llcc = li;
                    }
                }
            }
        }

        (
            best_ddr as u8,
            best_llcc as u8,
            (ddr_ceil_idx + 1) as u8,
            (llcc_ceil_idx + 1) as u8,
        )
    }
}

/// Snap Adreno 830 soft Race-to-Pace ceilings cleanly onto SM8750 Bin-2 RPMh voltage-cliff edges:
///   525MHz (vlvl 80)  vs 607MHz (vlvl 128)  [+48 cliff]
///   660MHz (vlvl 144) vs 734MHz (vlvl 192)  [+48 cliff]
///   832MHz (vlvl 224) vs 900MHz (vlvl 256)  [+32 cliff]
///   967MHz (vlvl 320) vs 1050MHz (vlvl 416) [+96 double-corner cliff]
fn snap_gpu_bin2_cliff(mhz: f64) -> u32 {
    let v = mhz.round().clamp(525.0, 967.0) as u32;
    if v <= 560 {
        525
    } else if (661..=695).contains(&v) {
        660
    } else if (833..=865).contains(&v) {
        832
    } else if v >= 967 {
        967
    } else {
        v
    }
}

/// First-order slew-rate smoother (w_S control effort regularizer) between consecutive 100ms LUTs.
fn smooth_lut(prev: &ChaosMpcLut, next: &ChaosMpcLut) -> ChaosMpcLut {
    let blend = |p: u16, n: u16, max_step: u16| -> u16 {
        if p == 0 || n == 0 {
            return n;
        }
        if n > p {
            p.saturating_add((n - p).min(max_step))
        } else {
            p.saturating_sub((p - n).min(max_step))
        }
    };
    let mut out = *next;
    for s in 0..4 {
        for m in 0..4 {
            out.c1_promo_util[s][m] = blend(prev.c1_promo_util[s][m], next.c1_promo_util[s][m], 25);
        }
    }
    for m in 0..4 {
        // v11.0 Asymmetric CPU headroom slew: +6% instant touch/jank attack, -2% smooth descent.
        out.headroom_pct[m] = if prev.headroom_pct[m] == 0 || next.headroom_pct[m] == 0 {
            next.headroom_pct[m]
        } else if next.headroom_pct[m] > prev.headroom_pct[m] {
            prev.headroom_pct[m]
                .saturating_add((next.headroom_pct[m] - prev.headroom_pct[m]).min(6))
        } else {
            prev.headroom_pct[m]
                .saturating_sub((prev.headroom_pct[m] - next.headroom_pct[m]).min(2))
        };
        out.c0_perf_cap[m] = blend(prev.c0_perf_cap[m], next.c0_perf_cap[m], 30);
    }
    out.c1_perf_cap = blend(prev.c1_perf_cap, next.c1_perf_cap, 35);
    out.c0_t0_floor = blend(prev.c0_t0_floor, next.c0_t0_floor, 40);
    out.dvfs_deadband = blend(prev.dvfs_deadband, next.dvfs_deadband, 6);
    out.pack_util_thresh = blend(prev.pack_util_thresh, next.pack_util_thresh, 20);
    out.gpu_min_mhz = blend(prev.gpu_min_mhz, next.gpu_min_mhz, 60);
    // Preserve bit-0 ceiling kind (even=hard thermal, odd=soft pace); never blend across modes.
    out.gpu_max_mhz = if prev.gpu_max_mhz == 0
        || next.gpu_max_mhz == 0
        || (prev.gpu_max_mhz & 1) != (next.gpu_max_mhz & 1)
    {
        next.gpu_max_mhz
    } else {
        (blend(prev.gpu_max_mhz, next.gpu_max_mhz, 70) & !1u16) | (next.gpu_max_mhz & 1u16)
    };
    // Asymmetric headroom slew: +10% instant upward spike attack, -3% smooth pacing descent.
    out.gpu_headroom_pct = if prev.gpu_headroom_pct == 0 || next.gpu_headroom_pct == 0 {
        next.gpu_headroom_pct
    } else if next.gpu_headroom_pct > prev.gpu_headroom_pct {
        prev.gpu_headroom_pct
            .saturating_add((next.gpu_headroom_pct - prev.gpu_headroom_pct).min(10))
    } else {
        prev.gpu_headroom_pct
            .saturating_sub((prev.gpu_headroom_pct - next.gpu_headroom_pct).min(3))
    };
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sensors::{PowerReading, ThermalReading};

    fn base_tel() -> TickTelemetry {
        TickTelemetry {
            now_ns: 10_000_000_000,
            dt_s: 0.1,
            c0_tis_delta: vec![(1_785_600, 10)],
            c1_tis_delta: vec![(1_017_600, 10)],
            c0_busy_cores: 1.5,
            c1_busy_cores: 0.1,
            c0_avg_util: 280.0,
            c1_avg_util: 80.0,
            ipc: 1.4,
            mem_stall_frac: 0.06,
            screen_on: true,
            brightness_norm: 0.45,
            resumed_from_suspend: false,
            therm: ThermalReading {
                c0_max_c: 42.0,
                c1_max_c: 42.0,
                gpu_c: 38.0,
                skin_c: 32.0,
                batt_c: 31.0,
            },
            power: PowerReading {
                discharging: false,
                meas_power_mw: 0.0,
                cell_mult: 2.0,
            },
            ..Default::default()
        }
    }

    #[test]
    fn test_mpc_coupled_rail_monotonicity_and_mclass_separation() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);
        let lut = mpc.step(&base_tel());

        assert_ne!(lut.flags & CHAOS_MPC_F_ACTIVE, 0);
        assert!(lut.lease_expire_ns > 10_000_000_000);

        // Coupled-rail monotonicity: solo C0 (sib=0) must have STRICTLY higher C1 promotion threshold
        // than heavy-sibling C0 (sib=3) for compute & balanced workloads!
        assert!(
            lut.c1_promo_util[0][CHAOS_MCLASS_BALANCED] > lut.c1_promo_util[3][CHAOS_MCLASS_BALANCED],
            "solo ({}) must exceed 4-sibling ({})",
            lut.c1_promo_util[0][CHAOS_MCLASS_BALANCED],
            lut.c1_promo_util[3][CHAOS_MCLASS_BALANCED]
        );
        assert!(
            lut.c1_promo_util[0][CHAOS_MCLASS_COMPUTE] > lut.c1_promo_util[3][CHAOS_MCLASS_COMPUTE],
            "compute solo ({}) must exceed 4-sibling ({})",
            lut.c1_promo_util[0][CHAOS_MCLASS_COMPUTE],
            lut.c1_promo_util[3][CHAOS_MCLASS_COMPUTE]
        );

        // Microarch separation: memwall must stay on C0 much longer than high-IPC compute,
        // and memwall gets a real C0 frequency cap while cool compute stays uncapped (0).
        for s in 0..4 {
            assert!(
                lut.c1_promo_util[s][CHAOS_MCLASS_MEMWALL]
                    > lut.c1_promo_util[s][CHAOS_MCLASS_COMPUTE],
                "sib={s}: memwall ({}) must exceed compute ({})",
                lut.c1_promo_util[s][CHAOS_MCLASS_MEMWALL],
                lut.c1_promo_util[s][CHAOS_MCLASS_COMPUTE]
            );
        }
        assert!(lut.c0_perf_cap[CHAOS_MCLASS_MEMWALL] >= 520 && lut.c0_perf_cap[CHAOS_MCLASS_MEMWALL] <= 720);
        assert_eq!(lut.c0_perf_cap[CHAOS_MCLASS_COMPUTE], 0);
        assert!(lut.headroom_pct[CHAOS_MCLASS_COMPUTE] > lut.headroom_pct[CHAOS_MCLASS_MEMWALL]);
    }

    #[test]
    fn test_mpc_dual_responses_deadline_and_thermal() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // First settle in calm state.
        let calm = mpc.step(&base_tel());
        assert_eq!(calm.c1_perf_cap, 0);

        // Inject severe T0 wakeup latency spike under active load -> dual_lat must rise.
        let mut spike = base_tel();
        spike.d_t0 = 80;
        spike.d_lat_lt50 = 40;
        spike.d_lat_lt2m = 20;
        spike.d_lat_lt8m = 10;
        let mut boosted = calm;
        for i in 1..=8 {
            spike.now_ns += 100_000_000 * i;
            boosted = mpc.step(&spike);
        }
        assert!(mpc.dual_lat > 0.5, "dual_lat did not react: {}", mpc.dual_lat);
        assert!(boosted.headroom_pct[CHAOS_MCLASS_COMPUTE] >= calm.headroom_pct[CHAOS_MCLASS_COMPUTE]);
        assert!(boosted.c0_t0_floor > calm.c0_t0_floor);

        // Verify fast decay back to 0.0 under Dozing / deep-idle wakeups (500us..2ms).
        let mut doze = base_tel();
        doze.c0_busy_cores = 0.08;
        doze.c1_busy_cores = 0.0;
        doze.d_t0 = 10;
        doze.d_lat_lt50 = 6;
        doze.d_lat_lt2m = 4;
        for i in 1..=35 {
            doze.now_ns = spike.now_ns + 100_000_000 * i;
            let _ = mpc.step(&doze);
        }
        assert!(
            mpc.dual_lat < 0.01,
            "dozing deep-idle wakeups must not hold dual_lat: {}",
            mpc.dual_lat
        );

        // Inject thermal soak above 82C -> dual_therm must activate smooth C1/C0 derating.
        let mut hot = base_tel();
        hot.therm.c0_max_c = 82.0;
        hot.therm.c1_max_c = 84.0;
        hot.therm.skin_c = 44.5;
        let mut therm_lut = boosted;
        for i in 1..=15 {
            hot.now_ns += 100_000_000 * i;
            therm_lut = mpc.step(&hot);
        }
        assert!(mpc.dual_therm > 0.5, "dual_therm did not react: {}", mpc.dual_therm);
        assert_ne!(therm_lut.flags & CHAOS_MPC_F_THERM_GUARD, 0);
        assert!(therm_lut.c1_perf_cap >= 640 && therm_lut.c1_perf_cap <= 960);
    }

    #[test]
    fn test_smooth_ui_vsync_rescues_do_not_falsely_spike_dual_lat() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // Simulate smooth 60/120Hz scrolling (e.g. X/Twitter): ~55% rescues/pulse, clean T0 lat.
        let mut scroll = base_tel();
        scroll.d_vsync_pulses = 60;
        scroll.d_vsync_rescues = 33;
        scroll.d_lat_lt50 = 400;
        scroll.d_lat_lt200 = 80;
        scroll.d_lat_lt500 = 5;
        scroll.d_lat_lt2m = 1;
        for i in 1..=20 {
            scroll.now_ns += 100_000_000 * i;
            let _ = mpc.step(&scroll);
        }
        assert!(
            mpc.dual_lat < 0.05,
            "smooth scrolling must not saturate dual_lat: got {}",
            mpc.dual_lat
        );
    }

    #[test]
    fn test_thermal_slope_jitter_immune_and_zero_startup_spike() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // Tick 0 seeds at live 55C without a fake +12C/s jump from default 38C.
        let mut t = base_tel();
        t.therm.c0_max_c = 55.0;
        t.therm.c1_max_c = 55.0;
        t.therm_updated = true;
        mpc.step(&t);
        assert_eq!(mpc.last_d_tc0, 0.0);

        // Two jittered held ticks (0.15 + 0.15 = 0.30s >= 0.28s) must NOT reset therm_dt_s.
        t.therm_updated = false;
        t.dt_s = 0.15;
        mpc.step(&t);
        mpc.step(&t);
        // Fresh read on tick 3 (dt=0.10s -> total 0.40s, +0.4C -> exact 1.0C/s, not 4.0C/s).
        t.dt_s = 0.10;
        t.therm_updated = true;
        t.therm.c0_max_c = 55.4;
        mpc.step(&t);
        assert!(
            (mpc.last_d_tc0 - 1.0).abs() < 1e-6,
            "expected 1.0 C/s slope across jittered held ticks, got {}",
            mpc.last_d_tc0
        );
    }

    #[test]
    fn test_mpc_m6_m7_joint_gpu_and_llcc_controls() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // Cool gaming tick -> work-driven GPU floor + Race-to-Pace headroom + LLCC boost.
        let mut game = base_tel();
        game.gpu_busy_pct = 75;
        game.gpu_freq_mhz = 700;
        let glut = mpc.step(&game);
        assert_eq!(glut.regime_id, REGIME_GAME);
        assert!(glut.gpu_min_mhz >= 380 && glut.gpu_min_mhz <= 480);
        assert_eq!(glut.gpu_max_mhz, 0);
        assert!(glut.gpu_headroom_pct >= 110 && glut.gpu_headroom_pct <= 122);
        assert!(glut.llcc_boost >= 1);

        // Hot GPU tick -> predictive thermal cap activates cleanly.
        let mut hot_gpu = game.clone();
        hot_gpu.therm.gpu_c = 82.0;
        hot_gpu.therm.c0_max_c = 80.0;
        hot_gpu.therm.c1_max_c = 82.0;
        hot_gpu.therm.skin_c = 44.0;
        let mut tlut = glut;
        for i in 1..=12 {
            hot_gpu.now_ns += 100_000_000 * i;
            tlut = mpc.step(&hot_gpu);
        }
        assert!(tlut.gpu_max_mhz >= 420 && tlut.gpu_max_mhz <= 950);

        // Memwall tick -> aggressive LLCC SCID 32 boost level 2.
        let mut em2 = EnergyModel::load_or_default();
        em2.reset_rls();
        let mut mpc2 = MpcController::new(em2);
        let mut mw = base_tel();
        mw.mem_stall_frac = 0.36;
        mw.ipc = 0.90;
        let mlut = mpc2.step(&mw);
        assert_eq!(mlut.regime_id, REGIME_MEMWALL);
        assert_eq!(mlut.llcc_boost, 2);
    }

    #[test]
    fn test_suspend_resume_resets_rls_window_and_thermal_slope() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // Accumulate 6 ticks of discharging battery samples before S3 suspend.
        let mut t = base_tel();
        t.power.discharging = true;
        t.power.meas_power_mw = 1800.0;
        t.therm.c0_max_c = 40.0;
        t.therm.c1_max_c = 40.0;
        t.therm_updated = true;
        for i in 0..6 {
            t.now_ns = 10_000_000_000 + i * 100_000_000;
            mpc.step(&t);
        }
        assert_eq!(mpc.rls_phi_n, 6);

        // Wake up from S3 suspend with a sudden +15C die jump: must drop partial RLS window and emit 0 slope!
        t.now_ns += 100_000_000;
        t.resumed_from_suspend = true;
        t.therm.c0_max_c = 55.0;
        t.therm.c1_max_c = 55.0;
        mpc.step(&t);
        assert_eq!(mpc.rls_phi_n, 0);
        assert_eq!(mpc.last_d_tc0, 0.0);
        assert_eq!(mpc.em.rls_updates, 0);
    }

    #[test]
    fn test_screen_off_and_backlight_step_freeze_rls() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // 15 ticks while screen is off (discharging background wakeup) -> RLS must stay 100% frozen!
        let mut off = base_tel();
        off.screen_on = false;
        off.brightness_norm = 0.0;
        off.power.discharging = true;
        off.power.meas_power_mw = 320.0;
        for i in 0..15 {
            off.now_ns = 10_000_000_000 + i * 100_000_000;
            mpc.step(&off);
        }
        assert_eq!(mpc.em.rls_updates, 0);

        // Screen turns on -> 20-tick (2s) settle guard must skip transient before resuming RLS.
        let mut on = base_tel();
        on.screen_on = true;
        on.brightness_norm = 0.30;
        on.power.discharging = true;
        on.power.meas_power_mw = 1500.0;
        for i in 0..20 {
            on.now_ns = 20_000_000_000 + i * 100_000_000;
            mpc.step(&on);
        }
        assert_eq!(mpc.em.rls_updates, 0);

        // Steady screen-on ticks after settle -> RLS resumes normally.
        for i in 20..35 {
            on.now_ns = 20_000_000_000 + i * 100_000_000;
            mpc.step(&on);
        }
        assert!(mpc.em.rls_updates >= 1);
        let before_step = mpc.em.rls_updates;

        // Sudden OLED brightness jump (0.30 -> 0.90) -> drops window and freezes for 2s.
        on.brightness_norm = 0.90;
        for i in 35..50 {
            on.now_ns = 20_000_000_000 + i * 100_000_000;
            mpc.step(&on);
        }
        assert_eq!(mpc.em.rls_updates, before_step);
    }

    #[test]
    fn test_mpc_m11_race_to_pace_and_spike_escape() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // 1. Light menu/dialogue game scene (350 MHz @ 50% busy = 175 MHz work):
        //    work-driven floor stays low (240 MHz) instead of wasting power at 420+ MHz.
        let mut light = base_tel();
        light.gpu_freq_mhz = 350;
        light.gpu_busy_pct = 50;
        let llut = mpc.step(&light);
        assert_eq!(llut.regime_id, REGIME_GAME);
        assert!(llut.gpu_min_mhz <= 260, "light scene gpu_min too high: {}", llut.gpu_min_mhz);

        // 2. Sustained high-cliff under-utilized game (950 MHz @ 55% busy = 522 MHz work):
        //    after 5+ ticks Race-to-Pace engages odd soft ceiling (~687 MHz) & trims headroom <=115%.
        let mut cliff = base_tel();
        cliff.c0_busy_cores = 1.6;
        cliff.gpu_freq_mhz = 950;
        cliff.gpu_busy_pct = 55;
        let mut plut = llut;
        for i in 1..=8 {
            cliff.now_ns += 100_000_000 * i;
            plut = mpc.step(&cliff);
        }
        assert!(plut.gpu_headroom_pct <= 115, "cliff headroom not paced: {}", plut.gpu_headroom_pct);
        assert!(
            plut.gpu_max_mhz >= 620 && plut.gpu_max_mhz <= 760 && (plut.gpu_max_mhz & 1) == 1,
            "expected odd Race-to-Pace soft ceiling in 620..760 MHz, got {}",
            plut.gpu_max_mhz
        );
        assert_eq!(plut.c1_min_perf, 0, "GPU-bound light CPU must not pin C1 min");

        // 2b. Once GPU settles at lower OPP (660 MHz @ 79% busy), pace stays engaged (zero ping-pong).
        let mut settled = cliff.clone();
        settled.now_ns += 500_000_000;
        settled.gpu_freq_mhz = 660;
        settled.gpu_busy_pct = 79;
        let settled_lut = mpc.step(&settled);
        assert_eq!(settled_lut.gpu_max_mhz & 1, 1, "settled pace must not self-reset at 79% busy");

        // 2c. Thermal cap overrides soft pace and smooth_lut MUST keep even parity (hard cap).
        let mut hot_pace = settled.clone();
        hot_pace.now_ns += 100_000_000;
        hot_pace.therm.gpu_c = 79.0;
        let hlut = mpc.step(&hot_pace);
        assert!(
            hlut.gpu_max_mhz >= 420 && (hlut.gpu_max_mhz & 1) == 0,
            "thermal cap must override soft pace with even parity, got {}",
            hlut.gpu_max_mhz
        );

        // 3. Sudden combat spike (92% busy, cool GPU): MUST uncap immediately on tick 1 & jump headroom!
        let mut spike = cliff.clone();
        spike.now_ns = hot_pace.now_ns + 100_000_000;
        spike.gpu_busy_pct = 92;
        let slut = mpc.step(&spike);
        assert_eq!(slut.gpu_max_mhz, 0, "combat spike must uncap gpu_max_mhz immediately");
        assert!(slut.gpu_headroom_pct >= 118, "spike headroom did not attack in 1 tick: {}", slut.gpu_headroom_pct);
    }

    #[test]
    fn test_m12_bottleneck_attribution_isolation_and_pause_toggle() {
        use crate::abi::ChaosFrameSample;
        use crate::frame::FramePackedSummary;

        let mk = |seq: u64, done_ns: u64, dt_us: u32, gpu_us: u32| ChaosFrameSample {
            seq,
            done_ns,
            dt_us,
            gpu_e2e_us: gpu_us,
            ctx_id: 77,
            tgid_flags: 7700u32 | (1u32 << 25),
        };

        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // Warmup 18 ticks at clean 60fps in a game.
        let mut t = base_tel();
        t.gpu_freq_mhz = 734;
        t.gpu_busy_pct = 60;
        t.c0_busy_cores = 2.6;
        t.frame_obs_attached = true;
        t.m12_enabled = true;
        let mut seq = 1u64;
        let mut clean_lut = ChaosMpcLut::default();
        for _ in 0..34 {
            t.now_ns += 100_000_000;
            t.frame_samples = (0..6)
                .map(|k| {
                    seq += 1;
                    mk(seq, t.now_ns - (5 - k) * 16_667_000, 16_667, 7_500)
                })
                .collect();
            clean_lut = mpc.step(&t);
        }
        let fsum = FramePackedSummary::from_lut(&clean_lut);
        assert_eq!(fsum.target_fps, 60);
        assert!(fsum.pareto_trim_pct >= 35, "Pareto trim did not activate: {:?}", fsum);
        assert_ne!(clean_lut.flags & CHAOS_MPC_F_PARETO, 0);
        assert!(clean_lut.soc_ddr_floor_pct < 55, "Pareto should relax blind 55% game DDR floor: {}", clean_lut.soc_ddr_floor_pct);

        // 1. GPU-bound jank (gpu_e2e = 14.5ms / 16.67ms = 87%) -> boosts GPU headroom & uncaps, leaves dual_lat at 0!
        let mut gpu_lut = clean_lut;
        for _ in 0..3 {
            t.now_ns += 100_000_000;
            t.frame_samples = (0..5)
                .map(|k| {
                    seq += 1;
                    mk(seq, t.now_ns - (4 - k) * 21_500_000, 21_500, 14_500)
                })
                .collect();
            gpu_lut = mpc.step(&t);
        }
        assert_eq!(FramePackedSummary::from_lut(&gpu_lut).bottleneck, Bottleneck::Gpu);
        assert_eq!(gpu_lut.gpu_max_mhz, 0, "BN_GPU must uncap soft pace ceiling");
        assert!(gpu_lut.gpu_headroom_pct > clean_lut.gpu_headroom_pct, "BN_GPU must boost GPU headroom");
        assert_eq!(mpc.dual_lat, 0.0, "BN_GPU must not falsely inflate CPU dual_lat");

        // 2. Memory-bound jank (high mem_stall, low gpu_e2e) -> boosts DDR & LLCC=2, leaves dual_lat at 0!
        t.mem_stall_frac = 0.28;
        t.avg_l2_mpki = 24;
        let mut mem_lut = clean_lut;
        for _ in 0..3 {
            t.now_ns += 100_000_000;
            t.frame_samples = (0..5)
                .map(|k| {
                    seq += 1;
                    mk(seq, t.now_ns - (4 - k) * 21_000_000, 21_000, 6_000)
                })
                .collect();
            mem_lut = mpc.step(&t);
        }
        assert_eq!(FramePackedSummary::from_lut(&mem_lut).bottleneck, Bottleneck::Mem);
        assert_eq!(mem_lut.llcc_boost, 2);
        assert!(mem_lut.soc_ddr_floor_pct >= 65, "BN_MEM must raise DDR floor: {}", mem_lut.soc_ddr_floor_pct);
        assert_eq!(mpc.dual_lat, 0.0, "BN_MEM must not falsely inflate CPU dual_lat");

        // 3. CPU-bound jank (low mem_stall, low gpu_e2e) -> lifts CPU headroom/t0_floor
        //    WITHOUT leaking into GPU headroom or DDR floor!
        t.mem_stall_frac = 0.06;
        t.avg_l2_mpki = 4;
        let pre_cpu_gpu_hr = mem_lut.gpu_headroom_pct;
        let mut cpu_lut = mem_lut;
        for _ in 0..4 {
            t.now_ns += 100_000_000;
            t.frame_samples = (0..5)
                .map(|k| {
                    seq += 1;
                    mk(seq, t.now_ns - (4 - k) * 22_000_000, 22_000, 5_500)
                })
                .collect();
            cpu_lut = mpc.step(&t);
        }
        assert_eq!(FramePackedSummary::from_lut(&cpu_lut).bottleneck, Bottleneck::Cpu);
        assert!(
            cpu_lut.headroom_pct[CHAOS_MCLASS_BALANCED] > clean_lut.headroom_pct[CHAOS_MCLASS_BALANCED]
                || cpu_lut.c0_t0_floor > clean_lut.c0_t0_floor,
            "BN_CPU must lift CPU headroom or T0 floor"
        );
        assert_eq!(mpc.dual_lat, 0.0, "BN_CPU must not pollute shared dual_lat into GPU/DDR");
        assert!(
            cpu_lut.gpu_headroom_pct <= pre_cpu_gpu_hr,
            "BN_CPU must NOT raise GPU headroom (pre={} post={})",
            pre_cpu_gpu_hr,
            cpu_lut.gpu_headroom_pct
        );

        // 3. M12 pause toggle: preserves telemetry (target_fps=60) while disabling actuation (bn=None, pareto=0).
        t.m12_enabled = false;
        t.now_ns += 100_000_000;
        t.frame_samples = (0..5)
            .map(|k| {
                seq += 1;
                mk(seq, t.now_ns - (4 - k) * 22_000_000, 22_000, 5_500)
            })
            .collect();
        let paused_lut = mpc.step(&t);
        let psum = FramePackedSummary::from_lut(&paused_lut);
        assert_eq!(psum.target_fps, 60);
        assert_eq!(psum.bottleneck, Bottleneck::None);
        assert_eq!(psum.pareto_trim_pct, 0);
    }

    #[test]
    fn test_m16_bin2_gpu_voltage_cliff_snapping() {
        assert_eq!(snap_gpu_bin2_cliff(548.0), 525);
        assert_eq!(snap_gpu_bin2_cliff(685.0), 660);
        assert_eq!(snap_gpu_bin2_cliff(855.0), 832);
        assert_eq!(snap_gpu_bin2_cliff(990.0), 967);
        assert_eq!(snap_gpu_bin2_cliff(734.0), 734);
    }

    #[test]
    fn test_m18_4rail_bus_cliff_and_c1_sanctuary() {
        use crate::abi::{decode_bus_policy_flags, CHAOS_MPC_F_BUS_GATE, CHAOS_MPC_F_C1_SANCTUARY};
        let mut ctrl = MpcController::new(EnergyModel::load_or_default());

        // 1) Calm UI scroll: v11.0 unlocks flat-floor 3187 MHz (ceil_p1 == 7), keeping floor at 0
        //    and blocking the +75 mW 4224 MHz cliff; touch_active lifts cleanly to 3686 MHz (ceil_p1 == 8).
        let mut ui = base_tel();
        ui.c0_busy_cores = 1.0;
        ui.c1_busy_cores = 0.05;
        ui.mem_stall_frac = 0.03;
        ui.gpu_busy_pct = 15;
        let ui_lut = ctrl.step(&ui);
        assert_ne!(ui_lut.flags & CHAOS_MPC_F_BUS_GATE, 0);
        let (d_ui, l_ui, dc_ui, _lc_ui) = decode_bus_policy_flags(ui_lut.flags);
        assert_eq!(d_ui, 0, "UI should not force DDR floor");
        assert_eq!(l_ui, 0, "UI should not force LLCC floor");
        assert_eq!(dc_ui, 7, "Calm UI DDR ceiling must ride 3187MHz flat floor: ceil_p1={dc_ui}");
        assert_eq!(ui_lut.flags & CHAOS_MPC_F_C1_SANCTUARY, 0, "UI must keep C1 open for bursts");

        ui.now_ns += 100_000_000;
        ui.touch_active = true;
        let ui_touch_lut = ctrl.step(&ui);
        let (_, _, dc_touch, _) = decode_bus_policy_flags(ui_touch_lut.flags);
        assert_eq!(dc_touch, 8, "Touch-active UI DDR ceiling must hit 3686MHz pre-cliff edge: ceil_p1={dc_touch}");

        // 2) Heavy game without memwall: must stay below 4224 MHz DDR cliff (ceil_p1 <= 8),
        //    park LLCC right on the 933 MHz pre-cliff sweet spot (idx=4, ceil_p1=5) avoiding the
        //    +200 mW 1066 MHz cliff, and activate C1 sanctuary.
        let mut game = base_tel();
        game.c0_busy_cores = 2.8;
        game.c1_busy_cores = 1.1;
        game.gpu_busy_pct = 72;
        game.gpu_freq_mhz = 832;
        game.mem_stall_frac = 0.12;
        let g_lut = ctrl.step(&game);
        let (_dg, lg, dcg, lcg) = decode_bus_policy_flags(g_lut.flags);
        assert!(dcg >= 1 && dcg <= 8, "Game without memwall must cap DDR <= 3686MHz: ceil_p1={dcg}");
        assert!(lg >= 3 && lcg == 5, "Game without memwall must ride 933MHz LLCC pre-cliff edge: llcc={lg} ceil_p1={lcg}");
        assert_ne!(g_lut.flags & CHAOS_MPC_F_C1_SANCTUARY, 0, "Heavy game must activate dynamic C1 sanctuary");

        // 3) Severe memwall: must unlock full 4761 MHz DDR & 1211 MHz LLCC while C0 stays capped.
        let mut mw = base_tel();
        mw.c0_busy_cores = 3.2;
        mw.c1_busy_cores = 0.5;
        mw.ipc = 0.72;
        mw.mem_stall_frac = 0.42;
        mw.avg_l2_mpki = 38;
        let mw_lut = ctrl.step(&mw);
        let (dm, lm, dcm, lcm) = decode_bus_policy_flags(mw_lut.flags);
        assert!(dm >= 4, "Severe memwall must boost DDR target: idx={dm}");
        assert!(lm >= 4, "Severe memwall must boost LLCC target: idx={lm}");
        assert_eq!(dcm, 10, "Severe memwall must unlock full 4761 MHz DDR ceiling");
        assert_eq!(lcm, 7, "Severe memwall must unlock full 1211 MHz LLCC ceiling");
    }

    #[test]
    fn test_v11_touch_boost_and_30fps_feed_pareto_immunity() {
        use crate::abi::ChaosFrameSample;
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // 1. Calm UI baseline: BALANCED headroom >= 112%, solo promo <= 660.
        let mut ui = base_tel();
        let calm = mpc.step(&ui);
        assert!(
            calm.headroom_pct[CHAOS_MCLASS_BALANCED] >= 112,
            "v11.0 BALANCED headroom must be >=112, got {}",
            calm.headroom_pct[CHAOS_MCLASS_BALANCED]
        );
        assert!(
            calm.c1_promo_util[0][CHAOS_MCLASS_BALANCED] <= 660,
            "v11.0 solo BALANCED C1 promo must be <=660, got {}",
            calm.c1_promo_util[0][CHAOS_MCLASS_BALANCED]
        );

        // 2. Touch-active pulse: instant >=116% headroom, T0 floor >= 40 (slewing to 240), lower C1 promo!
        ui.now_ns += 100_000_000;
        ui.touch_active = true;
        let touch = mpc.step(&ui);
        assert!(
            touch.headroom_pct[CHAOS_MCLASS_BALANCED] >= 116,
            "touch boost must snap BALANCED headroom to >=116 in 1 tick, got {}",
            touch.headroom_pct[CHAOS_MCLASS_BALANCED]
        );
        assert!(touch.c0_t0_floor >= 240, "touch boost must lift c0_t0_floor >= 240, got {}", touch.c0_t0_floor);
        assert!(
            touch.c1_promo_util[0][CHAOS_MCLASS_BALANCED] < calm.c1_promo_util[0][CHAOS_MCLASS_BALANCED],
            "touch boost must lower solo C1 promo threshold"
        );

        // 3. 30fps social feed (Twitter video) must NOT trim UI headroom below 112%.
        let mut feed = base_tel();
        feed.frame_obs_attached = true;
        feed.m12_enabled = true;
        let mut seq = 1u64;
        let mut last = touch;
        for _ in 0..35 {
            feed.now_ns += 100_000_000;
            feed.frame_samples = (0..3)
                .map(|k| {
                    seq += 1;
                    ChaosFrameSample {
                        seq,
                        done_ns: feed.now_ns - (2 - k) * 33_333_000,
                        dt_us: 33_333,
                        gpu_e2e_us: 3_500,
                        ctx_id: 88,
                        tgid_flags: 8800u32 | (1u32 << 25),
                    }
                })
                .collect();
            last = mpc.step(&feed);
        }
        assert!(
            last.headroom_pct[CHAOS_MCLASS_BALANCED] >= 112,
            "30fps feed must never pareto-starve BALANCED headroom: got {}",
            last.headroom_pct[CHAOS_MCLASS_BALANCED]
        );
    }

    #[test]
    fn test_regime_classifier_rejects_low_freq_ui_and_holds_hysteresis() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // 1. Twitter / 2D UI compositing at 222MHz @ 55% (122MHz work) or 160MHz @ 70% (112MHz)
        //    must NEVER falsely classify as REGIME_GAME or slam DDR floor / C1 sanctuary.
        let mut ui = base_tel();
        ui.gpu_freq_mhz = 222;
        ui.gpu_busy_pct = 55;
        ui.gpu_waiters = 1;
        let lut1 = mpc.step(&ui);
        assert_ne!(lut1.regime_id, REGIME_GAME, "222MHz UI must not trigger REGIME_GAME");
        assert_eq!(lut1.soc_ddr_floor_pct, 0, "222MHz UI must not assert game DDR floor");
        assert_eq!(lut1.flags & CHAOS_MPC_F_C1_SANCTUARY, 0);

        ui.now_ns += 100_000_000;
        ui.gpu_freq_mhz = 160;
        ui.gpu_busy_pct = 70;
        ui.gpu_waiters = 0;
        let lut2 = mpc.step(&ui);
        assert_ne!(lut2.regime_id, REGIME_GAME, "160MHz UI must not trigger REGIME_GAME");

        ui.now_ns += 100_000_000;
        ui.gpu_freq_mhz = 342;
        ui.gpu_busy_pct = 35; // 119.7 MHz work < 150 MHz
        let lut3 = mpc.step(&ui);
        assert_ne!(lut3.regime_id, REGIME_GAME, "342MHz @ 35% must not trigger REGIME_GAME");

        // 2. Real 3D game enters immediately and holds across a brief inter-frame dip without flapping.
        let mut game = base_tel();
        game.now_ns = ui.now_ns + 100_000_000;
        game.gpu_freq_mhz = 660;
        game.gpu_busy_pct = 65; // 429 MHz work
        let glut = mpc.step(&game);
        assert_eq!(glut.regime_id, REGIME_GAME);

        // Brief 1-tick dip to 342MHz @ 30% stays in REGIME_GAME via hysteresis/hold.
        game.now_ns += 100_000_000;
        game.gpu_freq_mhz = 342;
        game.gpu_busy_pct = 30;
        let h_lut = mpc.step(&game);
        assert_eq!(h_lut.regime_id, REGIME_GAME, "brief dip must not flap out of REGIME_GAME");

        // Screen off immediately exits REGIME_GAME into REGIME_IDLE / REGIME_MIXED (never UI/GAME).
        game.now_ns += 100_000_000;
        game.screen_on = false;
        game.c0_busy_cores = 0.8;
        game.c1_busy_cores = 0.0;
        let off_lut = mpc.step(&game);
        assert_eq!(off_lut.regime_id, REGIME_IDLE, "screen-off light load must classify as IDLE");

        // Touch immediately wakes IDLE -> UI even at low busy cores.
        let mut wake = base_tel();
        wake.now_ns = game.now_ns + 100_000_000;
        wake.c0_busy_cores = 0.2;
        wake.c1_busy_cores = 0.0;
        wake.d_t0 = 5;
        wake.touch_active = true;
        let wlut = mpc.step(&wake);
        assert_eq!(wlut.regime_id, REGIME_UI, "touch_active must immediately wake IDLE -> UI");
    }

    #[test]
    fn test_active_touch_game_responsiveness_unlocks_gpu_mclass_and_c1() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // Cool active gameplay with touch input: MCLASS_GPU must NOT be capped (so BPF touch/game
        // boost works!), GPU headroom & T0 floor stay snappy, C1 stays warm, and pace cap holds off.
        let mut game = base_tel();
        game.gpu_freq_mhz = 967;
        game.gpu_busy_pct = 68;
        game.c0_busy_cores = 1.6;
        game.c1_busy_cores = 0.2;
        game.touch_active = true;
        let mut lut = mpc.step(&game);
        for _ in 0..8 {
            game.now_ns += 100_000_000;
            lut = mpc.step(&game);
        }
        assert_eq!(lut.regime_id, REGIME_GAME);
        assert_eq!(lut.c0_perf_cap[CHAOS_MCLASS_GPU], 0, "cool MCLASS_GPU must stay uncapped for BPF touch boost");
        assert!(lut.headroom_pct[CHAOS_MCLASS_GPU] >= 116, "touch game MCLASS_GPU headroom too low: {}", lut.headroom_pct[CHAOS_MCLASS_GPU]);
        assert!(lut.c1_promo_util[0][CHAOS_MCLASS_GPU] <= 700, "touch game MCLASS_GPU must reach C1 Prime: {}", lut.c1_promo_util[0][CHAOS_MCLASS_GPU]);
        assert!(lut.c0_t0_floor >= 300, "touch game T0 floor too low: {}", lut.c0_t0_floor);
        assert!(lut.c1_min_perf >= 260, "touch game must keep C1 warm: {}", lut.c1_min_perf);
        assert_eq!(lut.gpu_max_mhz, 0, "active touch must not engage Race-to-Pace GPU cap");
        assert!(lut.gpu_headroom_pct >= 116, "touch game GPU headroom too low: {}", lut.gpu_headroom_pct);
    }

    #[test]
    fn test_cross_layer_bpf_and_mpc_contracts() {
        // Static cross-layer invariant guard against regressions between chaos.bpf.c and Rust MPC:
        // 1) Cool BALANCED/COMPUTE/GPU classes must have c0_cap == 0 so BPF touch & frame boost
        //    (gated on !(c0_cap | c1_cap) for verifier budget) never get silently masked.
        // 2) BPF task_is_gpu_bound() must tolerate 1Hz steady KGSL gpubusy updates (>= 1.0s).
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);
        let lut = mpc.step(&base_tel());
        assert_eq!(lut.c0_perf_cap[CHAOS_MCLASS_BALANCED], 0);
        assert_eq!(lut.c0_perf_cap[CHAOS_MCLASS_COMPUTE], 0);
        assert_eq!(lut.c0_perf_cap[CHAOS_MCLASS_GPU], 0);

        let bpf = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/chaos.bpf.c"))
            .expect("chaos.bpf.c must be readable for cross-layer contract audit");
        assert!(
            !bpf.contains("(now - lbt) >= 250000000ULL"),
            "REGRESSION: BPF task_is_gpu_bound 250ms timeout breaks on 1Hz steady KGSL polling!"
        );
        assert!(
            bpf.contains("(now - lbt) >= 1350000000ULL"),
            "BPF task_is_gpu_bound must match sensors.rs 1.35s KGSL freshness window"
        );
        assert!(
            bpf.contains("STAT_LOCK_FUTEX_HANDOFF"),
            "REGRESSION: BPF must increment STAT_LOCK_FUTEX_HANDOFF on userspace futex owner hit"
        );
        assert!(
            !bpf.contains("tctx->tier == TIER_INTERACTIVE || tctx->vendor_hot"),
            "REGRESSION: cur_is_lock_vip must check t0_direct (not diluted tier==T0)"
        );
        assert!(
            MPC_LEASE_NS >= 1_000_000_000,
            "MPC screen-on lease must be >= 1.0s to absorb PMIC glink read jitter"
        );
    }

    #[test]
    fn test_120hz_ui_cpu_jank_boosts_c1_promo_and_prewarms_c1() {
        use crate::abi::ChaosFrameSample;
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // Warm up 120fps UI context cleanly, then inject severe CPU-bound 120Hz jank (~18ms frames).
        let mut t = base_tel();
        t.frame_obs_attached = true;
        t.m12_enabled = true;
        t.gpu_busy_pct = 20;
        let mut seq = 1u64;
        let mut clean = mpc.step(&t);
        for _ in 0..20 {
            t.now_ns += 100_000_000;
            t.frame_samples = (0..12)
                .map(|k| {
                    seq += 1;
                    ChaosFrameSample {
                        seq,
                        done_ns: t.now_ns - (11 - k) * 8_333_000,
                        dt_us: 8_333,
                        gpu_e2e_us: 1_500,
                        ctx_id: 77,
                        tgid_flags: 7726u32 | (1u32 << 25),
                    }
                })
                .collect();
            clean = mpc.step(&t);
        }

        let mut jank = clean;
        for _ in 0..6 {
            t.now_ns += 100_000_000;
            t.frame_samples = (0..5)
                .map(|k| {
                    seq += 1;
                    ChaosFrameSample {
                        seq,
                        done_ns: t.now_ns - (4 - k) * 18_500_000,
                        dt_us: 18_500,
                        gpu_e2e_us: 2_000,
                        ctx_id: 77,
                        tgid_flags: 7726u32 | (1u32 << 25),
                    }
                })
                .collect();
            jank = mpc.step(&t);
        }
        assert!(
            jank.c1_promo_util[0][CHAOS_MCLASS_BALANCED] + 30 < clean.c1_promo_util[0][CHAOS_MCLASS_BALANCED],
            "120Hz CPU jank must decisively lower solo BALANCED C1 promo: clean={} jank={}",
            clean.c1_promo_util[0][CHAOS_MCLASS_BALANCED],
            jank.c1_promo_util[0][CHAOS_MCLASS_BALANCED]
        );
        assert!(jank.c0_t0_floor >= 260, "120Hz CPU jank must lift T0 floor >= 260: got {}", jank.c0_t0_floor);
        assert!(jank.c1_min_perf >= 150, "120Hz severe CPU jank must pre-warm C1 min: got {}", jank.c1_min_perf);
    }

    #[test]
    fn test_sm8750_opp_calibrated_memwall_cap_and_idle_headroom() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let mut mpc = MpcController::new(em);

        // Cool baseline: MEMWALL cap must stay below 2.92GHz (perf=690) cliff (<= 650, base ~575).
        let lut = mpc.step(&base_tel());
        assert!(
            (540..=600).contains(&lut.c0_perf_cap[CHAOS_MCLASS_MEMWALL]),
            "cool MEMWALL cap should target 2.40GHz sweet spot (~575): got {}",
            lut.c0_perf_cap[CHAOS_MCLASS_MEMWALL]
        );

        // Screen-off / idle: headroom converges smoothly down to <= 105 without touching active UI/touch.
        let mut idle = base_tel();
        idle.screen_on = false;
        idle.c0_busy_cores = 0.2;
        idle.c1_busy_cores = 0.0;
        idle.gpu_busy_pct = 0;
        idle.d_t0 = 0;
        let mut ilut = lut;
        for _ in 0..16 {
            idle.now_ns += 100_000_000;
            ilut = mpc.step(&idle);
        }
        assert_eq!(ilut.regime_id, REGIME_IDLE);
        assert!(
            ilut.headroom_pct[CHAOS_MCLASS_BALANCED] <= 105,
            "idle BALANCED headroom should converge <= 105: got {}",
            ilut.headroom_pct[CHAOS_MCLASS_BALANCED]
        );
    }

    #[test]
    fn test_screen_off_active_memwall_unlocks_bus_rails_while_idle_stays_capped() {
        use crate::abi::decode_bus_policy_flags;
        let mut mpc = MpcController::new(EnergyModel::load_or_default());

        // 1) Screen-off true idle standby: DDR capped at 1555 MHz (ceil_p1=3), LLCC at 600 MHz (ceil_p1=3).
        let mut idle = base_tel();
        idle.screen_on = false;
        idle.c0_busy_cores = 0.2;
        idle.c1_busy_cores = 0.0;
        let ilut = mpc.step(&idle);
        assert_eq!(ilut.regime_id, REGIME_IDLE);
        let (_, _, dc_idle, lc_idle) = decode_bus_policy_flags(ilut.flags);
        assert_eq!(dc_idle, 3, "screen-off idle must stay capped at 1555MHz DDR: {dc_idle}");
        assert_eq!(lc_idle, 3, "screen-off idle must stay capped at 600MHz LLCC: {lc_idle}");

        // 2) Screen-off active AMU memwall (e.g. 2 cores DRAM pointer-chase / dex2oat):
        //    must classify as REGIME_MEMWALL and unlock full 4761 MHz DDR + 1211 MHz LLCC!
        let mut mw = base_tel();
        mw.now_ns += 100_000_000;
        mw.screen_on = false;
        mw.c0_busy_cores = 2.0;
        mw.c1_busy_cores = 0.0;
        mw.ipc = 0.90;
        mw.mem_stall_frac = 0.12; // diluted across cluster; AMU reports 2 cores memwalled
        mw.amu_active = true;
        mw.amu_memwall_cpus = 2;
        let mlut = mpc.step(&mw);
        assert_eq!(mlut.regime_id, REGIME_MEMWALL, "AMU 2-core memwall must enter REGIME_MEMWALL");
        let (_, _, dc_mw, lc_mw) = decode_bus_policy_flags(mlut.flags);
        assert_eq!(dc_mw, 10, "screen-off active memwall must unlock 4761MHz DDR: {dc_mw}");
        assert_eq!(lc_mw, 7, "screen-off active memwall must unlock 1211MHz LLCC: {lc_mw}");
    }

    #[test]
    fn test_c1_432ghz_burst_guardrail_caps_warm_and_game_unlocks_cool() {
        let mut mpc = MpcController::new(EnergyModel::load_or_default());
        mpc.c1_boost_unlocked = true;

        // 1) Cool UI/app-launch burst: full 4.32 GHz unlocked (c1_perf_cap == 0).
        let mut cool = base_tel();
        cool.therm.c1_max_c = 52.0;
        cool.therm.skin_c = 32.0;
        let clut = mpc.step(&cool);
        assert_eq!(clut.c1_perf_cap, 0, "cool burst must allow full 4.32GHz: {}", clut.c1_perf_cap);

        // 2) Warm C1 die (>= 70C): cap cleanly to 4.09 GHz (perf=969).
        let mut warm = cool.clone();
        warm.now_ns += 100_000_000;
        warm.therm.c1_max_c = 71.0;
        let wlut = mpc.step(&warm);
        assert_eq!(wlut.c1_perf_cap, 969, "warm C1 must cap 4.32GHz -> 4.09GHz (969): {}", wlut.c1_perf_cap);

        // 3) Cool sustained 3D game: cap cleanly to 4.09 GHz (perf=969) to prevent turbo burn.
        let mut game = cool.clone();
        game.now_ns += 200_000_000;
        game.gpu_freq_mhz = 734;
        game.gpu_busy_pct = 65;
        let glut = mpc.step(&game);
        assert_eq!(glut.regime_id, REGIME_GAME);
        assert_eq!(glut.c1_perf_cap, 969, "REGIME_GAME must cap C1 to 4.09GHz (969): {}", glut.c1_perf_cap);
    }
}
