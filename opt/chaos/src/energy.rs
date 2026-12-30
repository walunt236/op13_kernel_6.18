//! SM8750 coupled-rail physical energy model + forgetting-factor RLS online identifier.
//!
//! Seeds from live kernel debugfs Energy Model (or verified SM8750 32-OPP table),
//! models shared-voltage-rail C0/C1 power with PMU IPC/mem-stall activity & elasticity
//! and Arrhenius thermal leakage, and calibrates gain parameters online via bounded RLS
//! strictly during battery discharge (freezing updates on USB/charging).

use std::fs;
use std::path::Path;

pub const RLS_STATE_PATH: &str = "/data/adb/chaos/energy_model.state";
pub const RLS_DIM: usize = 5;

#[derive(Clone, Copy, Debug)]
pub struct OppPoint {
    pub freq_khz: u32,
    pub perf: u32,
    pub power_eas: f64,
    #[allow(dead_code)]
    pub cost: f64,
}

/// Verified SM8750 (OnePlus 13) C0 (6x Oryon-L Perf, cap=836) Energy Model.
pub const SM8750_C0_OPPS: &[OppPoint] = &[
    OppPoint { freq_khz: 384_000, perf: 90, power_eas: 10_224.0, cost: 1136.0 },
    OppPoint { freq_khz: 556_800, perf: 131, power_eas: 14_825.0, cost: 1131.0 },
    OppPoint { freq_khz: 748_800, perf: 177, power_eas: 22_816.0, cost: 1289.0 },
    OppPoint { freq_khz: 960_000, perf: 227, power_eas: 29_251.0, cost: 1288.0 },
    OppPoint { freq_khz: 1_152_000, perf: 272, power_eas: 35_101.0, cost: 1290.0 },
    OppPoint { freq_khz: 1_363_200, perf: 322, power_eas: 45_227.0, cost: 1404.0 },
    OppPoint { freq_khz: 1_555_200, perf: 368, power_eas: 55_987.0, cost: 1521.0 },
    OppPoint { freq_khz: 1_785_600, perf: 422, power_eas: 69_526.0, cost: 1647.0 },
    OppPoint { freq_khz: 1_996_800, perf: 472, power_eas: 83_846.0, cost: 1776.0 },
    OppPoint { freq_khz: 2_227_200, perf: 527, power_eas: 101_777.0, cost: 1931.0 },
    OppPoint { freq_khz: 2_400_000, perf: 567, power_eas: 117_600.0, cost: 2074.0 },
    OppPoint { freq_khz: 2_745_600, perf: 649, power_eas: 156_920.0, cost: 2417.0 },
    OppPoint { freq_khz: 2_918_400, perf: 690, power_eas: 181_216.0, cost: 2626.0 },
    OppPoint { freq_khz: 3_072_000, perf: 726, power_eas: 202_550.0, cost: 2789.0 },
    OppPoint { freq_khz: 3_321_600, perf: 786, power_eas: 257_224.0, cost: 3272.0 },
    OppPoint { freq_khz: 3_532_800, perf: 836, power_eas: 309_507.0, cost: 3702.0 },
];

/// Verified SM8750 (OnePlus 13) C1 (2x Oryon-M Prime, cap=1024) Energy Model.
pub const SM8750_C1_OPPS: &[OppPoint] = &[
    OppPoint { freq_khz: 1_017_600, perf: 241, power_eas: 43_400.0, cost: 1800.0 },
    OppPoint { freq_khz: 1_209_600, perf: 286, power_eas: 54_579.0, cost: 1908.0 },
    OppPoint { freq_khz: 1_401_600, perf: 332, power_eas: 67_710.0, cost: 2039.0 },
    OppPoint { freq_khz: 1_689_600, perf: 400, power_eas: 90_623.0, cost: 2265.0 },
    OppPoint { freq_khz: 1_958_400, perf: 464, power_eas: 113_223.0, cost: 2440.0 },
    OppPoint { freq_khz: 2_246_400, perf: 532, power_eas: 142_934.0, cost: 2686.0 },
    OppPoint { freq_khz: 2_438_400, perf: 577, power_eas: 166_230.0, cost: 2880.0 },
    OppPoint { freq_khz: 2_649_600, perf: 628, power_eas: 193_081.0, cost: 3074.0 },
    OppPoint { freq_khz: 2_841_600, perf: 673, power_eas: 220_874.0, cost: 3281.0 },
    OppPoint { freq_khz: 3_072_000, perf: 728, power_eas: 262_065.0, cost: 3599.0 },
    OppPoint { freq_khz: 3_283_200, perf: 778, power_eas: 303_173.0, cost: 3896.0 },
    OppPoint { freq_khz: 3_513_600, perf: 832, power_eas: 356_712.0, cost: 4287.0 },
    OppPoint { freq_khz: 3_801_600, perf: 901, power_eas: 441_417.0, cost: 4899.0 },
    OppPoint { freq_khz: 4_089_600, perf: 969, power_eas: 538_530.0, cost: 5557.0 },
    OppPoint { freq_khz: 4_204_800, perf: 996, power_eas: 594_955.0, cost: 5973.0 },
    OppPoint { freq_khz: 4_320_000, perf: 1024, power_eas: 655_164.0, cost: 6398.0 },
];

