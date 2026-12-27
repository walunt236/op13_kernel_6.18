//! M12: Frame-time closed-loop hygiene filter, bottleneck attribution & AIMD Pareto engine.
//!
//! Transforms raw hardware KGSL EOF frame timestamps into clean, interference-free control
//! signals for `MpcController` across CPU, GPU, DDR, and LLCC.

use std::collections::VecDeque;

use crate::abi::{ChaosFrameSample, ChaosMpcLut};

pub const CHAOS_M12_PAUSE_FILE: &str = "/data/adb/chaos/m12.pause";

const WINDOW_HORIZON_NS: u64 = 650_000_000;
const DOM_HORIZON_NS: u64 = 400_000_000;
const EVAL_HORIZON_NS: u64 = 350_000_000;
const WINDOW_CAP: usize = 192;
const WARMUP_NEW_APP_TICKS: u16 = 12; // 1.2s app-switch / shader-compile warmup guard
const WARMUP_RESUME_TICKS: u16 = 2;   // 0.2s settle when same app resumes after static pause
const PARETO_CLEAN_STREAK: u16 = 5;   // 500ms sustained zero-jank before power descent
const MIN_EVAL_FRAMES: usize = 4;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Bottleneck {
    #[default]
    None = 0,
    Gpu = 1,
    Mem = 2,
    Cpu = 3,
}

impl Bottleneck {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Gpu,
            2 => Self::Mem,
            3 => Self::Cpu,
            _ => Self::None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Gpu => "gpu",
            Self::Mem => "mem",
            Self::Cpu => "cpu",
        }
    }
}

pub const M12_S_ACTIVE: u16 = 1 << 0;
pub const M12_S_COMP: u16 = 1 << 1;
pub const M12_S_ENABLED: u16 = 1 << 2;
pub const M12_S_WARMUP: u16 = 1 << 3;
pub const M12_S_OBS_OK: u16 = 1 << 4;
pub const M12_S_SDE_SRC: u16 = 1 << 5;

/// Decoded observability summary packed inside `ChaosMpcLut::reserved[0..2]`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FramePackedSummary {
    pub target_fps: u16,
    pub actual_fps_x10: u16,
    pub dt_p95_us: u32,
    pub gpu_e2e_p95_us: u32,
    pub jank_pm: u16,
    pub pareto_trim_pct: u8,
    pub bottleneck: Bottleneck,
    pub dom_tgid: u32,
    pub state_flags: u16,
    pub hygiene_rej_u16: u16,
}

impl FramePackedSummary {
    pub fn pack(self) -> [u64; 3] {
        let w0 = (self.target_fps as u64)
            | ((self.actual_fps_x10 as u64) << 16)
            | ((self.dt_p95_us as u64) << 32);
        let w1 = (self.gpu_e2e_p95_us as u64)
            | ((self.jank_pm as u64) << 32)
            | ((self.pareto_trim_pct as u64) << 48)
            | ((self.bottleneck as u8 as u64) << 56);
        let w2 = (self.dom_tgid as u64)
            | ((self.state_flags as u64) << 32)
            | ((self.hygiene_rej_u16 as u64) << 48);
        [w0, w1, w2]
    }

    pub fn unpack(r: [u64; 3]) -> Self {
        Self {
            target_fps: (r[0] & 0xffff) as u16,
            actual_fps_x10: ((r[0] >> 16) & 0xffff) as u16,
            dt_p95_us: (r[0] >> 32) as u32,
            gpu_e2e_p95_us: (r[1] & 0xffff_ffff) as u32,
            jank_pm: ((r[1] >> 32) & 0xffff) as u16,
            pareto_trim_pct: ((r[1] >> 48) & 0xff) as u8,
            bottleneck: Bottleneck::from_u8(((r[1] >> 56) & 0xff) as u8),
            dom_tgid: (r[2] & 0xffff_ffff) as u32,
            state_flags: ((r[2] >> 32) & 0xffff) as u16,
            hygiene_rej_u16: ((r[2] >> 48) & 0xffff) as u16,
        }
    }

    pub fn from_lut(lut: &ChaosMpcLut) -> Self {
        Self::unpack(lut.reserved)
    }
}

/// Output of one 100ms M12 closed-loop tick consumed by `MpcController::step()`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameControlOut {
    pub active: bool,
    pub actuate: bool,
    pub bottleneck: Bottleneck,
    pub jank_severity: f64,
    pub pareto_trim: f64,
    pub gpu_budget_ratio: f64,
    pub packed: [u64; 3],
}

#[derive(Clone, Copy, Debug)]
struct CleanSample {
    done_ns: u64,
    dt_us: u32,
    gpu_e2e_us: u32,
    tgid: u32,
    is_comp: bool,
    is_sde: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HygieneCounters {
    pub rej_screen_off: u64,
    pub rej_bg_ctx: u64,
    pub rej_ctx_warmup: u64,
    pub rej_low_cadence: u64,
}

impl HygieneCounters {
    pub fn total_u16(&self) -> u16 {
        let s = self
            .rej_screen_off
            .saturating_add(self.rej_bg_ctx)
            .saturating_add(self.rej_ctx_warmup)
            .saturating_add(self.rej_low_cadence);
        s.min(u16::MAX as u64) as u16
    }
}

pub struct FrameInput<'a> {
    pub now_ns: u64,
    pub screen_on: bool,
    pub resumed_from_suspend: bool,
    pub bl_settle_ticks: u32,
    pub vsync_hz: u32,
    pub gpu_busy_pct: u32,
    pub c0_busy_cores: f64,
    pub c1_busy_cores: f64,
    pub mem_stall_frac: f64,
    pub avg_l2_mpki: u32,
    pub d_sde_underruns: u64,
    pub obs_attached: bool,
    pub m12_enabled: bool,
    pub touch_active: bool,
    pub samples: &'a [ChaosFrameSample],
}

