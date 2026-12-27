//! M21 (Peak C) 3D V_min(f, T_die, di/dt) Shadow-Dual-Voltage GMU Surfer.
//!
//! Drives sub-100us zero-coldboot `surf 0|1` transitions on `/sys/class/kgsl/kgsl-3d0/chaos_gpu_uv`
//! strictly when the user/system has enabled 23-slot Shadow-Dual-Voltage mode (`shadow=1`).
//! Completely dormant and zero-overhead on M17/M18 kernels or when `shadow=0`.

use std::fs;

pub const CHAOS_GPU_UV_PATH: &str = "/sys/class/kgsl/kgsl-3d0/chaos_gpu_uv";

const SURF_THERM_SAFE_C: f64 = 46.0;
const SURF_THERM_UV_C: f64 = 42.0;
const SURF_DIDT_RAMP_PCT: i32 = 45;
const SURF_DIDT_HOLD_NS: u64 = 1_500_000_000;
const SURF_PROBE_INTERVAL_NS: u64 = 1_000_000_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShadowGpuSnapshot {
    pub shadow_enabled: bool,
    pub surf_uv: bool,
    pub rollbacks: u32,
    pub hfi_rejects: u32,
}

pub fn parse_gpu_uv_header(header: &str) -> ShadowGpuSnapshot {
    let mut snap = ShadowGpuSnapshot::default();
    let line = header.lines().next().unwrap_or("");
    for tok in line.split_whitespace() {
        if let Some(v) = tok.strip_prefix("shadow=") {
            snap.shadow_enabled = v == "1";
        } else if let Some(v) = tok.strip_prefix("surf=") {
            snap.surf_uv = v == "1";
        } else if let Some(v) = tok.strip_prefix("rollbacks=") {
            snap.rollbacks = v.parse().unwrap_or(0);
        } else if let Some(v) = tok.strip_prefix("hfi_rejects=") {
            snap.hfi_rejects = v.parse().unwrap_or(0);
        }
    }
    snap
}

pub struct ShadowGpuSurfer {
    shadow_enabled: bool,
    cur_uv: bool,
    fault_latched: bool,
    last_rollbacks: u32,
    prev_gpu_busy: u32,
    has_prev_busy: bool,
    safe_until_ns: u64,
    last_probe_ns: u64,
    pub switches: u64,
}

impl ShadowGpuSurfer {
    pub fn new() -> Self {
        let mut s = Self {
            shadow_enabled: false,
            cur_uv: false,
            fault_latched: false,
            last_rollbacks: 0,
            prev_gpu_busy: 0,
            has_prev_busy: false,
            safe_until_ns: 0,
            last_probe_ns: 0,
            switches: 0,
        };
        if let Ok(txt) = fs::read_to_string(CHAOS_GPU_UV_PATH) {
            let snap = parse_gpu_uv_header(&txt);
            s.shadow_enabled = snap.shadow_enabled;
            s.cur_uv = snap.surf_uv;
            s.last_rollbacks = snap.rollbacks;
        }
        s
    }