/// Verified SM8750 (OnePlus 13) DDR 10-OPP table (MHz) and screen-off symmetric-calibrated 2S
/// incremental static rail power (mW, bl=0, 20.9C, fwd+rev sweep):
/// 547..3686 MHz is flat (~443..460 mW total system -> 15..65 mW incremental DDR rail);
/// 4224 MHz steps +~75 mW (517 mW total) and 4761 MHz steps +~180 mW (622 mW total).
pub const SM8750_DDR_OPPS_MHZ: [u32; 10] = [547, 1353, 1555, 1708, 2092, 2736, 3187, 3686, 4224, 4761];
pub const SM8750_DDR_STATIC_2S_MW: [f64; 10] = [15.0, 24.0, 28.0, 32.0, 38.0, 46.0, 54.0, 65.0, 140.0, 245.0];

/// Verified SM8750 (OnePlus 13) LLCC 7-OPP table (MHz) and screen-off symmetric-calibrated 2S
/// incremental static rail power (mW, bl=0, 20.9C, fwd+rev sweep):
/// 350..933 MHz is flat (~393..402 mW total system -> 10..38 mW incremental LLCC rail), making
/// 933 MHz (idx 4) the exact free sweet spot; 1066/1211 MHz cross a +~200 mW MX/CX voltage cliff
/// (603 / 584 mW total in both forward and reverse sweeps).
pub const SM8750_LLCC_OPPS_MHZ: [u32; 7] = [350, 533, 600, 806, 933, 1066, 1211];
pub const SM8750_LLCC_STATIC_2S_MW: [f64; 7] = [10.0, 16.0, 20.0, 28.0, 38.0, 235.0, 255.0];

/// Estimate 2S DDR + LLCC rail power (mW) for discrete OPP indices and memory traffic intensity (0..1).
#[inline]
pub fn bus_rail_power_mw(ddr_idx: usize, llcc_idx: usize, traffic: f64) -> f64 {
    let di = ddr_idx.min(SM8750_DDR_OPPS_MHZ.len() - 1);
    let li = llcc_idx.min(SM8750_LLCC_OPPS_MHZ.len() - 1);
    let t = traffic.clamp(0.0, 1.0);
    let ddr_dyn = (SM8750_DDR_OPPS_MHZ[di] as f64 / 4761.0).powf(1.35) * 760.0 * t;
    let llcc_dyn = (SM8750_LLCC_OPPS_MHZ[li] as f64 / 1211.0).powf(1.25) * 140.0 * t;
    SM8750_DDR_STATIC_2S_MW[di] + SM8750_LLCC_STATIC_2S_MW[li] + ddr_dyn + llcc_dyn
}

/// Estimate OnePlus 13 6.82" LTPO OLED panel + DPU power (mW) from normalized brightness (0..1).
/// Stripping OLED + DDR/LLCC rail offsets before SoC RLS stops brightness/bus swings from pinning c0/leak.
#[inline]
pub fn oled_display_power_mw(screen_on: bool, brightness_norm: f64) -> f64 {
    if !screen_on {
        return 0.0;
    }
    let b = brightness_norm.clamp(0.0, 1.0);
    180.0 + 1450.0 * b.powf(1.8)
}

/// Default physical parameter prior: [theta_c0, theta_c1, theta_gpu, theta_leak, theta_base_mw].
/// Calibrated against live OnePlus 13 2S battery OPP sweeps (OLED + bus rails stripped):
/// C0 @ 3.53 GHz (309.5 kEAS) ~ 0.97W/core => theta_c0 ~ 3.4 mW/kEAS;
/// C1 @ 4.09 GHz (538.5 kEAS) ~ 1.88W/core => theta_c1 ~ 3.3 mW/kEAS;
/// Adreno 830 + GX subsystem @ 1100 MHz 100% ~ 7.2-9.5W => theta_gpu ~ 7200 mW;
/// Non-OLED static board/radio/PMIC idle baseline ~ 260 mW.
pub const THETA_PRIOR: [f64; RLS_DIM] = [3.4, 3.3, 7200.0, 110.0, 260.0];
pub const THETA_MIN: [f64; RLS_DIM] = [2.2, 2.2, 1500.0, 30.0, 100.0];
pub const THETA_MAX: [f64; RLS_DIM] = [6.0, 6.0, 12_000.0, 500.0, 1500.0];
const C1_C0_RATIO_MIN: f64 = 0.78;
const C1_C0_RATIO_MAX: f64 = 1.15;
const RLS_LAMBDA: f64 = 0.992;
// OnePlus 13 2S fuel gauge has ~10 mA quantization (~88 mW LSB); R = sigma^2 = 100^2 mW^2.
const RLS_MEAS_VAR: f64 = 10_000.0;
const RLS_INIT_VAR: [f64; RLS_DIM] = [1.0, 1.0, 4e5, 800.0, 3e4];
// Minimum excitation thresholds before a parameter may absorb battery innovation:
// - phi_gpu >= 0.12 prevents 222MHz UI (~0.025) + Wi-Fi/video bursts from pinning theta[gpu] -> MAX
// - phi_leak >= 1.15 requires warm silicon (>~52C) so Arrhenius leakage separates cleanly from flat base
const RLS_EXC_MIN: [f64; RLS_DIM] = [18.0, 18.0, 0.12, 1.15, 0.1];
const RLS_HUBER_ERR_MW: f64 = 1500.0;