pub struct FrameClosedLoop {
    win: VecDeque<CleanSample>,
    dom_tgid: u32,
    dom_is_comp: bool,
    dom_is_sde: bool,
    last_active_tgid: u32,
    last_active_comp: bool,
    last_active_sde: bool,
    warmup_ticks: u16,
    target_fps: u16,
    upsnap_streak: u8,
    downsnap_streak: u8,
    clean_streak: u16,
    pub pareto_trim: f64,
    pub hygiene: HygieneCounters,
}

impl Default for FrameClosedLoop {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameClosedLoop {
    pub fn new() -> Self {
        Self {
            win: VecDeque::with_capacity(WINDOW_CAP),
            dom_tgid: 0,
            dom_is_comp: false,
            dom_is_sde: false,
            last_active_tgid: 0,
            last_active_comp: false,
            last_active_sde: false,
            warmup_ticks: 0,
            target_fps: 0,
            upsnap_streak: 0,
            downsnap_streak: 0,
            clean_streak: 0,
            pareto_trim: 0.0,
            hygiene: HygieneCounters::default(),
        }
    }

    pub fn reset_transient(&mut self) {
        self.win.clear();
        self.dom_tgid = 0;
        self.dom_is_comp = false;
        self.dom_is_sde = false;
        self.warmup_ticks = 0;
        self.target_fps = 0;
        self.upsnap_streak = 0;
        self.downsnap_streak = 0;
        self.clean_streak = 0;
        self.pareto_trim = 0.0;
    }

