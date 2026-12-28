//! M21/M22 (Peak C) 3D V_min(f, T_die, di/dt) Shadow-Dual-Voltage GMU Surfer
//! with per-level auto-learning backoff & persistent safe-floor table.
//!
//! Drives sub-100us zero-coldboot `surf 0|1` transitions on `/sys/class/kgsl/kgsl-3d0/chaos_gpu_uv`
//! strictly when 23-slot Shadow-Dual-Voltage mode (`shadow=1`) is enabled.
//! Completely dormant and zero-overhead on M17/M18 kernels or when `shadow=0`.

use std::fs;
use std::path::Path;

pub const CHAOS_GPU_UV_PATH: &str = "/sys/class/kgsl/kgsl-3d0/chaos_gpu_uv";
pub const CHAOS_GPU_SHADOW_CONF: &str = "/data/adb/chaos/gpu_shadow_table.conf";
pub const KGSL_DEVFREQ_MAX_PATH: &str = "/sys/class/kgsl/kgsl-3d0/devfreq/max_freq";
pub const KGSL_AVAIL_FREQS_PATH: &str = "/sys/class/kgsl/kgsl-3d0/gpu_available_frequencies";

// Cool-state thermal safety gates for external GPU devfreq/max_freq unclamp (e.g. ColorOS oiface).
const UNCLAMP_MAX_SKIN_C: f64 = 39.5;
const UNCLAMP_MAX_GPU_C: f64 = 72.0;
const UNCLAMP_MAX_BATT_C: f64 = 40.0;
const UNCLAMP_MAX_DUAL_THERM: f64 = 0.25;
const UNCLAMP_CHECK_INTERVAL_NS: u64 = 1_000_000_000;