#[inline]
fn project_silicon_coupling(theta: &mut [f64; RLS_DIM]) {
    for i in 0..RLS_DIM {
        if !theta[i].is_finite() {
            theta[i] = THETA_PRIOR[i];
        }
        theta[i] = theta[i].clamp(THETA_MIN[i], THETA_MAX[i]);
    }
    // C0 & C1 share the same N3E silicon & kernel EM unit; prevent collinearity from tearing them apart.
    let lo = (theta[0] * C1_C0_RATIO_MIN).max(THETA_MIN[1]);
    let hi = (theta[0] * C1_C0_RATIO_MAX).min(THETA_MAX[1]);
    if theta[1] < lo {
        let mid = 0.5 * (theta[0] + theta[1] / C1_C0_RATIO_MIN);
        theta[0] = mid.clamp(THETA_MIN[0], THETA_MAX[0]);
        theta[1] = (theta[0] * C1_C0_RATIO_MIN).clamp(THETA_MIN[1], THETA_MAX[1]);
    } else if theta[1] > hi {
        let mid = 0.5 * (theta[0] + theta[1] / C1_C0_RATIO_MAX);
        theta[0] = mid.clamp(THETA_MIN[0], THETA_MAX[0]);
        theta[1] = (theta[0] * C1_C0_RATIO_MAX).clamp(THETA_MIN[1], THETA_MAX[1]);
    }
}

#[inline]
pub fn arrhenius_leak(temp_c: f64) -> f64 {
    let dt = (temp_c - 35.0).max(0.0).min(70.0);
    (0.026 * dt).exp()
}

/// Dynamic switching capacitance multiplier from hardware PMU IPC and memory-stall fraction.
/// Memory stalls lower core ALU switching slightly while keeping L2/LLCC/DDR bus active.
#[inline]
pub fn activity_factor(ipc: f64, mem_stall_frac: f64) -> f64 {
    (0.78 + 0.16 * ipc.clamp(0.2, 4.5) - 0.25 * mem_stall_frac.clamp(0.0, 1.0)).clamp(0.65, 1.35)
}

/// Frequency-to-throughput elasticity: memory-bound threads gain less speedup from higher clocks.
#[inline]
pub fn freq_elasticity(ipc: f64, mem_stall_frac: f64) -> f64 {
    let low_ipc_pen = (1.0 - ipc.clamp(0.2, 4.5)).max(0.0);
    (1.0 - 0.85 * mem_stall_frac.clamp(0.0, 1.0) - 0.12 * low_ipc_pen).clamp(0.28, 1.0)
}

#[derive(Clone, Debug)]
pub struct EnergyModel {
    pub c0_opps: Vec<OppPoint>,
    pub c1_opps: Vec<OppPoint>,
    pub theta: [f64; RLS_DIM],
    pub cov: [[f64; RLS_DIM]; RLS_DIM],
    pub rls_updates: u64,
    pub ema_err_mw: f64,
}

impl EnergyModel {
    pub fn load_or_default() -> Self {
        let (c0_opps, c1_opps) = load_debugfs_em().unwrap_or_else(|| {
            (SM8750_C0_OPPS.to_vec(), SM8750_C1_OPPS.to_vec())
        });
        let mut cov = [[0.0; RLS_DIM]; RLS_DIM];
        for i in 0..RLS_DIM {
            cov[i][i] = RLS_INIT_VAR[i];
        }
        let mut em = Self {
            c0_opps,
            c1_opps,
            theta: THETA_PRIOR,
            cov,
            rls_updates: 0,
            ema_err_mw: 0.0,
        };
        em.load_rls_state(RLS_STATE_PATH);
        em
    }

    pub fn reset_rls(&mut self) {
        self.theta = THETA_PRIOR;
        self.cov = [[0.0; RLS_DIM]; RLS_DIM];
        for i in 0..RLS_DIM {
            self.cov[i][i] = RLS_INIT_VAR[i];
        }
        self.rls_updates = 0;
        self.ema_err_mw = 0.0;
        let _ = fs::remove_file(RLS_STATE_PATH);
    }

    /// Lookup lowest OPP whose `perf >= demand_perf`, skipping inefficient C0 OPPs (384/748 MHz).
    pub fn opp_for_perf(&self, cluster: usize, demand_perf: f64) -> &OppPoint {
        let table = if cluster == 0 { &self.c0_opps } else { &self.c1_opps };
        let req = demand_perf.max(0.0);
        for p in table {
            if cluster == 0 && (p.freq_khz == 384_000 || p.freq_khz == 748_800) {
                continue;
            }
            if p.perf as f64 >= req {
                return p;
            }
        }
        table.last().expect("OPP table non-empty")
    }