    pub fn step(&mut self, inp: &FrameInput<'_>) -> FrameControlOut {
        let base_flags = (if inp.m12_enabled { M12_S_ENABLED } else { 0 })
            | (if inp.obs_attached { M12_S_OBS_OK } else { 0 });

        // Layer 2: Display / suspend / OLED backlight-step gate.
        if !inp.screen_on || inp.resumed_from_suspend || inp.bl_settle_ticks > 0 {
            if !inp.samples.is_empty() {
                self.hygiene.rej_screen_off = self
                    .hygiene
                    .rej_screen_off
                    .saturating_add(inp.samples.len() as u64);
            }
            self.reset_transient();
            let packed = FramePackedSummary {
                state_flags: base_flags,
                hygiene_rej_u16: self.hygiene.total_u16(),
                ..Default::default()
            }
            .pack();
            return FrameControlOut { packed, ..Default::default() };
        }

        // Ingest BPF-pre-filtered samples (Layer 1 already dropped non-EOF/MARKER/SYNC/dups/gaps).
        for s in inp.samples {
            if !s.valid_dt() || s.dt_us < 3_500 || s.dt_us > 100_000 {
                continue;
            }
            if self.win.len() >= WINDOW_CAP {
                self.win.pop_front();
            }
            self.win.push_back(CleanSample {
                done_ns: s.done_ns,
                dt_us: s.dt_us,
                gpu_e2e_us: if s.is_sde_crtc() { 0 } else { s.gpu_e2e_us.clamp(50, 100_000) },
                tgid: s.tgid(),
                is_comp: s.is_comp(),
                is_sde: s.is_sde_crtc(),
            });
        }

        let cutoff_win = inp.now_ns.saturating_sub(WINDOW_HORIZON_NS);
        while let Some(front) = self.win.front() {
            if front.done_ns < cutoff_win {
                self.win.pop_front();
            } else {
                break;
            }
        }

        // Layer 3: Dominant foreground source selection (zero double-counting!):
        //   Priority 1: App/Game KGSL EOF (OpenGL ES / HWUI -> exact tgid + gpu_e2e)
        //   Priority 2: SDE CRTC display commit (universal Vulkan 3D games + HW video)
        //   Priority 3: Compositor KGSL EOF fallback
        let cutoff_dom = inp.now_ns.saturating_sub(DOM_HORIZON_NS);
        let mut ctx_counts: [(u32, bool, u16); 8] = [(0, false, 0); 8];
        let mut ctx_n = 0usize;
        let mut sde_cnt = 0u16;
        let mut sde_tgids: [(u32, u16); 4] = [(0, 0); 4];
        let mut sde_tn = 0usize;
        let mut total_dom_win = 0u16;
        for s in self.win.iter().filter(|x| x.done_ns >= cutoff_dom) {
            if s.is_sde {
                sde_cnt = sde_cnt.saturating_add(1);
                if s.tgid != 0 {
                    let mut hit = false;
                    for e in sde_tgids.iter_mut().take(sde_tn) {
                        if e.0 == s.tgid {
                            e.1 = e.1.saturating_add(1);
                            hit = true;
                            break;
                        }
                    }
                    if !hit && sde_tn < sde_tgids.len() {
                        sde_tgids[sde_tn] = (s.tgid, 1);
                        sde_tn += 1;
                    }
                }
                continue;
            }
            total_dom_win = total_dom_win.saturating_add(1);
            let mut found = false;
            for entry in ctx_counts.iter_mut().take(ctx_n) {
                if entry.0 == s.tgid && entry.1 == s.is_comp {
                    entry.2 = entry.2.saturating_add(1);
                    found = true;
                    break;
                }
            }
            if !found && ctx_n < ctx_counts.len() {
                ctx_counts[ctx_n] = (s.tgid, s.is_comp, 1);
                ctx_n += 1;
            }
        }

        let mut best_app: Option<(u32, u16)> = None;
        let mut best_comp: Option<(u32, u16)> = None;
        for &(tgid, is_comp, cnt) in ctx_counts.iter().take(ctx_n) {
            if !is_comp {
                if best_app.map_or(true, |b| cnt > b.1) {
                    best_app = Some((tgid, cnt));
                }
            } else if best_comp.map_or(true, |b| cnt > b.1) {
                best_comp = Some((tgid, cnt));
            }
        }

        let mut sde_mode_tgid = 0u32;
        let mut sde_mode_cnt = 0u16;
        for &(tgid, cnt) in sde_tgids.iter().take(sde_tn) {
            if cnt > sde_mode_cnt {
                sde_mode_cnt = cnt;
                sde_mode_tgid = tgid;
            }
        }
        // Tuple: (tgid, is_comp, is_sde, chosen_cnt)
        let chosen = if let Some((tgid, cnt)) = best_app.filter(|&(_, c)| c >= 2) {
            Some((tgid, false, false, cnt))
        } else if sde_cnt >= 4 {
            Some((sde_mode_tgid, false, true, sde_cnt))
        } else {
            best_comp
                .filter(|&(_, c)| c >= 4)
                .map(|(t, c)| (t, true, false, c))
        };

        let Some((chosen_tgid, chosen_comp, chosen_sde, chosen_cnt)) = chosen else {
            if total_dom_win > 0 || sde_cnt > 0 {
                self.hygiene.rej_low_cadence = self.hygiene.rej_low_cadence.saturating_add(1);
            }
            self.clean_streak = 0;
            self.pareto_trim = 0.0;
            self.dom_tgid = 0;
            self.dom_is_sde = false;
            self.target_fps = 0;
            self.warmup_ticks = 0;
            let packed = FramePackedSummary {
                state_flags: base_flags,
                hygiene_rej_u16: self.hygiene.total_u16(),
                ..Default::default()
            }
            .pack();
            return FrameControlOut { packed, ..Default::default() };
        };

        if !chosen_sde && total_dom_win > chosen_cnt {
            self.hygiene.rej_bg_ctx = self
                .hygiene
                .rej_bg_ctx
                .saturating_add((total_dom_win - chosen_cnt) as u64);
        }

        // Layer 4: Context-switch / app-launch warmup guard.
        // Brand-new foreground app -> 1.2s shader-compile warmup; same app resuming after static
        // screen pause -> 0.2s settle so short UI scroll gestures aren't swallowed.
        if chosen_tgid != self.dom_tgid
            || chosen_comp != self.dom_is_comp
            || chosen_sde != self.dom_is_sde
        {
            let same_app_resume = chosen_tgid == self.last_active_tgid
                && chosen_comp == self.last_active_comp
                && chosen_sde == self.last_active_sde;
            self.dom_tgid = chosen_tgid;
            self.dom_is_comp = chosen_comp;
            self.dom_is_sde = chosen_sde;
            self.last_active_tgid = chosen_tgid;
            self.last_active_comp = chosen_comp;
            self.last_active_sde = chosen_sde;
            self.warmup_ticks = if same_app_resume {
                WARMUP_RESUME_TICKS
            } else {
                WARMUP_NEW_APP_TICKS
            };
            if !same_app_resume {
                self.target_fps = 0;
            }
            self.upsnap_streak = 0;
            self.downsnap_streak = 0;
            self.clean_streak = 0;
            self.pareto_trim = 0.0;
        }
        let in_warmup = if self.warmup_ticks > 0 {
            self.warmup_ticks -= 1;
            self.hygiene.rej_ctx_warmup = self.hygiene.rej_ctx_warmup.saturating_add(1);
            true
        } else {
            false
        };

        // Layer 5: Minimum cadence gate over trailing 350ms for dominant source.
        let cutoff_eval = inp.now_ns.saturating_sub(EVAL_HORIZON_NS);
        let mut dts = [0u32; WINDOW_CAP];
        let mut gpus = [0u32; WINDOW_CAP];
        let mut n = 0usize;
        for s in self.win.iter() {
            let match_src = if chosen_sde {
                s.is_sde
            } else {
                !s.is_sde && s.tgid == chosen_tgid && s.is_comp == chosen_comp
            };
            if s.done_ns >= cutoff_eval && match_src && n < WINDOW_CAP {
                dts[n] = s.dt_us;
                gpus[n] = s.gpu_e2e_us;
                n += 1;
            }
        }
        if n < MIN_EVAL_FRAMES {
            self.hygiene.rej_low_cadence = self.hygiene.rej_low_cadence.saturating_add(1);
            self.clean_streak = 0;
            self.pareto_trim = 0.0;
            let state_flags = base_flags
                | (if chosen_comp { M12_S_COMP } else { 0 })
                | (if chosen_sde { M12_S_SDE_SRC } else { 0 })
                | (if in_warmup { M12_S_WARMUP } else { 0 });
            let packed = FramePackedSummary {
                target_fps: self.target_fps,
                dom_tgid: chosen_tgid,
                state_flags,
                hygiene_rej_u16: self.hygiene.total_u16(),
                ..Default::default()
            }
            .pack();
            return FrameControlOut {
                packed,
                ..Default::default()
            };
        }

        // Layer 6: Robust quantiles + anti-false-downsnap target FPS tracking.
        let dt_slice = &mut dts[..n];
        let gpu_slice = &mut gpus[..n];
        dt_slice.sort_unstable();
        gpu_slice.sort_unstable();
        let dt_p50_us = dt_slice[n / 2];
        let dt_p95_us = dt_slice[((n * 95) / 100).min(n - 1)];
        let gpu_e2e_p75_us = gpu_slice[((n * 75) / 100).min(n - 1)];
        let gpu_e2e_p95_us = gpu_slice[((n * 95) / 100).min(n - 1)];
        let actual_fps = (1_000_000.0 / (dt_p50_us as f64).max(1_000.0)).clamp(1.0, 240.0);

        // Snap directly from measured median FPS without clamping down on noisy LTPO drm_vblank
        // (live OnePlus 13 ADFR can momentarily report 104Hz while an app retires 120.4fps).
        let _ = inp.vsync_hz;
        let snapped = snap_canonical_fps(actual_fps);
        if self.target_fps == 0 {
            self.target_fps = snapped;
        } else if snapped > self.target_fps {
            self.upsnap_streak = self.upsnap_streak.saturating_add(1);
            self.downsnap_streak = 0;
            if self.upsnap_streak >= 2 {
                self.target_fps = snapped;
                self.upsnap_streak = 0;
                self.clean_streak = 0;
                self.pareto_trim = 0.0;
            }
        } else if snapped < self.target_fps {
            self.upsnap_streak = 0;
            // Anti-false-downsnap: NEVER mistake heavy-load frame drops for an intentional lower cap!
            let resources_relaxed = inp.gpu_busy_pct < 55
                && inp.c0_busy_cores < 2.0
                && inp.c1_busy_cores < 0.5
                && inp.d_sde_underruns == 0;
            if resources_relaxed {
                self.downsnap_streak = self.downsnap_streak.saturating_add(1);
                if self.downsnap_streak >= 5 {
                    self.target_fps = snapped;
                    self.downsnap_streak = 0;
                }
            } else {
                self.downsnap_streak = 0;
            }
        } else {
            self.upsnap_streak = 0;
            self.downsnap_streak = 0;
        }

        let budget_us = 1_000_000.0 / (self.target_fps.max(30) as f64);
        // Silicon-calibrated VSYNC phase jitter guard: 120Hz smooth scrolling naturally exhibits
        // +-1.5..2.5ms retire-phase jitter (dt_p95 ~ 9.1..10.5ms at 120.7fps with 0 dropped frames).
        // Real missed VSYNC frames exceed max(1.35*budget, budget+3.2ms), while sustained slowdowns
        // (e.g. 60fps -> 48fps combat) are caught immediately via fps_deficit (< 92% of target_fps).
        let jank_thresh_f = (budget_us * 1.35).max(budget_us + 3_200.0);
        let jank_thresh = jank_thresh_f as u32;
        let severe_thresh = (budget_us * 1.65).max(budget_us + 5_500.0) as u32;
        let mut jank_n = 0usize;
        let mut severe_n = 0usize;
        for &d in dt_slice.iter() {
            if d > jank_thresh {
                jank_n += 1;
            }
            if d > severe_thresh {
                severe_n += 1;
            }
        }
        let jank_ratio = jank_n as f64 / n as f64;
        let severe_ratio = severe_n as f64 / n as f64;
        // Use P75 GPU e2e for bottleneck attribution so 1 stale outlier 300ms ago cannot
        // mask a live transition to Mem/CPU bottleneck (telemetry still exports P95).
        // For Vulkan/SDE games (gpu_e2e_us == 0), estimate budget ratio conservatively from
        // live GPU busy% so M12 Pareto trim & Race-to-Pace never mistake 0us for infinite margin.
        let gpu_budget_ratio = if chosen_sde || gpu_e2e_p75_us == 0 {
            (inp.gpu_busy_pct as f64 / 100.0).clamp(0.0, 1.0)
        } else {
            (gpu_e2e_p75_us as f64) / budget_us
        };
        let fps_deficit = actual_fps < (self.target_fps.max(30) as f64) * 0.92;
        let clean_p95_ceil = (budget_us * 1.32).max(budget_us + 2_800.0);

        let over_budget = fps_deficit
            || severe_n > 0
            || (dt_p95_us as f64) > jank_thresh_f
            || jank_ratio >= 0.06
            || inp.d_sde_underruns > 0;

        // Layer 6b: Reject low-FPS ambient animations / embedded GIFs / 24fps videos (e.g. social
        // feed at ~20fps with <4ms GPU time & relaxed CPU/GPU) from triggering false BN_CPU boosts.
        let ambient_low_fps = self.target_fps <= 30
            && actual_fps < 26.5
            && gpu_e2e_p75_us < 4_000
            && inp.gpu_busy_pct < 35
            && inp.c0_busy_cores < 1.5
            && inp.c1_busy_cores < 0.35
            && inp.d_sde_underruns == 0;

        let (bottleneck, jank_severity) = if in_warmup || !inp.m12_enabled || ambient_low_fps {
            if ambient_low_fps {
                self.hygiene.rej_low_cadence = self.hygiene.rej_low_cadence.saturating_add(1);
            }
            self.clean_streak = 0;
            self.pareto_trim = 0.0;
            (Bottleneck::None, 0.0)
        } else if over_budget {
            // Instant AIMD reset on any real frame drop, sustained FPS deficit, or hardware underrun.
            self.clean_streak = 0;
            self.pareto_trim = 0.0;
            let fps_err = (1.0 - actual_fps / (self.target_fps.max(30) as f64)).max(0.0);
            let sev = ((dt_p95_us as f64 / budget_us - 1.0).max(0.0)
                + fps_err
                + jank_ratio
                + 0.5 * severe_ratio
                + if inp.d_sde_underruns > 0 { 0.4 } else { 0.0 })
            .clamp(0.05, 1.5);
            // Guard GPU attribution with real gpu_busy >= 55% so Adreno HWSCHED GMU HW-fence
            // wait (~6ms in light 120Hz UI at 15% GPU load) is never misattributed as BN_GPU.
            let bn = if (!chosen_sde && gpu_budget_ratio >= 0.72 && inp.gpu_busy_pct >= 55)
                || inp.gpu_busy_pct >= 84
            {
                Bottleneck::Gpu
            } else if inp.mem_stall_frac >= 0.22 || inp.avg_l2_mpki >= 18 {
                Bottleneck::Mem
            } else {
                Bottleneck::Cpu
            };
            (bn, sev)
        } else {
            let gpu_has_margin = gpu_budget_ratio <= 0.78 || inp.gpu_busy_pct < 50;
            if self.target_fps <= 45 || inp.touch_active {
                // v11.0: Never accumulate Pareto headroom trim on <=45fps social feeds or
                // during active touch gestures (prevents 30fps video/feed scroll starvation).
                self.clean_streak = 0;
                self.pareto_trim = 0.0;
            } else if jank_n == 0
                && inp.d_sde_underruns == 0
                && !fps_deficit
                && (dt_p95_us as f64) <= clean_p95_ceil
                && gpu_has_margin
            {
                self.clean_streak = self.clean_streak.saturating_add(1).min(100);
                if self.clean_streak >= PARETO_CLEAN_STREAK {
                    self.pareto_trim = (self.pareto_trim + 0.06).min(1.0);
                }
            } else {
                self.clean_streak = 0;
                self.pareto_trim = (self.pareto_trim - 0.10).max(0.0);
            }
            (Bottleneck::None, 0.0)
        };

        let actuate = inp.m12_enabled && !in_warmup;
        let eff_bn = if actuate { bottleneck } else { Bottleneck::None };
        let eff_trim = if actuate { self.pareto_trim } else { 0.0 };
        // Stability audit fix: zero jank_pm whenever actuation is gated (warmup / ambient_low_fps / paused)
        // so embedded low-FPS animations never poison ChaosVrsShm with fake jank=100.0%.
        let eff_jank_pm = if in_warmup || !inp.m12_enabled || ambient_low_fps {
            0
        } else {
            (jank_ratio * 1000.0).round().clamp(0.0, 1000.0) as u16
        };

        let state_flags = base_flags
            | M12_S_ACTIVE
            | (if chosen_comp { M12_S_COMP } else { 0 })
            | (if chosen_sde { M12_S_SDE_SRC } else { 0 })
            | (if in_warmup { M12_S_WARMUP } else { 0 });
        let packed = FramePackedSummary {
            target_fps: self.target_fps,
            actual_fps_x10: (actual_fps * 10.0).round().clamp(0.0, 2400.0) as u16,
            dt_p95_us,
            gpu_e2e_p95_us,
            jank_pm: eff_jank_pm,
            pareto_trim_pct: (eff_trim * 100.0).round().clamp(0.0, 100.0) as u8,
            bottleneck: eff_bn,
            dom_tgid: chosen_tgid,
            state_flags,
            hygiene_rej_u16: self.hygiene.total_u16(),
        }
        .pack();

        FrameControlOut {
            active: true,
            actuate,
            bottleneck: eff_bn,
            jank_severity: if actuate { jank_severity } else { 0.0 },
            pareto_trim: eff_trim,
            gpu_budget_ratio,
            packed,
        }
    }
}

fn snap_canonical_fps(fps: f64) -> u16 {
    if fps >= 105.0 {
        120
    } else if fps >= 75.0 {
        90
    } else if fps >= 52.0 {
        60
    } else if fps >= 42.5 {
        45
    } else if fps >= 35.0 {
        40
    } else {
        30
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_sample(seq: u64, done_ns: u64, dt_us: u32, gpu_e2e_us: u32, tgid: u32, is_comp: bool) -> ChaosFrameSample {
        ChaosFrameSample {
            seq,
            done_ns,
            dt_us,
            gpu_e2e_us,
            ctx_id: tgid,
            tgid_flags: (tgid & 0x00ff_ffff) | (u32::from(is_comp) << 24) | (1u32 << 25),
        }
    }

    fn base_inp<'a>(now_ns: u64, samples: &'a [ChaosFrameSample]) -> FrameInput<'a> {
        FrameInput {
            now_ns,
            screen_on: true,
            resumed_from_suspend: false,
            bl_settle_ticks: 0,
            vsync_hz: 120,
            gpu_busy_pct: 50,
            c0_busy_cores: 1.5,
            c1_busy_cores: 0.1,
            mem_stall_frac: 0.08,
            avg_l2_mpki: 4,
            d_sde_underruns: 0,
            obs_attached: true,
            m12_enabled: true,
            touch_active: false,
            samples,
        }
    }