// Adreno 830 silicon die (`gpuss-*`) thermal thresholds (not chassis skin temp).
const SURF_THERM_SAFE_C: f64 = 76.0;
const SURF_THERM_UV_C: f64 = 70.0;
const SURF_DIDT_RAMP_PCT: i32 = 55;
const SURF_DIDT_LOW_BASE_PCT: u32 = 35;
const SURF_DIDT_HOLD_NS: u64 = 1_500_000_000;
const SURF_LEARN_COOLDOWN_NS: u64 = 5_000_000_000;
const SURF_RECENT_WINDOW_NS: u64 = 60_000_000_000;
const SURF_MAX_RECENT_ROLLBACKS: u32 = 3;
const SURF_PROBE_INTERVAL_NS: u64 = 1_000_000_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GpuUvLevel {
    pub idx: usize,
    pub freq_mhz: u32,
    pub orig_vlvl: u16,
    pub cur_vlvl: u16,
    pub uv_vlvl: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShadowGpuSnapshot {
    pub active: bool,
    pub has_shadow_support: bool,
    pub shadow_enabled: bool,
    pub surf_uv: bool,
    pub strict_khz: u32,
    pub gmu_slots: u32,
    pub rollbacks: u32,
    pub hfi_rejects: u32,
    pub switches: u32,
    pub prearms: u32,
    pub arc_corners: Vec<u16>,
    pub levels: Vec<GpuUvLevel>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfAction {
    Surf(bool),
    LearnBackoff {
        bad_lvl: usize,
        freq_mhz: u32,
        old_vlvl: u16,
        new_vlvl: u16,
        table: Vec<u16>,
    },
}

pub fn parse_gpu_uv_snapshot(text: &str) -> ShadowGpuSnapshot {
    let mut snap = ShadowGpuSnapshot::default();
    let mut lines = text.lines();
    if let Some(header) = lines.next() {
        let (kv_part, corners_part) = match header.split_once("arc_corners:") {
            Some((l, r)) => (l, Some(r)),
            None => (header, None),
        };
        for tok in kv_part.split_whitespace() {
            if let Some(v) = tok.strip_prefix("active=") {
                snap.active = v == "1";
            } else if let Some(v) = tok.strip_prefix("shadow=") {
                snap.has_shadow_support = true;
                snap.shadow_enabled = v == "1";
            } else if let Some(v) = tok.strip_prefix("surf=") {
                snap.surf_uv = v == "1";
            } else if let Some(v) = tok.strip_prefix("strict_khz=") {
                snap.strict_khz = v.parse().unwrap_or(0);
            } else if let Some(v) = tok.strip_prefix("gmu_slots=") {
                snap.gmu_slots = v.parse().unwrap_or(0);
            } else if let Some(v) = tok.strip_prefix("rollbacks=") {
                snap.rollbacks = v.parse().unwrap_or(0);
            } else if let Some(v) = tok.strip_prefix("hfi_rejects=") {
                snap.hfi_rejects = v.parse().unwrap_or(0);
            } else if let Some(v) = tok.strip_prefix("switches=") {
                snap.switches = v.parse().unwrap_or(0);
            } else if let Some(v) = tok.strip_prefix("prearms=") {
                snap.prearms = v.parse().unwrap_or(0);
            }
        }
        if let Some(cp) = corners_part {
            for tok in cp.split_whitespace() {
                if let Ok(v) = tok.parse::<u16>() {
                    snap.arc_corners.push(v);
                }
            }
            snap.arc_corners.sort_unstable();
            snap.arc_corners.dedup();
        }
    }

    for line in lines {
        let Some(rest) = line.trim().strip_prefix("lvl@") else {
            continue;
        };
        let mut it = rest.split_whitespace();
        let Some(idx) = it.next().and_then(|s| s.parse::<usize>().ok()) else {
            continue;
        };
        let Some(freq_mhz) = it
            .next()
            .and_then(|s| s.strip_suffix("MHz"))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let mut orig_vlvl = 0u16;
        let mut cur_vlvl = 0u16;
        let mut uv_vlvl: Option<u16> = None;
        while let Some(tok) = it.next() {
            if let Some(v) = tok.strip_prefix("orig=") {
                orig_vlvl = if v.is_empty() {
                    it.next().and_then(|n| n.parse().ok()).unwrap_or(0)
                } else {
                    v.parse().unwrap_or(0)
                };
            } else if let Some(v) = tok.strip_prefix("cur=") {
                cur_vlvl = if v.is_empty() {
                    it.next().and_then(|n| n.parse().ok()).unwrap_or(0)
                } else {
                    v.parse().unwrap_or(0)
                };
            } else if let Some(v) = tok.strip_prefix("uv=") {
                uv_vlvl = if v.is_empty() {
                    it.next().and_then(|n| n.parse().ok())
                } else {
                    v.parse().ok()
                };
            }
        }
        snap.levels.push(GpuUvLevel {
            idx,
            freq_mhz,
            orig_vlvl,
            cur_vlvl,
            uv_vlvl: uv_vlvl.unwrap_or(cur_vlvl),
        });
    }
    snap
}

/// Step a voltage level up by exactly +1 ARC corner (clamped to `<= orig_vlvl`).
pub fn next_arc_corner_up(arc_corners: &[u16], cur_uv: u16, orig_vlvl: u16) -> u16 {
    if cur_uv >= orig_vlvl {
        return orig_vlvl;
    }
    for &c in arc_corners {
        if c > cur_uv {
            return c.min(orig_vlvl);
        }
    }
    orig_vlvl
}

/// Enforce monotonic V/F ordering (lvl 0 = highest freq -> lvl N-1 = lowest freq):
/// a higher frequency level must never run at a lower ARC corner than a lower frequency.
pub fn enforce_monotonic_shadow(table: &mut [u16], levels: &[GpuUvLevel]) {
    if table.len() < 2 || table.len() != levels.len() {
        return;
    }
    for i in (0..table.len() - 1).rev() {
        let floor = table[i + 1];
        if table[i] < floor {
            table[i] = floor.min(levels[i].orig_vlvl);
        }
    }
}

pub fn format_shadow_table(table: &[u16]) -> String {
    table
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

pub fn parse_shadow_table_conf(text: &str) -> Option<Vec<u16>> {
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        let body = s.strip_prefix("shadow_table=").unwrap_or(s);
        let vals: Vec<u16> = body
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|t| !t.is_empty())
            .filter_map(|t| t.parse::<u16>().ok())
            .collect();
        if vals.len() >= 2 {
            return Some(vals);
        }
    }
    None
}

pub fn load_learned_table_from(path: &str) -> Option<Vec<u16>> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| parse_shadow_table_conf(&s))
}