    /// Lookup exact or nearest OPP by kHz frequency (for time_in_state power integration).
    pub fn opp_for_freq(&self, cluster: usize, freq_khz: u32) -> &OppPoint {
        let table = if cluster == 0 { &self.c0_opps } else { &self.c1_opps };
        let mut best = &table[0];
        let mut best_diff = best.freq_khz.abs_diff(freq_khz);
        for p in table.iter().skip(1) {
            let d = p.freq_khz.abs_diff(freq_khz);
            if d < best_diff {
                best = p;
                best_diff = d;
            }
        }
        best
    }

    /// Coupled-rail cluster power (mW) when `n_active` cores share voltage rail at `rail_perf`
    /// with total utilization `sum_util_norm` (in units of 1.0 = 1 full core @ max capacity).
    ///
    /// Crucial SM8750 physics: a single heavy thread that raises C0's shared frequency rail
    /// multiplies the dynamic energy of ALL busy sibling cores on C0!
    pub fn coupled_cluster_power_mw(
        &self,
        cluster: usize,
        rail_demand_perf: f64,
        sum_util_sys: f64,
        n_active_cores: f64,
        temp_c: f64,
        ipc: f64,
        mem_stall_frac: f64,
    ) -> f64 {
        if sum_util_sys <= 1e-3 && n_active_cores <= 1e-3 {
            return 0.0;
        }
        let opp = self.opp_for_perf(cluster, rail_demand_perf);
        let opp_perf = (opp.perf as f64).max(1.0);
        // Active duty cycles summed across cores in this cluster when clocked at `opp_perf`.
        let duty_sum = (sum_util_sys / opp_perf).clamp(0.0, if cluster == 0 { 6.0 } else { 2.0 });
        let keas_dyn = (opp.power_eas * 1e-3) * duty_sum * activity_factor(ipc, mem_stall_frac);
        let theta_k = if cluster == 0 { self.theta[0] } else { self.theta[1] };
        let dyn_mw = theta_k * keas_dyn;
        // Static leakage scales with active core count and Arrhenius die temperature.
        let cluster_leak_scale = if cluster == 0 { 0.14 } else { 0.28 };
        let leak_mw = self.theta[3] * cluster_leak_scale * n_active_cores.max(0.25) * arrhenius_leak(temp_c);
        dyn_mw + leak_mw
    }

    /// Build 5D regression feature vector phi_t from observed hardware telemetry over a tick window.
    pub fn build_features(
        &self,
        c0_tis: &[(u32, u64)],
        c1_tis: &[(u32, u64)],
        c0_busy_cores: f64,
        c1_busy_cores: f64,
        gpu_freq_mhz: u32,
        gpu_busy_pct: u32,
        t_c0: f64,
        t_c1: f64,
        t_gpu: f64,
        ipc: f64,
        mem_stall_frac: f64,
    ) -> [f64; RLS_DIM] {
        let act = activity_factor(ipc, mem_stall_frac);
        let avg_keas = |cluster: usize, tis: &[(u32, u64)]| -> f64 {
            let tot: u64 = tis.iter().map(|(_, d)| *d).sum();
            if tot == 0 {
                return 0.0;
            }
            let sum: f64 = tis
                .iter()
                .map(|&(fk, dt)| self.opp_for_freq(cluster, fk).power_eas * 1e-3 * dt as f64)
                .sum();
            sum / tot as f64
        };
        let phi_c0 = avg_keas(0, c0_tis) * c0_busy_cores.clamp(0.0, 6.0) * act;
        let phi_c1 = avg_keas(1, c1_tis) * c1_busy_cores.clamp(0.0, 2.0) * act;
        let gf = (gpu_freq_mhz as f64 / 1100.0).clamp(0.0, 1.1);
        let busy = (gpu_busy_pct as f64 / 100.0).clamp(0.0, 1.0);
        // Adreno 830 ARC V^2*f + active GX/DDR memory subsystem scales ~gf^1.65 (not gf^3):
        // matches live OP13 2S measurements across 222MHz UI (~0.2W), 607MHz (~3.1W), 1100MHz (~7-9W).
        let phi_gpu = (0.94 * gf.powf(1.65) + 0.06 * gf) * busy;
        let phi_leak = 0.14 * c0_busy_cores.max(0.5) * arrhenius_leak(t_c0)
            + 0.28 * c1_busy_cores.max(0.2) * arrhenius_leak(t_c1)
            + 0.20 * arrhenius_leak(t_gpu);
        [phi_c0, phi_c1, phi_gpu, phi_leak, 1.0]
    }

    #[inline]
    pub fn predict_mw(&self, phi: &[f64; RLS_DIM]) -> f64 {
        let mut p = 0.0;
        for i in 0..RLS_DIM {
            p += self.theta[i] * phi[i];
        }
        p.max(50.0)
    }