    #[test]
    fn test_m12_hygiene_rejects_gaps_dups_screen_off_and_ctx_warmup() {
        let mut fc = FrameClosedLoop::new();
        let mut now = 10_000_000_000u64;

        // 1. Screen off -> must reject and stay inactive.
        let s = [mk_sample(1, now, 16_667, 5_000, 1001, false)];
        let mut inp = base_inp(now, &s);
        inp.screen_on = false;
        let out = fc.step(&inp);
        assert!(!out.active);
        assert_eq!(fc.hygiene.rej_screen_off, 1);

        // 2. Context launch warmup (12 ticks = 1.2s) -> active telemetry, ZERO actuation!
        for tick in 1..=12 {
            now += 100_000_000;
            // Deliberately inject jank + stray background context during launch warmup
            let batch = [
                mk_sample(tick * 10 + 1, now - 60_000_000, 28_000, 18_000, 2000, false),
                mk_sample(tick * 10 + 2, now - 30_000_000, 28_000, 18_000, 2000, false),
                mk_sample(tick * 10 + 3, now - 10_000_000, 28_000, 18_000, 2000, false),
                mk_sample(tick * 10 + 4, now - 5_000_000, 16_667, 2_000, 9999, true), // stray comp
            ];
            let out = fc.step(&base_inp(now, &batch));
            let f = FramePackedSummary::unpack(out.packed);
            assert_ne!(f.state_flags & M12_S_WARMUP, 0, "tick {tick} must stay in warmup");
            assert!(!out.actuate, "warmup tick {tick} must not actuate");
            assert_eq!(out.bottleneck, Bottleneck::None);
            assert_eq!(out.pareto_trim, 0.0);
        }
        assert_eq!(fc.hygiene.rej_ctx_warmup, 12);
        assert!(fc.hygiene.rej_bg_ctx > 0);

        // 3. Same app resuming after a 1s static pause only takes 2-tick (200ms) settle, not 1.2s!
        now += 1_000_000_000;
        let idle_out = fc.step(&base_inp(now, &[]));
        assert!(!idle_out.active);
        for tick in 1..=3 {
            now += 100_000_000;
            let batch: Vec<_> = (0..6)
                .map(|k| mk_sample(500 + tick * 10 + k, now - (5 - k) * 16_667_000, 16_667, 6_000, 2000, false))
                .collect();
            let out = fc.step(&base_inp(now, &batch));
            let f = FramePackedSummary::unpack(out.packed);
            if tick <= 2 {
                assert_ne!(f.state_flags & M12_S_WARMUP, 0);
            } else {
                assert!(out.actuate, "same-app resume must exit settle by tick 3");
            }
        }
    }