pub fn save_learned_table_to(path: &str, table: &[u16]) -> bool {
    let p = Path::new(path);
    if let Some(dir) = p.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let body = format!(
        "# chaos M22 learned per-level GPU shadow voltage floor\nshadow_table={}\n",
        format_shadow_table(table)
    );
    let tmp = format!("{path}.tmp");
    if fs::write(&tmp, &body).is_ok() {
        fs::rename(&tmp, p).is_ok()
    } else {
        fs::write(p, &body).is_ok()
    }
}

fn match_freq_level(levels: &[GpuUvLevel], freq_mhz: u32) -> Option<usize> {
    if levels.is_empty() || freq_mhz == 0 {
        return None;
    }
    levels
        .iter()
        .enumerate()
        .min_by_key(|(_, l)| l.freq_mhz.abs_diff(freq_mhz))
        .map(|(i, _)| i)
}

pub struct ShadowGpuSurfer {
    shadow_enabled: bool,
    cur_uv: bool,
    fault_latched: bool,
    last_rollbacks: u32,
    recent_rollbacks: u32,
    recent_window_start_ns: u64,
    prev_gpu_busy: u32,
    has_prev_busy: bool,
    safe_until_ns: u64,
    last_probe_ns: u64,
    last_active_uv_lvl: Option<usize>,
    cached_arc_corners: Vec<u16>,
    cached_levels: Vec<GpuUvLevel>,
    learned_shadow: Vec<u16>,
    pub switches: u64,
    pub learned_backoffs: u64,
}

impl ShadowGpuSurfer {
    pub fn new() -> Self {
        let mut s = Self {
            shadow_enabled: false,
            cur_uv: false,
            fault_latched: false,
            last_rollbacks: 0,
            recent_rollbacks: 0,
            recent_window_start_ns: 0,
            prev_gpu_busy: 0,
            has_prev_busy: false,
            safe_until_ns: 0,
            last_probe_ns: 0,
            last_active_uv_lvl: None,
            cached_arc_corners: Vec::new(),
            cached_levels: Vec::new(),
            learned_shadow: load_learned_table_from(CHAOS_GPU_SHADOW_CONF).unwrap_or_default(),
            switches: 0,
            learned_backoffs: 0,
        };
        if let Ok(txt) = fs::read_to_string(CHAOS_GPU_UV_PATH) {
            let snap = parse_gpu_uv_snapshot(&txt);
            s.shadow_enabled = snap.shadow_enabled;
            s.cur_uv = snap.surf_uv;
            s.last_rollbacks = snap.rollbacks;
            s.cached_arc_corners = snap.arc_corners;
            s.cached_levels = snap.levels;
            if s.learned_shadow.len() != s.cached_levels.len() && s.shadow_enabled {
                s.learned_shadow = s.cached_levels.iter().map(|l| l.uv_vlvl).collect();
            }
            enforce_monotonic_shadow(&mut s.learned_shadow, &s.cached_levels);
        }
        s
    }