    #[inline]
    pub fn predict_total_mw(&self, phi: &[f64; RLS_DIM], offset_mw: f64) -> f64 {
        (self.predict_mw(phi) + offset_mw.max(0.0)).max(50.0)
    }

    /// Bounded RLS update after subtracting known OLED display + DDR/LLCC bus rail power.
    pub fn update_rls_with_offset(
        &mut self,
        phi: &[f64; RLS_DIM],
        meas_power_mw: f64,
        offset_mw: f64,
        discharging: bool,
    ) -> f64 {
        let off = offset_mw.clamp(0.0, 3000.0);
        if !discharging || meas_power_mw < 150.0 || meas_power_mw > 25_000.0 {
            return self.predict_total_mw(phi, off);
        }
        let soc_meas = (meas_power_mw - off).max(150.0);
        self.update_rls(phi, soc_meas, true) + off
    }

    /// Bounded forgetting-factor RLS update. Returns predicted power before update.
    /// MUST only be called with real discharging battery power (`discharging == true`).
    pub fn update_rls(&mut self, phi: &[f64; RLS_DIM], meas_power_mw: f64, discharging: bool) -> f64 {
        let pred = self.predict_mw(phi);
        if !discharging || meas_power_mw < 150.0 || meas_power_mw > 25_000.0 {
            return pred;
        }
        let raw_err = meas_power_mw - pred;
        // Reject extreme transient glitches (>6W single-tick spikes from radio/camera flash).
        if raw_err.abs() > 6000.0 && self.rls_updates > 10 {
            return pred;
        }
        // Huber-clip innovation so transient Wi-Fi/5G/video-decoder spikes cannot slam gains to walls.
        let err = raw_err.clamp(-RLS_HUBER_ERR_MW, RLS_HUBER_ERR_MW);

        // Excitation mask: zero out unexcited channels so low-freq UI never corrupts theta[gpu]
        // and room-temperature collinearity (arrhenius_leak ~ 1.0) never pins theta[leak] -> MIN.
        let mut excited = [false; RLS_DIM];
        let mut phi_eff = [0.0f64; RLS_DIM];
        for i in 0..RLS_DIM {
            if phi[i].abs() >= RLS_EXC_MIN[i] {
                excited[i] = true;
                phi_eff[i] = phi[i];
            }
        }

        // Full P * phi_eff (phi_eff[j] == 0 for unexcited j): mathematically guaranteed PSD!
        let mut p_phi = [0.0f64; RLS_DIM];
        for i in 0..RLS_DIM {
            let mut s = 0.0;
            for j in 0..RLS_DIM {
                s += self.cov[i][j] * phi_eff[j];
            }
            p_phi[i] = s;
        }
        let mut denom = RLS_LAMBDA * RLS_MEAS_VAR;
        for i in 0..RLS_DIM {
            denom += phi_eff[i] * p_phi[i];
        }
        if denom <= 1e-9 || !denom.is_finite() {
            return pred;
        }

        let mut k_full = [0.0f64; RLS_DIM];
        for i in 0..RLS_DIM {
            k_full[i] = p_phi[i] / denom;
            if excited[i] {
                let mut next = self.theta[i] + k_full[i] * err;
                next += 0.0015 * (THETA_PRIOR[i] - next);
                self.theta[i] = next;
            } else {
                // Gentle prior anchor only; never absorb residual error on unexcited dimensions.
                self.theta[i] += 0.002 * (THETA_PRIOR[i] - self.theta[i]);
            }
        }
        project_silicon_coupling(&mut self.theta);

        // Exact Schur rank-1 update + diagonal congruence forgetting D * P_post * D:
        // guaranteed symmetric PSD forever while preventing covariance windup on unexcited dims.
        let sqrt_inv_l = (1.0 / RLS_LAMBDA).sqrt();
        let mut next_cov = [[0.0f64; RLS_DIM]; RLS_DIM];
        for i in 0..RLS_DIM {
            let si = if excited[i] { sqrt_inv_l } else { 1.0 };
            for j in 0..RLS_DIM {
                let sj = if excited[j] { sqrt_inv_l } else { 1.0 };
                next_cov[i][j] = (self.cov[i][j] - k_full[i] * p_phi[j]) * si * sj;
            }
        }
        for i in 0..RLS_DIM {
            self.cov[i][i] = next_cov[i][i].clamp(1e-3, RLS_INIT_VAR[i]);
        }
        for i in 0..RLS_DIM {
            for j in (i + 1)..RLS_DIM {
                let sym = 0.5 * (next_cov[i][j] + next_cov[j][i]);
                let lim = 0.85 * (self.cov[i][i] * self.cov[j][j]).sqrt();
                let capped = sym.clamp(-lim, lim);
                self.cov[i][j] = capped;
                self.cov[j][i] = capped;
            }
        }

        self.rls_updates += 1;
        let abs_e = raw_err.abs();
        self.ema_err_mw = if self.rls_updates == 1 {
            abs_e
        } else {
            0.9 * self.ema_err_mw + 0.1 * abs_e
        };
        pred
    }