    #[test]
    fn test_m12_anti_false_downsnap_on_combat_drop() {
        let mut fc = FrameClosedLoop::new();
        let mut now = 20_000_000_000u64;

        // Pass 15-tick warmup at clean 60fps (16.67ms).
        for t in 1..=18 {
            now += 100_000_000;
            let batch: Vec<_> = (0..6)
                .map(|k| mk_sample(t * 10 + k, now - (5 - k) * 16_667_000, 16_667, 8_000, 3000, false))
                .collect();
            let _ = fc.step(&base_inp(now, &batch));
        }

        // Heavy combat drops 60fps -> 48fps (20.8ms) at 90% GPU busy: MUST stay locked at 60fps & attribute GPU!
        let mut last = FrameControlOut::default();
        for t in 19..=28 {
            now += 100_000_000;
            let batch: Vec<_> = (0..5)
                .map(|k| mk_sample(t * 10 + k, now - (4 - k) * 20_800_000, 20_800, 15_500, 3000, false))
                .collect();
            let mut inp = base_inp(now, &batch);
            inp.gpu_busy_pct = 90;
            last = fc.step(&inp);
        }
        assert_eq!(FramePackedSummary::unpack(last.packed).target_fps, 60, "combat drop must NOT down-snap target_fps to 45!");
        assert_eq!(last.bottleneck, Bottleneck::Gpu);
        assert_eq!(last.pareto_trim, 0.0);

        // Intentional 30fps cutscene (33.3ms) with relaxed resources (30% GPU, light CPU) -> down-snaps cleanly after 5 ticks!
        for t in 29..=36 {
            now += 100_000_000;
            let batch: Vec<_> = (0..3)
                .map(|k| mk_sample(t * 10 + k, now - (2 - k) * 33_333_000, 33_333, 6_000, 3000, false))
                .collect();
            let mut inp = base_inp(now, &batch);
            inp.gpu_busy_pct = 30;
            inp.c0_busy_cores = 1.0;
            inp.c1_busy_cores = 0.05;
            last = fc.step(&inp);
        }
        assert_eq!(FramePackedSummary::unpack(last.packed).target_fps, 30, "relaxed 30fps cutscene should down-snap to 30fps");
    }