    /// Pure decision engine: returns `Some(true)` for EXTREME-UV (`surf 1`),
    /// `Some(false)` for SAFE (`surf 0`), or `None` if no state transition needed.
    pub fn decide(
        &mut self,
        now_ns: u64,
        snap: Option<&ShadowGpuSnapshot>,
        gpu_c: f64,
        gpu_busy_pct: u32,
        screen_on: bool,
    ) -> Option<bool> {
        if let Some(sp) = snap {
            if sp.rollbacks > self.last_rollbacks {
                self.last_rollbacks = sp.rollbacks;
                self.fault_latched = true;
            }
            if !sp.shadow_enabled {
                self.shadow_enabled = false;
                self.cur_uv = false;
                self.prev_gpu_busy = gpu_busy_pct;
                return None;
            }
            if !self.shadow_enabled {
                // Freshly enabled shadow mode clears previous fault latch.
                self.shadow_enabled = true;
                self.fault_latched = false;
                self.cur_uv = sp.surf_uv;
            }
        }
        if !self.shadow_enabled {
            self.prev_gpu_busy = gpu_busy_pct;
            return None;
        }

        let ramp = if self.has_prev_busy {
            gpu_busy_pct as i32 - self.prev_gpu_busy as i32
        } else {
            0
        };
        self.prev_gpu_busy = gpu_busy_pct;
        self.has_prev_busy = true;

        if self.fault_latched || !screen_on {
            return if self.cur_uv {
                self.cur_uv = false;
                self.switches += 1;
                Some(false)
            } else {
                None
            };
        }

        // Sudden di/dt spike -> immediate SAFE slot pre-arm hold window.
        if ramp >= SURF_DIDT_RAMP_PCT {
            self.safe_until_ns = now_ns.saturating_add(SURF_DIDT_HOLD_NS);
        }

        let want_safe = gpu_c >= SURF_THERM_SAFE_C || now_ns < self.safe_until_ns;
        let can_uv = gpu_c <= SURF_THERM_UV_C && now_ns >= self.safe_until_ns && ramp < 25;

        if want_safe && self.cur_uv {
            self.cur_uv = false;
            self.switches += 1;
            return Some(false);
        }
        if !want_safe && can_uv && !self.cur_uv {
            self.cur_uv = true;
            self.switches += 1;
            return Some(true);
        }
        None
    }

    /// Guard-loop tick: probes sysfs at 1 Hz and issues sub-100us `surf 0|1` writes on transition.
    pub fn step(&mut self, now_ns: u64, gpu_c: f64, gpu_busy_pct: u32, screen_on: bool) {
        let snap = if now_ns >= self.last_probe_ns.saturating_add(SURF_PROBE_INTERVAL_NS) {
            self.last_probe_ns = now_ns;
            fs::read_to_string(CHAOS_GPU_UV_PATH)
                .ok()
                .map(|s| parse_gpu_uv_header(&s))
        } else {
            None
        };
        if let Some(want_uv) = self.decide(now_ns, snap.as_ref(), gpu_c, gpu_busy_pct, screen_on) {
            let cmd = if want_uv { "surf 1\n" } else { "surf 0\n" };
            let _ = fs::write(CHAOS_GPU_UV_PATH, cmd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_m21_shadow_gpu_surfer_hysteresis_didt_and_fault_latch() {
        let mut s = ShadowGpuSurfer::new();
        let on = ShadowGpuSnapshot {
            shadow_enabled: true,
            surf_uv: false,
            rollbacks: 0,
            hfi_rejects: 0,
        };
        // Cool steady load -> enter EXTREME-UV (surf 1).
        assert_eq!(s.decide(1_000_000_000, Some(&on), 36.0, 40, true), Some(true));
        // Mid-band hysteresis (44C) -> stay in EXTREME-UV.
        assert_eq!(s.decide(1_200_000_000, None, 44.0, 45, true), None);
        // Thermal cliff (>= 46C) -> immediate SAFE (surf 0).
        assert_eq!(s.decide(1_300_000_000, None, 46.5, 50, true), Some(false));
        // Still warm (43C > 42C) -> stay SAFE.
        assert_eq!(s.decide(1_500_000_000, None, 43.0, 50, true), None);
        // Cooled to <= 42C -> return to EXTREME-UV (surf 1).
        assert_eq!(s.decide(1_800_000_000, None, 41.5, 40, true), Some(true));
        // Sudden di/dt spike (+50% busy ramp) -> immediate SAFE hold for 1.5s.
        assert_eq!(s.decide(2_000_000_000, None, 38.0, 90, true), Some(false));
        assert_eq!(s.decide(2_500_000_000, None, 38.0, 90, true), None);
        assert_eq!(s.decide(3_600_000_000, None, 38.0, 88, true), Some(true));
        // Rollback detected -> fault latch forces SAFE.
        let rb = ShadowGpuSnapshot {
            shadow_enabled: true,
            surf_uv: true,
            rollbacks: 1,
            hfi_rejects: 0,
        };
        assert_eq!(s.decide(4_000_000_000, Some(&rb), 35.0, 20, true), Some(false));
        assert_eq!(s.decide(6_000_000_000, None, 35.0, 20, true), None);
    }
}