    pub fn save_rls_state(&self, path: &str) {
        if let Some(parent) = Path::new(path).parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut s = format!(
            "v5 updates={} ema_err={:.3}\ntheta={:.6},{:.6},{:.6},{:.6},{:.6}\n",
            self.rls_updates,
            self.ema_err_mw,
            self.theta[0], self.theta[1], self.theta[2], self.theta[3], self.theta[4]
        );
        for i in 0..RLS_DIM {
            s.push_str(&format!(
                "cov{}={:.6},{:.6},{:.6},{:.6},{:.6}\n",
                i, self.cov[i][0], self.cov[i][1], self.cov[i][2], self.cov[i][3], self.cov[i][4]
            ));
        }
        let tmp = format!("{path}.tmp");
        if fs::write(&tmp, s).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }

    pub fn load_rls_state(&mut self, path: &str) -> bool {
        let Ok(txt) = fs::read_to_string(path) else {
            return false;
        };
        let mut theta = self.theta;
        let mut cov = self.cov;
        let mut updates = 0u64;
        let mut ema_err = 0.0f64;
        let mut got_v5 = false;
        let mut got_theta = false;

        for line in txt.lines() {
            if let Some(rest) = line.strip_prefix("v5 ") {
                got_v5 = true;
                for tok in rest.split_whitespace() {
                    if let Some(v) = tok.strip_prefix("updates=") {
                        updates = v.parse().unwrap_or(0);
                    } else if let Some(v) = tok.strip_prefix("ema_err=") {
                        ema_err = v.parse().unwrap_or(0.0);
                    }
                }
            } else if let Some(rest) = line.strip_prefix("theta=") {
                let vals: Vec<f64> = rest.split(',').filter_map(|x| x.parse().ok()).collect();
                if vals.len() == RLS_DIM && vals.iter().all(|v| v.is_finite()) {
                    for i in 0..RLS_DIM {
                        theta[i] = vals[i].clamp(THETA_MIN[i], THETA_MAX[i]);
                    }
                    got_theta = true;
                }
            } else if let Some(rest) = line.strip_prefix("cov") {
                if let Some((idx_s, row_s)) = rest.split_once('=') {
                    if let Ok(i) = idx_s.parse::<usize>() {
                        if i < RLS_DIM {
                            let vals: Vec<f64> = row_s.split(',').filter_map(|x| x.parse().ok()).collect();
                            if vals.len() == RLS_DIM && vals.iter().all(|v| v.is_finite()) {
                                for j in 0..RLS_DIM {
                                    cov[i][j] = vals[j];
                                }
                            }
                        }
                    }
                }
            }
        }
        if got_v5 && got_theta {
            project_silicon_coupling(&mut theta);
            for i in 0..RLS_DIM {
                cov[i][i] = cov[i][i].clamp(1e-3, RLS_INIT_VAR[i]);
            }
            for i in 0..RLS_DIM {
                for j in (i + 1)..RLS_DIM {
                    let sym = 0.5 * (cov[i][j] + cov[j][i]);
                    let lim = 0.85 * (cov[i][i] * cov[j][j]).sqrt();
                    let capped = sym.clamp(-lim, lim);
                    cov[i][j] = capped;
                    cov[j][i] = capped;
                }
            }
            self.theta = theta;
            self.cov = cov;
            self.rls_updates = updates;
            self.ema_err_mw = ema_err.clamp(0.0, 10_000.0);
            true
        } else {
            false
        }
    }
}

fn find_debugfs_root() -> Option<String> {
    if Path::new("/sys/kernel/debug/energy_model/cpu0").is_dir() {
        return Some("/sys/kernel/debug".into());
    }
    let mounts = fs::read_to_string("/proc/mounts").ok()?;
    for line in mounts.lines() {
        let mut it = line.split_whitespace();
        let _dev = it.next()?;
        let mnt = it.next()?;
        let fstype = it.next()?;
        if fstype == "debugfs" {
            let candidate = format!("{mnt}/energy_model/cpu0");
            if Path::new(&candidate).is_dir() {
                return Some(mnt.to_owned());
            }
        }
    }
    None
}

fn load_cluster_em(dir: &Path) -> Option<Vec<OppPoint>> {
    let mut pts = Vec::new();
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("ps:") {
            continue;
        }
        let p = entry.path();
        let r = |f: &str| fs::read_to_string(p.join(f)).ok()?.trim().parse::<u64>().ok();
        let (Some(fk), Some(pw), Some(cs), Some(pf)) =
            (r("frequency"), r("power"), r("cost"), r("performance"))
        else {
            continue;
        };
        if fk > 0 && pf > 0 {
            pts.push(OppPoint {
                freq_khz: fk as u32,
                perf: pf as u32,
                power_eas: pw as f64,
                cost: cs as f64,
            });
        }
    }
    if pts.len() < 4 {
        return None;
    }
    pts.sort_by_key(|p| p.freq_khz);
    Some(pts)
}