    #[test]
    fn test_m12_aimd_pareto_descent_and_instant_reset() {
        let mut fc = FrameClosedLoop::new();
        let mut now = 30_000_000_000u64;

        // Warmup (15 ticks) + 18 clean 60fps ticks -> pareto_trim ramps cleanly.
        let mut out = FrameControlOut::default();
        for t in 1..=35 {
            now += 100_000_000;
            let batch: Vec<_> = (0..6)
                .map(|k| mk_sample(t * 10 + k, now - (5 - k) * 16_667_000, 16_667, 7_500, 4000, false))
                .collect();
            out = fc.step(&base_inp(now, &batch));
        }
        assert!(out.actuate);
        assert!(out.pareto_trim >= 0.45, "pareto_trim did not descend: {}", out.pareto_trim);

        // Single SDE underrun -> MUST reset pareto_trim to 0.0 on tick 1!
        now += 100_000_000;
        let batch: Vec<_> = (0..6)
            .map(|k| mk_sample(900 + k, now - (5 - k) * 16_667_000, 16_667, 7_500, 4000, false))
            .collect();
        let mut und = base_inp(now, &batch);
        und.d_sde_underruns = 1;
        let reset = fc.step(&und);
        assert_eq!(reset.pareto_trim, 0.0, "SDE underrun must instantly reset pareto_trim");
    }