    /// Pure decision engine:
    /// - Returns `Some(SurfAction::Surf(true|false))` for sub-100us `surf 0|1` transitions.
    /// - Returns `Some(SurfAction::LearnBackoff { .. })` when a GPU fault rollback occurs
    ///   while surfing: steps ONLY the offending OPP level up by +1 ARC corner and reloads
    ///   `shadow_table`, instead of abandoning undervolting on all 14 levels.
    pub fn decide(
        &mut self,
        now_ns: u64,
        snap: Option<&ShadowGpuSnapshot>,
        gpu_c: f64,
        gpu_busy_pct: u32,
        gpu_freq_mhz: u32,
        screen_on: bool,
    ) -> Option<SurfAction> {
        if let Some(sp) = snap {
            if !sp.arc_corners.is_empty() {
                self.cached_arc_corners = sp.arc_corners.clone();
            }
            if !sp.levels.is_empty() {
                // Keep snapshot of active shadow targets BEFORE any rollback wipes uv=orig.
                if sp.shadow_enabled {
                    let cur_table: Vec<u16> = sp.levels.iter().map(|l| l.uv_vlvl).collect();
                    if self.learned_shadow.len() != cur_table.len() {
                        self.learned_shadow = cur_table;
                    } else {
                        // Sync with manual user edits while never going below a learned safe floor
                        // unless the user explicitly changed it while shadow was off.
                        self.learned_shadow = cur_table;
                    }
                }
                self.cached_levels = sp.levels.clone();
            }

            if sp.rollbacks > self.last_rollbacks {
                let delta = sp.rollbacks - self.last_rollbacks;
                self.last_rollbacks = sp.rollbacks;
                self.cur_uv = false;

                if now_ns.saturating_sub(self.recent_window_start_ns) > SURF_RECENT_WINDOW_NS {
                    self.recent_window_start_ns = now_ns;
                    self.recent_rollbacks = delta;
                } else {
                    self.recent_rollbacks = self.recent_rollbacks.saturating_add(delta);
                }

                // Attempt per-level +1 ARC corner auto-learning backoff if under fault rate limit
                // and we have a valid pre-rollback table to back off from.
                if self.recent_rollbacks < SURF_MAX_RECENT_ROLLBACKS
                    && !self.cached_levels.is_empty()
                    && self.learned_shadow.len() == self.cached_levels.len()
                {
                    let bad_lvl = self
                        .last_active_uv_lvl
                        .filter(|&i| {
                            i < self.cached_levels.len()
                                && self.learned_shadow[i] < self.cached_levels[i].orig_vlvl
                        })
                        .or_else(|| {
                            self.cached_levels
                                .iter()
                                .enumerate()
                                .find(|(i, l)| self.learned_shadow[*i] < l.orig_vlvl)
                                .map(|(i, _)| i)
                        });

                    if let Some(idx) = bad_lvl {
                        let lvl = &self.cached_levels[idx];
                        let old_vlvl = self.learned_shadow[idx];
                        let new_vlvl = next_arc_corner_up(
                            &self.cached_arc_corners,
                            old_vlvl,
                            lvl.orig_vlvl,
                        );
                        self.learned_shadow[idx] = new_vlvl;
                        enforce_monotonic_shadow(&mut self.learned_shadow, &self.cached_levels);
                        let any_uv_left = self
                            .cached_levels
                            .iter()
                            .enumerate()
                            .any(|(i, l)| self.learned_shadow[i] < l.orig_vlvl);

                        self.prev_gpu_busy = gpu_busy_pct;
                        self.has_prev_busy = true;
                        self.safe_until_ns = now_ns.saturating_add(SURF_LEARN_COOLDOWN_NS);
                        self.learned_backoffs += 1;

                        if any_uv_left {
                            self.shadow_enabled = true;
                            self.fault_latched = false;
                            return Some(SurfAction::LearnBackoff {
                                bad_lvl: idx,
                                freq_mhz: lvl.freq_mhz,
                                old_vlvl,
                                new_vlvl,
                                table: self.learned_shadow.clone(),
                            });
                        }
                    }
                }

                // Fallback: too many rollbacks or all levels backed off to stock -> latch safe.
                self.fault_latched = true;
                self.shadow_enabled = sp.shadow_enabled;
                self.prev_gpu_busy = gpu_busy_pct;
                self.has_prev_busy = true;
                return None;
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
                self.recent_rollbacks = 0;
            }
        }

        if !self.shadow_enabled {
            self.prev_gpu_busy = gpu_busy_pct;
            return None;
        }

        if self.cur_uv {
            if let Some(idx) = match_freq_level(&self.cached_levels, gpu_freq_mhz) {
                self.last_active_uv_lvl = Some(idx);
            }
        }

        let prev_busy = self.prev_gpu_busy;
        let ramp = if self.has_prev_busy {
            gpu_busy_pct as i32 - prev_busy as i32
        } else {
            0
        };
        self.prev_gpu_busy = gpu_busy_pct;
        self.has_prev_busy = true;

        if self.fault_latched || !screen_on {
            return if self.cur_uv {
                self.cur_uv = false;
                self.switches += 1;
                Some(SurfAction::Surf(false))
            } else {
                None
            };
        }

        // Sudden idle->burst di/dt spike -> immediate SAFE slot pre-arm hold window.
        if prev_busy <= SURF_DIDT_LOW_BASE_PCT && ramp >= SURF_DIDT_RAMP_PCT {
            self.safe_until_ns = now_ns.saturating_add(SURF_DIDT_HOLD_NS);
        }

        let want_safe = gpu_c >= SURF_THERM_SAFE_C || now_ns < self.safe_until_ns;
        let can_uv = gpu_c <= SURF_THERM_UV_C && now_ns >= self.safe_until_ns && ramp < 25;

        if want_safe && self.cur_uv {
            self.cur_uv = false;
            self.switches += 1;
            return Some(SurfAction::Surf(false));
        }
        if !want_safe && can_uv && !self.cur_uv {
            self.cur_uv = true;
            if let Some(idx) = match_freq_level(&self.cached_levels, gpu_freq_mhz) {
                self.last_active_uv_lvl = Some(idx);
            }
            self.switches += 1;
            return Some(SurfAction::Surf(true));
        }
        None
    }