fn load_debugfs_em() -> Option<(Vec<OppPoint>, Vec<OppPoint>)> {
    let root = find_debugfs_root()?;
    let c0 = load_cluster_em(Path::new(&format!("{root}/energy_model/cpu0")))?;
    let c1 = load_cluster_em(Path::new(&format!("{root}/energy_model/cpu6")))?;
    Some((c0, c1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rls_synthetic_convergence_and_usb_freeze() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let true_theta = [4.9, 4.6, 3200.0, 180.0, 1100.0];

        // 80 deterministic excitation samples simulating varied C0/C1/GPU/thermal regimes.
        for step in 0..80usize {
            let s = step as f64;
            let phi = [
                20.0 + 260.0 * ((s * 0.37).sin().abs()),
                10.0 + 380.0 * ((s * 0.53 + 0.7).sin().abs()),
                0.05 + 0.85 * ((s * 0.29 + 1.3).cos().abs()),
                0.8 + 1.8 * ((s * 0.19).sin().abs()),
                1.0,
            ];
            let mut y = 0.0;
            for i in 0..RLS_DIM {
                y += true_theta[i] * phi[i];
            }
            // Small deterministic measurement jitter (+/- 15 mW)
            let noise = if step % 2 == 0 { 12.0 } else { -12.0 };
            em.update_rls(&phi, y + noise, true);
        }

        assert!(em.rls_updates == 80);
        // Check prediction error on unseen test vector < 3%.
        let test_phi = [180.0, 220.0, 0.45, 1.4, 1.0];
        let true_y: f64 = (0..RLS_DIM).map(|i| true_theta[i] * test_phi[i]).sum();
        let pred_y = em.predict_mw(&test_phi);
        let rel_err = (pred_y - true_y).abs() / true_y;
        assert!(rel_err < 0.03, "RLS rel_err={rel_err:.4} pred={pred_y:.1} true={true_y:.1}");

        // Verify USB/charging freeze: passing discharging=false must not move theta at all.
        let frozen = em.theta;
        for _ in 0..20 {
            em.update_rls(&test_phi, 19_000.0, false);
        }
        assert_eq!(em.theta, frozen);
        assert_eq!(em.rls_updates, 80);
    }

    #[test]
    fn test_coupled_rail_physics_sibling_penalty() {
        let em = EnergyModel::load_or_default();
        // Solo heavy task on C0 vs C1 at util=740: C0 @ 3.32 GHz is cheaper than C1!
        let p_c0_solo = em.coupled_cluster_power_mw(0, 740.0, 740.0, 1.0, 42.0, 1.6, 0.05);
        let p_c1_solo = em.coupled_cluster_power_mw(1, 740.0, 740.0, 1.0, 42.0, 1.6, 0.05);
        assert!(p_c0_solo < p_c1_solo, "solo C0 ({p_c0_solo:.1}) should beat C1 ({p_c1_solo:.1})");

        // Coupled rail: 4 busy C0 siblings @ util=320 each (total 1280) + 1 heavy thread @ 700.
        // Keeping heavy thread on C0 drags ALL 5 cores' rail up to 700; moving it to C1 lets C0 stay at 320!
        let p_base_c0 = em.coupled_cluster_power_mw(0, 320.0, 1280.0, 4.0, 45.0, 1.6, 0.05);
        let p_stay_c0 = em.coupled_cluster_power_mw(0, 700.0, 1980.0, 5.0, 45.0, 1.6, 0.05) - p_base_c0;
        let p_move_c1 = em.coupled_cluster_power_mw(1, 700.0, 700.0, 1.0, 45.0, 1.6, 0.05);
        assert!(
            p_move_c1 < p_stay_c0,
            "with 4 siblings, moving heavy thread to C1 ({p_move_c1:.1}mW) must beat dragging C0 rail ({p_stay_c0:.1}mW)"
        );
    }

    #[test]
    fn test_rls_collinear_unmodeled_load_preserves_c1_c0_ratio() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        // Simulate 400 overnight ticks with collinear C0/C1 + unmodeled +1100mW OLED/5G load.
        for step in 0..400usize {
            let s = step as f64;
            let c0 = 80.0 + 140.0 * (s * 0.23).sin().abs();
            let c1 = 15.0 + 60.0 * (s * 0.23 + 0.1).sin().abs();
            let phi = [c0, c1, 0.1, 1.0, 1.0];
            let meas = 5.0 * c0 + 3.2 * c1 + 1100.0 + 700.0;
            em.update_rls(&phi, meas, true);
        }
        let ratio = em.theta[1] / em.theta[0];
        assert!(
            (C1_C0_RATIO_MIN - 1e-6..=C1_C0_RATIO_MAX + 1e-6).contains(&ratio),
            "C1/C0 ratio drifted out of physical bounds: theta={:?} ratio={ratio:.3}",
            em.theta
        );
    }

    #[test]
    fn test_adreno830_mid_and_high_gpu_power_scaling() {
        let em = EnergyModel::load_or_default();
        let phi_ui = em.build_features(&[], &[], 0.5, 0.0, 222, 35, 36.0, 36.0, 34.0, 1.2, 0.05);
        let phi_607 = em.build_features(&[], &[], 1.0, 0.2, 607, 95, 48.0, 47.0, 51.0, 1.5, 0.03);
        let phi_1100 = em.build_features(&[], &[], 1.5, 0.4, 1100, 82, 55.0, 54.0, 62.0, 1.5, 0.03);
        // 607MHz@95% must predict ~2.5-3.5W GPU contribution (not <0.5W from gf^3).
        let gpu_607 = em.theta[2] * phi_607[2];
        let gpu_1100 = em.theta[2] * phi_1100[2];
        let gpu_ui = em.theta[2] * phi_ui[2];
        assert!(gpu_ui < 350.0, "222MHz UI GPU power too high: {gpu_ui:.1}mW");
        assert!(
            (2200.0..=3600.0).contains(&gpu_607),
            "607MHz@95% GPU power out of physical range: {gpu_607:.1}mW"
        );
        assert!(
            (5200.0..=7500.0).contains(&gpu_1100),
            "1100MHz@82% GPU power out of physical range: {gpu_1100:.1}mW"
        );
    }

    #[test]
    fn test_rls_v3_oled_and_bus_offset_prevents_boundary_pinning() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        let true_theta = [4.4, 4.0, 8100.0, 145.0, 480.0];

        // 200 mixed indoor/outdoor brightness & DDR/LLCC rail steps: stripping OLED+bus offset
        // must converge cleanly without pinning c0 to MAX or leak to MIN.
        for step in 0..200usize {
            let s = step as f64;
            let phi = [
                30.0 + 180.0 * (s * 0.31).sin().abs(),
                10.0 + 140.0 * (s * 0.47 + 0.4).sin().abs(),
                0.02 + 0.65 * (s * 0.23 + 0.9).cos().abs(),
                0.6 + 1.4 * (s * 0.17).sin().abs(),
                1.0,
            ];
            let br = 0.15 + 0.80 * (s * 0.13).sin().abs();
            let ddr_idx = step % SM8750_DDR_OPPS_MHZ.len();
            let llcc_idx = step % SM8750_LLCC_OPPS_MHZ.len();
            let off = oled_display_power_mw(true, br) + bus_rail_power_mw(ddr_idx, llcc_idx, 0.45);
            let true_soc: f64 = (0..RLS_DIM).map(|i| true_theta[i] * phi[i]).sum();
            em.update_rls_with_offset(&phi, true_soc + off, off, true);
        }
        assert!(
            em.theta[0] > 3.0 && em.theta[0] < 5.5,
            "v3 RLS c0 pinned to boundary: {:?}",
            em.theta
        );
        assert!(
            em.theta[3] > 60.0 && em.theta[3] < 400.0,
            "v3 RLS leak pinned to boundary: {:?}",
            em.theta
        );
        let test_phi = [120.0, 80.0, 0.35, 1.1, 1.0];
        let test_off = oled_display_power_mw(true, 0.70) + bus_rail_power_mw(5, 4, 0.5);
        let true_tot = (0..RLS_DIM).map(|i| true_theta[i] * test_phi[i]).sum::<f64>() + test_off;
        let pred_tot = em.predict_total_mw(&test_phi, test_off);
        let rel_err = (pred_tot - true_tot).abs() / true_tot;
        assert!(rel_err < 0.04, "v3 RLS total rel_err={rel_err:.4} pred={pred_tot:.1} true={true_tot:.1}");
    }

    #[test]
    fn test_rls_v4_excitation_gate_blocks_222mhz_ui_gpu_and_roomtemp_leak_pinning() {
        let mut em = EnergyModel::load_or_default();
        em.reset_rls();
        // Simulate 300 ticks of 222MHz Twitter/social scrolling at cool room temp (36C) with
        // +1500mW unmodeled Wi-Fi/video-decoder spikes: theta[gpu] must NOT jump to MAX and
        // theta[leak] must NOT collapse to MIN!
        for step in 0..300usize {
            let s = step as f64;
            let phi = em.build_features(
                &[(1_555_200, 10)],
                &[(1_017_600, 10)],
                0.8 + 0.6 * (s * 0.3).sin().abs(),
                0.05,
                222,
                35,
                36.0,
                35.0,
                33.0,
                1.2,
                0.05,
            );
            let burst = if step % 3 == 0 { 1600.0 } else { 300.0 };
            let off = oled_display_power_mw(true, 0.30) + bus_rail_power_mw(0, 0, 0.25);
            let meas = em.predict_total_mw(&phi, off) + burst;
            em.update_rls_with_offset(&phi, meas, off, true);
        }
        assert!(
            (em.theta[2] - THETA_PRIOR[2]).abs() < 100.0,
            "222MHz UI bursts must NOT corrupt theta[gpu]: got {:.1}",
            em.theta[2]
        );
        assert!(
            em.theta[3] > 80.0 && em.theta[3] < 200.0,
            "room-temp UI must NOT pin theta[leak] to floor/ceiling: got {:.1}",
            em.theta[3]
        );
    }
}