    #[test]
    fn test_m12_120hz_phase_jitter_does_not_false_jank_but_real_drop_does() {
        let mut fc = FrameClosedLoop::new();
        let mut now = 40_000_000_000u64;

        // Smooth 120Hz scrolling with realistic +-1.7ms retire-phase jitter (6.8ms / 9.8ms alternating,
        // avg = 8.30ms = 120.5fps, zero missed VSYNC): MUST stay clean and engage Pareto trim!
        let mut out = FrameControlOut::default();
        for t in 1..=35 {
            now += 100_000_000;
            let batch: Vec<_> = (0..12)
                .map(|k| {
                    let dt = if k % 2 == 0 { 9_800 } else { 6_800 };
                    mk_sample(t * 20 + k, now - (11 - k) * 8_333_000, dt, 1_800, 5000, false)
                })
                .collect();
            out = fc.step(&base_inp(now, &batch));
        }
        assert_eq!(FramePackedSummary::unpack(out.packed).target_fps, 120);
        assert_eq!(out.bottleneck, Bottleneck::None, "normal 120Hz phase jitter must not false-jank");
        assert!(out.pareto_trim >= 0.45, "smooth 120Hz jitter should still engage Pareto: {}", out.pareto_trim);

        // Single real missed 120Hz VSYNC frame (16.67ms) -> MUST reset Pareto immediately!
        now += 100_000_000;
        let mut drop_batch: Vec<_> = (0..11)
            .map(|k| mk_sample(900 + k, now - (11 - k) * 8_333_000, 8_333, 1_800, 5000, false))
            .collect();
        drop_batch.push(mk_sample(999, now - 1_000_000, 16_667, 1_800, 5000, false));
        let drop_out = fc.step(&base_inp(now, &drop_batch));
        assert_eq!(drop_out.pareto_trim, 0.0, "real 16.67ms 120Hz VSYNC miss must reset Pareto");
        assert_ne!(drop_out.bottleneck, Bottleneck::None);
    }

    #[test]
    fn test_m12_ltpo_vsync_jitter_never_clamps_120fps_to_90() {
        let mut fc = FrameClosedLoop::new();
        let mut now = 50_000_000_000u64;
        let mut out = FrameControlOut::default();
        for t in 1..=16 {
            now += 100_000_000;
            let batch: Vec<_> = (0..12)
                .map(|k| mk_sample(t * 20 + k, now - (11 - k) * 8_300_000, 8_300, 4_500, 6000, false))
                .collect();
            let mut inp = base_inp(now, &batch);
            inp.vsync_hz = 104; // Noisy LTPO vblank reading while app is actually at 120.5fps!
            out = fc.step(&inp);
        }
        assert_eq!(
            FramePackedSummary::unpack(out.packed).target_fps,
            120,
            "noisy 104Hz LTPO vblank must never clamp 120.5fps app down to 90fps"
        );
    }

    #[test]
    fn test_m12_vulkan_sde_crtc_fallback_and_no_double_count() {
        let mut fc = FrameClosedLoop::new();
        let mut now = 60_000_000_000u64;

        // Pure Vulkan UE4 game: ZERO KGSL EOF samples, only SDE CRTC 60fps commits (bit 26 set).
        let mut out = FrameControlOut::default();
        for t in 1..=25 {
            now += 100_000_000;
            let batch: Vec<_> = (0..6)
                .map(|k| ChaosFrameSample {
                    seq: t * 10 + k,
                    done_ns: now - (5 - k) * 16_667_000,
                    dt_us: 16_667,
                    gpu_e2e_us: 0,
                    ctx_id: 0xffff_00d4,
                    tgid_flags: 22354u32 | (1u32 << 25) | (1u32 << 26),
                })
                .collect();
            out = fc.step(&base_inp(now, &batch));
        }
        let f = FramePackedSummary::unpack(out.packed);
        assert_ne!(f.state_flags & M12_S_SDE_SRC, 0, "must activate SDE CRTC universal path");
        assert_eq!(f.target_fps, 60);
        assert_eq!(f.dom_tgid, 22354);
        assert!(out.pareto_trim >= 0.30, "Vulkan 60fps via SDE must engage Pareto: {}", out.pareto_trim);
    }