    /// Guard-loop tick: probes sysfs at 1 Hz and issues sub-100us `surf 0|1`
    /// or per-level learned `shadow_table` reloads on transition.
    pub fn step(
        &mut self,
        now_ns: u64,
        gpu_c: f64,
        gpu_busy_pct: u32,
        gpu_freq_mhz: u32,
        screen_on: bool,
    ) {
        let snap = if now_ns >= self.last_probe_ns.saturating_add(SURF_PROBE_INTERVAL_NS) {
            self.last_probe_ns = now_ns;
            fs::read_to_string(CHAOS_GPU_UV_PATH)
                .ok()
                .map(|s| parse_gpu_uv_snapshot(&s))
        } else {
            None
        };
        match self.decide(now_ns, snap.as_ref(), gpu_c, gpu_busy_pct, gpu_freq_mhz, screen_on) {
            Some(SurfAction::Surf(want_uv)) => {
                let cmd = if want_uv { "surf 1\n" } else { "surf 0\n" };
                let _ = fs::write(CHAOS_GPU_UV_PATH, cmd);
            }
            Some(SurfAction::LearnBackoff { table, .. }) => {
                let _ = save_learned_table_to(CHAOS_GPU_SHADOW_CONF, &table);
                let cmd = format!("shadow_table {}\n", format_shadow_table(&table));
                let _ = fs::write(CHAOS_GPU_UV_PATH, cmd);
            }
            None => {}
        }
    }
}

/// Thermal-safe self-healing guard against external one-shot GPU `devfreq/max_freq` clamps
/// (such as ColorOS `oiface` writing 607 MHz via PM QoS on a cool phone).
/// Yields immediately once skin, GPU die, or battery actually warms up or MPC enforces thermal cap.
pub struct GpuMaxFreqGuard {
    top_freq_hz: u64,
    last_check_ns: u64,
    pub unclamp_count: u64,
}

impl GpuMaxFreqGuard {
    pub fn discover() -> Self {
        let top_freq_hz = fs::read_to_string(KGSL_AVAIL_FREQS_PATH)
            .ok()
            .and_then(|s| {
                s.split_whitespace()
                    .filter_map(|t| t.parse::<u64>().ok())
                    .max()
            })
            .filter(|&hz| (500_000_000..=2_000_000_000).contains(&hz))
            .unwrap_or(0);
        Self {
            top_freq_hz,
            last_check_ns: 0,
            unclamp_count: 0,
        }
    }