    #[test]
    fn test_m12_ambient_low_fps_gif_never_false_cpu_boost() {
        let mut fc = FrameClosedLoop::new();
        let mut now = 70_000_000_000u64;
        let mut out = FrameControlOut::default();

        // Embedded 20fps GIF/video inside Twitter: dt=50ms, gpu_e2e=1.5ms, relaxed CPU/GPU.
        for t in 1..=20 {
            now += 100_000_000;
            let batch = [
                mk_sample(t * 2, now - 50_000_000, 50_000, 1_500, 23593, false),
                mk_sample(t * 2 + 1, now, 50_000, 1_500, 23593, false),
            ];
            let mut inp = base_inp(now, &batch);
            inp.gpu_busy_pct = 5;
            inp.c0_busy_cores = 0.4;
            inp.c1_busy_cores = 0.05;
            out = fc.step(&inp);
        }
        assert_eq!(out.bottleneck, Bottleneck::None, "20fps ambient GIF must not false-trigger BN_CPU");
        assert_eq!(out.pareto_trim, 0.0);
        assert_eq!(
            FramePackedSummary::unpack(out.packed).jank_pm,
            0,
            "ambient low-FPS GIF must export jank_pm=0 (never poison VRS shm with 100.0%)"
        );

        // If CPU is genuinely loaded under a 30fps->20fps drop, BN_CPU must still engage!
        now += 100_000_000;
        let batch = [
            mk_sample(990, now - 50_000_000, 50_000, 1_500, 23593, false),
            mk_sample(991, now, 50_000, 1_500, 23593, false),
        ];
        let mut busy_inp = base_inp(now, &batch);
        busy_inp.gpu_busy_pct = 15;
        busy_inp.c0_busy_cores = 2.4;
        busy_inp.c1_busy_cores = 0.6;
        let busy_out = fc.step(&busy_inp);
        assert_eq!(busy_out.bottleneck, Bottleneck::Cpu, "real CPU-loaded 20fps drop must still boost");
    }

    #[test]
    fn test_v11_30fps_feed_and_touch_never_accumulate_pareto_trim() {
        let mut fc = FrameClosedLoop::new();
        let mut now = 80_000_000_000u64;
        let mut out = FrameControlOut::default();

        // 30fps social feed video (e.g. Twitter/X): must NOT accumulate pareto_trim!
        for t in 1..=35 {
            now += 100_000_000;
            let batch: Vec<_> = (0..3)
                .map(|k| mk_sample(t * 10 + k, now - (2 - k) * 33_333_000, 33_333, 3_500, 24001, false))
                .collect();
            out = fc.step(&base_inp(now, &batch));
        }
        assert_eq!(FramePackedSummary::unpack(out.packed).target_fps, 30);
        assert_eq!(out.pareto_trim, 0.0, "30fps feed must never accumulate Pareto trim");

        // 120Hz scrolling with touch_active=true: must instantly clear & stay at pareto_trim=0.
        let mut fc2 = FrameClosedLoop::new();
        let mut now2 = 90_000_000_000u64;
        for t in 1..=35 {
            now2 += 100_000_000;
            let batch: Vec<_> = (0..12)
                .map(|k| mk_sample(t * 20 + k, now2 - (11 - k) * 8_333_000, 8_333, 1_800, 24002, false))
                .collect();
            let mut inp = base_inp(now2, &batch);
            inp.touch_active = t >= 32;
            out = fc2.step(&inp);
        }
        assert_eq!(out.pareto_trim, 0.0, "active touch must clear Pareto trim");
    }

    #[test]
    fn test_vulkan_sde_high_gpu_busy_never_fakes_zero_budget_or_pareto_trims() {
        let mut fc = FrameClosedLoop::new();
        let mut now = 100_000_000_000u64;
        let mut out = FrameControlOut::default();

        // Vulkan 60fps game (SDE CRTC retire samples -> gpu_e2e_us=0) running at 92% GPU busy:
        // gpu_budget_ratio must reflect live gpu_busy_pct (~0.92), NOT 0.0, and pareto_trim must stay 0!
        for t in 1..=35 {
            now += 100_000_000;
            let batch: Vec<_> = (0..6)
                .map(|k| ChaosFrameSample {
                    seq: t * 10 + k,
                    done_ns: now - (5 - k) * 16_667_000,
                    dt_us: 16_667,
                    gpu_e2e_us: 0,
                    ctx_id: 0,
                    tgid_flags: 22367u32 | (1u32 << 25) | (1u32 << 26), // valid_dt | SDE CRTC bit
                })
                .collect();
            let mut inp = base_inp(now, &batch);
            inp.gpu_busy_pct = 92;
            out = fc.step(&inp);
        }
        assert!(
            out.gpu_budget_ratio >= 0.90,
            "Vulkan SDE at 92% GPU must not fake 0.0 budget ratio: got {}",
            out.gpu_budget_ratio
        );
        assert_eq!(
            out.pareto_trim, 0.0,
            "Vulkan SDE at 92% GPU must never accumulate Pareto trim: got {}",
            out.pareto_trim
        );
    }
}