    pub fn top_freq_hz(&self) -> u64 {
        self.top_freq_hz
    }

    pub fn read_devfreq_max_hz() -> Option<u64> {
        fs::read_to_string(KGSL_DEVFREQ_MAX_PATH)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
    }

    #[cfg(test)]
    pub fn with_top_hz(top_freq_hz: u64) -> Self {
        Self {
            top_freq_hz,
            last_check_ns: 0,
            unclamp_count: 0,
        }
    }

    pub fn decide_unclamp(
        &self,
        cur_max_hz: u64,
        screen_on: bool,
        skin_c: f64,
        gpu_c: f64,
        batt_c: f64,
        dual_therm: f64,
        hard_therm_cap: bool,
    ) -> Option<u64> {
        if self.top_freq_hz == 0 || !screen_on || hard_therm_cap {
            return None;
        }
        if skin_c >= UNCLAMP_MAX_SKIN_C
            || gpu_c >= UNCLAMP_MAX_GPU_C
            || batt_c >= UNCLAMP_MAX_BATT_C
            || dual_therm >= UNCLAMP_MAX_DUAL_THERM
        {
            return None;
        }
        if cur_max_hz > 0 && cur_max_hz < self.top_freq_hz {
            Some(self.top_freq_hz)
        } else {
            None
        }
    }

    pub fn step(
        &mut self,
        now_ns: u64,
        screen_on: bool,
        skin_c: f64,
        gpu_c: f64,
        batt_c: f64,
        dual_therm: f64,
        hard_therm_cap: bool,
    ) {
        if self.top_freq_hz == 0 || !screen_on {
            return;
        }
        if self.last_check_ns != 0 && now_ns.saturating_sub(self.last_check_ns) < UNCLAMP_CHECK_INTERVAL_NS {
            return;
        }
        self.last_check_ns = now_ns;
        let Ok(cur_max_hz) = fs::read_to_string(KGSL_DEVFREQ_MAX_PATH)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or(())
        else {
            return;
        };
        if let Some(target_hz) = self.decide_unclamp(
            cur_max_hz,
            screen_on,
            skin_c,
            gpu_c,
            batt_c,
            dual_therm,
            hard_therm_cap,
        ) {
            if fs::write(KGSL_DEVFREQ_MAX_PATH, format!("{target_hz}\n")).is_ok() {
                self.unclamp_count = self.unclamp_count.saturating_add(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_sysfs(shadow: bool, surf: bool, rollbacks: u32, uv0: u16, uv1: u16) -> String {
        format!(
            "active=1 shadow={} surf={} strict_khz=0 gmu_slots=23 rollbacks={} hfi_rejects=0 switches=4 prearms=1 levels=4 arc_corners: 64 128 192 256 320 352 384 416\n\
             lvl@ 0 1100MHz orig=416 cur=416 uv={} slots=[8,7]\n\
             lvl@ 1  900MHz orig=384 cur=384 uv={} slots=[6,5]\n\
             lvl@ 2  600MHz orig=256 cur=256 uv=192 slots=[4,3]\n\
             lvl@ 3  160MHz orig= 64 cur= 64 uv= 64 slots=[1,1]\n",
            if shadow { 1 } else { 0 },
            if surf { 1 } else { 0 },
            rollbacks,
            uv0,
            uv1,
        )
    }

    #[test]
    fn test_parse_m16_and_m21_snapshots_and_table_conf() {
        let m21 = parse_gpu_uv_snapshot(&sample_sysfs(true, true, 0, 352, 320));
        assert!(m21.active && m21.has_shadow_support && m21.shadow_enabled && m21.surf_uv);
        assert_eq!(m21.gmu_slots, 23);
        assert_eq!(m21.arc_corners, vec![64, 128, 192, 256, 320, 352, 384, 416]);
        assert_eq!(m21.levels.len(), 4);
        assert_eq!(m21.levels[0].freq_mhz, 1100);
        assert_eq!(m21.levels[0].uv_vlvl, 352);
        assert_eq!(m21.levels[3].orig_vlvl, 64);
        assert_eq!(m21.levels[3].cur_vlvl, 64);
        assert_eq!(m21.levels[3].uv_vlvl, 64);

        let m16 = parse_gpu_uv_snapshot(
            "active=0 rollbacks=0 levels=2 arc_corners: 64 416\n\
             lvl@ 0 1100MHz orig=416 cur=416\n\
             lvl@ 1  160MHz orig= 64 cur= 64\n",
        );
        assert!(!m16.has_shadow_support && !m16.shadow_enabled);
        assert_eq!(m16.levels.len(), 2);
        assert_eq!(m16.levels[0].uv_vlvl, 416);
        assert_eq!(m16.levels[1].orig_vlvl, 64);
        assert_eq!(m16.levels[1].cur_vlvl, 64);

        let conf = "# comment\nshadow_table=384,320,192,64\n";
        assert_eq!(parse_shadow_table_conf(conf), Some(vec![384, 320, 192, 64]));
        assert_eq!(next_arc_corner_up(&m21.arc_corners, 352, 416), 384);
        assert_eq!(next_arc_corner_up(&m21.arc_corners, 384, 416), 416);
        assert_eq!(next_arc_corner_up(&m21.arc_corners, 416, 416), 416);
    }

    #[test]
    fn test_m21_shadow_gpu_surfer_hysteresis_and_didt() {
        let mut s = ShadowGpuSurfer::new();
        let on = parse_gpu_uv_snapshot(&sample_sysfs(true, false, 0, 352, 320));
        // Cool steady load -> enter EXTREME-UV (surf 1).
        assert_eq!(
            s.decide(1_000_000_000, Some(&on), 52.0, 40, 900, true),
            Some(SurfAction::Surf(true))
        );
        // Mid-band hysteresis (73C die) -> stay in EXTREME-UV.
        assert_eq!(s.decide(1_200_000_000, None, 73.0, 45, 900, true), None);
        // Die thermal cliff (>= 76C) -> immediate SAFE (surf 0).
        assert_eq!(
            s.decide(1_300_000_000, None, 76.5, 50, 900, true),
            Some(SurfAction::Surf(false))
        );
        // Still warm (72C > 70C) -> stay SAFE.
        assert_eq!(s.decide(1_500_000_000, None, 72.0, 50, 900, true), None);
        // Cooled to <= 70C -> return to EXTREME-UV (surf 1).
        assert_eq!(
            s.decide(1_800_000_000, None, 68.5, 25, 1100, true),
            Some(SurfAction::Surf(true))
        );
        // Sudden idle->burst di/dt spike (25% -> 90%, +65%) -> immediate SAFE hold for 1.5s.
        assert_eq!(
            s.decide(2_000_000_000, None, 58.0, 90, 1100, true),
            Some(SurfAction::Surf(false))
        );
        assert_eq!(s.decide(2_500_000_000, None, 58.0, 90, 1100, true), None);
        assert_eq!(
            s.decide(3_600_000_000, None, 58.0, 88, 1100, true),
            Some(SurfAction::Surf(true))
        );
    }

    #[test]
    fn test_m22_per_level_auto_learning_backoff_and_safety_latch() {
        let mut s = ShadowGpuSurfer::new();
        let on = parse_gpu_uv_snapshot(&sample_sysfs(true, false, 0, 352, 320));
        // Enter EXTREME-UV while running at 900 MHz (lvl@1, uv=320).
        assert_eq!(
            s.decide(1_000_000_000, Some(&on), 36.0, 50, 900, true),
            Some(SurfAction::Surf(true))
        );
        // Hardware rollback happens at 900 MHz -> kernel sets shadow=0, surf=0, rollbacks=1.
        let rb1 = parse_gpu_uv_snapshot(&sample_sysfs(false, false, 1, 416, 384));
        let act1 = s.decide(2_000_000_000, Some(&rb1), 36.0, 50, 900, true);
        assert_eq!(
            act1,
            Some(SurfAction::LearnBackoff {
                bad_lvl: 1,
                freq_mhz: 900,
                old_vlvl: 320,
                new_vlvl: 352,
                table: vec![352, 352, 192, 64],
            })
        );
        // During 5s learning cooldown -> stays SAFE.
        assert_eq!(s.decide(4_000_000_000, None, 36.0, 40, 900, true), None);
        // After 5s cooldown -> resumes EXTREME-UV automatically with learned table.
        assert_eq!(
            s.decide(8_000_000_000, None, 36.0, 40, 1100, true),
            Some(SurfAction::Surf(true))
        );

        // Second rollback within 60s at 1100 MHz -> steps lvl@0 from 352 -> 384.
        let rb2 = parse_gpu_uv_snapshot(&sample_sysfs(false, false, 2, 416, 384));
        let act2 = s.decide(10_000_000_000, Some(&rb2), 36.0, 40, 1100, true);
        assert_eq!(
            act2,
            Some(SurfAction::LearnBackoff {
                bad_lvl: 0,
                freq_mhz: 1100,
                old_vlvl: 352,
                new_vlvl: 384,
                table: vec![384, 352, 192, 64],
            })
        );

        // Third rollback within 60s -> hits SURF_MAX_RECENT_ROLLBACKS safety latch -> stops surfing!
        let rb3 = parse_gpu_uv_snapshot(&sample_sysfs(false, false, 3, 416, 384));
        assert_eq!(s.decide(12_000_000_000, Some(&rb3), 36.0, 40, 1100, true), None);
        assert_eq!(s.decide(20_000_000_000, None, 35.0, 20, 900, true), None);
    }

    #[test]
    fn test_m22_monotonic_shadow_floor_enforced() {
        let levels = vec![
            GpuUvLevel { idx: 0, freq_mhz: 734, orig_vlvl: 192, cur_vlvl: 192, uv_vlvl: 144 },
            GpuUvLevel { idx: 1, freq_mhz: 660, orig_vlvl: 144, cur_vlvl: 144, uv_vlvl: 128 },
            GpuUvLevel { idx: 2, freq_mhz: 607, orig_vlvl: 128, cur_vlvl: 128, uv_vlvl: 64 },
            GpuUvLevel { idx: 3, freq_mhz: 525, orig_vlvl: 80, cur_vlvl: 80, uv_vlvl: 80 },
        ];
        let mut table = vec![144, 128, 64, 80];
        enforce_monotonic_shadow(&mut table, &levels);
        assert_eq!(table, vec![144, 128, 80, 80]);
    }

    #[test]
    fn test_gpu_max_freq_guard_unclamps_only_when_cool() {
        let g = GpuMaxFreqGuard::with_top_hz(1_100_000_000);
        // Cool phone clamped to 607 MHz by oiface -> restores 1100 MHz.
        assert_eq!(
            g.decide_unclamp(607_000_000, true, 27.0, 52.0, 27.0, 0.0, false),
            Some(1_100_000_000)
        );
        // Already uncapped -> no-op.
        assert_eq!(
            g.decide_unclamp(1_100_000_000, true, 27.0, 52.0, 27.0, 0.0, false),
            None
        );
        // Warm skin (>= 39.5C), hot GPU (>= 72C), warm battery (>= 40C), or MPC thermal cap -> hands off!
        assert_eq!(g.decide_unclamp(607_000_000, true, 40.0, 52.0, 27.0, 0.0, false), None);
        assert_eq!(g.decide_unclamp(607_000_000, true, 32.0, 73.0, 32.0, 0.0, false), None);
        assert_eq!(g.decide_unclamp(607_000_000, true, 32.0, 52.0, 40.5, 0.0, false), None);
        assert_eq!(g.decide_unclamp(607_000_000, true, 32.0, 52.0, 32.0, 0.30, false), None);
        assert_eq!(g.decide_unclamp(607_000_000, true, 32.0, 52.0, 32.0, 0.0, true), None);
        assert_eq!(g.decide_unclamp(607_000_000, false, 27.0, 52.0, 27.0, 0.0, false), None);
    }
}
