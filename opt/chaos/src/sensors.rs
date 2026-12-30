//! Low-overhead hardware sensor & BPF telemetry reader for chaos v11.0 MPC control plane.

use std::ffi::{c_void, CString};
use std::fs::{self, File};
use std::io::Read;
use std::mem::size_of;
use std::path::Path;

/// Zero-allocation head reader for small procfs/sysfs files (avoids reading 30KB+ tails).
fn read_head<'a, const N: usize>(path: &str, buf: &'a mut [u8; N]) -> Option<&'a str> {
    let mut f = File::open(path).ok()?;
    let n = f.read(buf).ok()?;
    std::str::from_utf8(&buf[..n]).ok()
}

use crate::abi::{
    chaos_ffi_frame_detach, chaos_ffi_frame_open_attach, chaos_ffi_frame_read_hdr,
    chaos_ffi_frame_read_slot, chaos_ffi_map_lookup, chaos_ffi_map_lookup_compat,
    chaos_ffi_map_update, chaos_ffi_obj_get, chaos_ffi_stats_sum_compat, close, ChaosCpuSnap,
    ChaosFrameHdr, ChaosFrameSample, ChaosGpuState, ChaosMpcLut, ChaosPmuState, ChaosTouchState,
    ChaosVsyncState, CHAOS_FRAME_RING_SIZE, CHAOS_NR_CPUS, CHAOS_PIN_CPU_SNAP, CHAOS_PIN_FRAME_HDR,
    CHAOS_PIN_GPU, CHAOS_PIN_MPC_LUT, CHAOS_PIN_PMU, CHAOS_PIN_STATS, CHAOS_PIN_TOUCH,
    CHAOS_PIN_VSYNC, STAT_C1_PROMOTE, STAT_DVFS_SET, STAT_LAT_GE8M, STAT_LAT_LT200, STAT_LAT_LT2M,
    STAT_LAT_LT50, STAT_LAT_LT500, STAT_LAT_LT8M, STAT_MPC_FALLBACK, STAT_MPC_LUT_HIT, STAT_NR,
    STAT_TIER0,
};
use crate::frame::CHAOS_M12_PAUSE_FILE;

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

const CLOCK_MONOTONIC: i32 = 1;
const CLOCK_BOOTTIME: i32 = 7;

extern "C" {
    fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
}

/// Exact CLOCK_MONOTONIC nanoseconds matching kernel `bpf_ktime_get_ns()`.
pub fn monotonic_ns() -> u64 {
    let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
    if unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) } == 0 && ts.tv_sec >= 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec.max(0) as u64)
    } else {
        0
    }
}

/// CLOCK_BOOTTIME nanoseconds (advances during S3 suspend) for suspend-gap detection.
pub fn boottime_ns() -> u64 {
    let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
    if unsafe { clock_gettime(CLOCK_BOOTTIME, &mut ts) } == 0 && ts.tv_sec >= 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec.max(0) as u64)
    } else {
        monotonic_ns()
    }
}

pub fn bpf_open_pinned(path: &str) -> i32 {
    let Ok(c) = CString::new(path) else {
        return -1;
    };
    unsafe { chaos_ffi_obj_get(c.as_ptr() as *const u8) }
}

pub fn read_mpc_lut_pinned() -> Option<ChaosMpcLut> {
    let fd = bpf_open_pinned(CHAOS_PIN_MPC_LUT);
    if fd < 0 {
        return None;
    }
    let zero = 0u32;
    let mut lut = ChaosMpcLut::default();
    let rc = unsafe {
        chaos_ffi_map_lookup(
            fd,
            &zero as *const u32 as *const c_void,
            &mut lut as *mut ChaosMpcLut as *mut c_void,
        )
    };
    unsafe { close(fd) };
    if rc == 0 { Some(lut) } else { None }
}

pub fn write_mpc_lut_pinned(lut: &ChaosMpcLut) -> bool {
    let fd = bpf_open_pinned(CHAOS_PIN_MPC_LUT);
    if fd < 0 {
        return false;
    }
    let zero = 0u32;
    let rc = unsafe {
        chaos_ffi_map_update(
            fd,
            &zero as *const u32 as *const c_void,
            lut as *const ChaosMpcLut as *const c_void,
        )
    };
    unsafe { close(fd) };
    rc == 0
}

pub fn read_stats_totals_pinned() -> Option<[u64; STAT_NR]> {
    let fd = bpf_open_pinned(CHAOS_PIN_STATS);
    if fd < 0 {
        return None;
    }
    let mut sums = [0u64; STAT_NR];
    let rc = unsafe { chaos_ffi_stats_sum_compat(fd, sums.as_mut_ptr(), STAT_NR as u32) };
    unsafe { close(fd) };
    if rc == 0 { Some(sums) } else { None }
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct ThermalReading {
    pub c0_max_c: f64,
    pub c1_max_c: f64,
    pub gpu_c: f64,
    pub skin_c: f64,
    pub batt_c: f64,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct PowerReading {
    pub discharging: bool,
    pub meas_power_mw: f64,
    pub cell_mult: f64,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct TickTelemetry {
    pub now_ns: u64,
    pub dt_s: f64,
    pub c0_tis_delta: Vec<(u32, u64)>,
    pub c1_tis_delta: Vec<(u32, u64)>,
    pub cpu_busy_frac: [f64; CHAOS_NR_CPUS],
    pub cpu_util: [u32; CHAOS_NR_CPUS],
    pub c0_busy_cores: f64,
    pub c1_busy_cores: f64,
    pub c0_avg_util: f64,
    pub c1_avg_util: f64,
    pub ipc: f64,
    pub mem_stall_frac: f64,
    pub avg_l2_mpki: u32,
    pub gpu_freq_mhz: u32,
    pub gpu_busy_pct: u32,
    pub gpu_waiters: u32,
    pub vsync_hz: u32,
    pub d_vsync_pulses: u64,
    pub d_vsync_rescues: u64,
    pub d_t0: u64,
    pub d_lat_lt50: u64,
    pub d_lat_lt200: u64,
    pub d_lat_lt500: u64,
    pub d_lat_lt2m: u64,
    pub d_lat_lt8m: u64,
    pub d_lat_ge8m: u64,
    pub d_c1_promote: u64,
    pub d_dvfs_set: u64,
    pub d_mpc_hit: u64,
    pub d_mpc_fb: u64,
    pub screen_on: bool,
    pub brightness_norm: f64,
    pub resumed_from_suspend: bool,
    pub therm_updated: bool,
    pub therm: ThermalReading,
    pub power: PowerReading,
    pub frame_obs_attached: bool,
    pub m12_enabled: bool,
    pub d_sde_underruns: u64,
    pub touch_active: bool,
    pub d_touch_pulses: u64,
    pub frame_samples: Vec<ChaosFrameSample>,
    pub amu_active: bool,
    pub amu_memwall_cpus: u8,
    pub amu_compute_cpus: u8,
}

/// Parse `memwall_cpus=0x..` and `compute_cpus=0x..` from `/proc/chaos_amu` header.
pub fn read_chaos_amu_counts() -> Option<(u8, u8)> {
    let mut buf = [0u8; 320];
    let txt = read_head("/proc/chaos_amu", &mut buf)?;
    let hdr = txt.lines().next()?;
    if !hdr.contains("amu_ready=1") || !hdr.contains("enable=1") {
        return None;
    }
    let mut mw_mask = 0u32;
    let mut cmp_mask = 0u32;
    for tok in hdr.split_whitespace() {
        if let Some(v) = tok.strip_prefix("memwall_cpus=") {
            mw_mask = u32::from_str_radix(v.trim_start_matches("0x"), 16).unwrap_or(0);
        } else if let Some(v) = tok.strip_prefix("compute_cpus=") {
            cmp_mask = u32::from_str_radix(v.trim_start_matches("0x"), 16).unwrap_or(0);
        }
    }
    Some((mw_mask.count_ones() as u8, cmp_mask.count_ones() as u8))
}

struct ThermalPaths {
    c0: Vec<String>,
    c1: Vec<String>,
    gpu: Vec<String>,
    skin: Vec<String>,
    batt: Option<String>,
}

impl ThermalPaths {
    fn discover() -> Self {
        let mut p = Self {
            c0: Vec::new(),
            c1: Vec::new(),
            gpu: Vec::new(),
            skin: Vec::new(),
            batt: None,
        };
        let Ok(entries) = fs::read_dir("/sys/class/thermal") else {
            return p;
        };
        let mut c0_all = Vec::new();
        let mut c1_all = Vec::new();
        for e in entries.flatten() {
            let name = e.file_name();
            if !name.to_string_lossy().starts_with("thermal_zone") {
                continue;
            }
            let dir = e.path();
            let Ok(ty) = fs::read_to_string(dir.join("type")) else {
                continue;
            };
            let ty = ty.trim();
            let temp_path = dir.join("temp").to_string_lossy().into_owned();
            if ty == "cpuss-0-0" || ty == "cpuss-0-1" || ty == "cpu-0-0-0" || ty == "cpu-0-2-0" || ty == "cpu-0-4-0" {
                p.c0.push(temp_path);
            } else if ty.starts_with("cpu-0-") || ty.starts_with("cpuss-0") {
                c0_all.push(temp_path);
            } else if ty == "cpuss-1-0" || ty == "cpuss-1-1" || ty == "cpu-1-0-0" || ty == "cpu-1-1-0" {
                p.c1.push(temp_path);
            } else if ty.starts_with("cpu-1-") || ty.starts_with("cpuss-1") {
                c1_all.push(temp_path);
            } else if ty == "gpuss-0" || ty == "gpuss-2" || ty == "gpuss-4" || ty == "gpuss-5" {
                // Adreno 830 gpuss-4/5 are the real shader hotspots (+8..10C above gpuss-0/2 under 3D load).
                p.gpu.push(temp_path);
            } else if ty == "shell_front" || ty == "shell_frame" || ty == "shell_back" || ty.contains("skin") {
                p.skin.push(temp_path);
            } else if ty == "battery" {
                p.batt = Some(temp_path);
            }
        }
        if p.c0.is_empty() {
            p.c0 = c0_all.into_iter().take(4).collect();
        }
        if p.c1.is_empty() {
            p.c1 = c1_all.into_iter().take(4).collect();
        }
        p
    }

    fn read(&self) -> ThermalReading {
        let read_max = |paths: &[String], fallback: f64| -> f64 {
            let mut max_c = -100.0f64;
            for path in paths {
                if let Ok(s) = fs::read_to_string(path) {
                    if let Ok(raw) = s.trim().parse::<f64>() {
                        let c = if raw.abs() > 200.0 { raw / 1000.0 } else { raw };
                        if c > 0.0 && c < 130.0 && c > max_c {
                            max_c = c;
                        }
                    }
                }
            }
            if max_c > 0.0 { max_c } else { fallback }
        };
        let batt_c = self
            .batt
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|s| s.trim().parse::<f64>().ok())
            .map(|v| if v > 200.0 { v / 1000.0 } else { v })
            .unwrap_or(30.0);
        ThermalReading {
            c0_max_c: read_max(&self.c0, 38.0),
            c1_max_c: read_max(&self.c1, 38.0),
            gpu_c: read_max(&self.gpu, 35.0),
            skin_c: read_max(&self.skin, batt_c),
            batt_c,
        }
    }
}

/// Read per-CPU (busy_jiffies, total_jiffies) from `/proc/stat` for exact uninterrupted busy accounting.
/// Reads only the first 2 KiB (`cpu` + `cpu0..cpu7`), skipping ~28 KiB of IRQ/softirq tail lines.
pub fn read_proc_stat_cpus() -> [(u64, u64); CHAOS_NR_CPUS] {
    let mut out = [(0u64, 0u64); CHAOS_NR_CPUS];
    let mut buf = [0u8; 2048];
    let Some(txt) = read_head("/proc/stat", &mut buf) else {
        return out;
    };
    for line in txt.lines() {
        let Some(rest) = line.strip_prefix("cpu") else {
            break;
        };
        let mut it = rest.split_whitespace();
        let Some(idx_s) = it.next() else {
            continue;
        };
        let Ok(cpu) = idx_s.parse::<usize>() else {
            continue;
        };
        if cpu >= CHAOS_NR_CPUS {
            continue;
        }
        let mut cols = [0u64; 8];
        for c in &mut cols {
            *c = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        }
        // user + nice + system + irq + softirq + steal
        let busy = cols[0] + cols[1] + cols[2] + cols[5] + cols[6] + cols[7];
        let total = busy + cols[3] + cols[4]; // + idle + iowait
        out[cpu] = (busy, total);
    }
    out
}

pub fn read_time_in_state(policy_cpu: u32) -> Vec<(u32, u64)> {
    let path = format!("/sys/devices/system/cpu/cpufreq/policy{policy_cpu}/stats/time_in_state");
    let mut buf = [0u8; 1024];
    let Some(txt) = read_head(&path, &mut buf) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(18);
    for line in txt.lines() {
        let mut it = line.split_whitespace();
        if let (Some(f), Some(t)) = (it.next(), it.next()) {
            if let (Ok(fk), Ok(ticks)) = (f.parse::<u32>(), t.parse::<u64>()) {
                out.push((fk, ticks));
            }
        }
    }
    out
}

pub fn diff_time_in_state(prev: &[(u32, u64)], cur: &[(u32, u64)]) -> Vec<(u32, u64)> {
    let mut out = Vec::with_capacity(cur.len());
    for &(fk, t2) in cur {
        let t1 = prev.iter().find(|&&(f, _)| f == fk).map_or(0, |&(_, v)| v);
        let dt = t2.saturating_sub(t1);
        if dt > 0 {
            out.push((fk, dt));
        }
    }
    out
}

pub fn read_battery_power(cell_mult: f64) -> PowerReading {
    let status = fs::read_to_string("/sys/class/power_supply/battery/status")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let discharging = status.eq_ignore_ascii_case("Discharging");
    if !discharging {
        return PowerReading {
            discharging: false,
            meas_power_mw: 0.0,
            cell_mult,
        };
    }
    let cur = fs::read_to_string("/sys/class/power_supply/battery/current_now")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .map(|v| v.abs());
    let vol = fs::read_to_string("/sys/class/power_supply/battery/voltage_now")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .map(|v| v.abs());
    let meas_power_mw = match (cur, vol) {
        (Some(c), Some(v)) => {
            // OnePlus 13 battery/current_now may be in mA (<=20000) or uA (>20000).
            let ma = if c > 20_000.0 { c / 1000.0 } else { c };
            let mv = if v > 20_000.0 { v / 1000.0 } else { v };
            (ma * mv * cell_mult) / 1000.0
        }
        _ => 0.0,
    };
    PowerReading {
        discharging,
        meas_power_mw,
        cell_mult,
    }
}

struct BacklightSource {
    brightness_path: Option<String>,
    max_brightness: f64,
}

impl BacklightSource {
    fn discover() -> Self {
        let preferred = Path::new("/sys/class/backlight/panel0-backlight");
        if preferred.join("brightness").exists() {
            let max_b = fs::read_to_string(preferred.join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|&v| v > 0.0)
                .unwrap_or(4094.0);
            return Self {
                brightness_path: Some(preferred.join("brightness").to_string_lossy().into_owned()),
                max_brightness: max_b,
            };
        }
        if let Ok(entries) = fs::read_dir("/sys/class/backlight") {
            for e in entries.flatten() {
                let bp = e.path().join("brightness");
                if bp.exists() {
                    let max_b = fs::read_to_string(e.path().join("max_brightness"))
                        .ok()
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .filter(|&v| v > 0.0)
                        .unwrap_or(4095.0);
                    return Self {
                        brightness_path: Some(bp.to_string_lossy().into_owned()),
                        max_brightness: max_b,
                    };
                }
            }
        }
        Self {
            brightness_path: None,
            max_brightness: 4095.0,
        }
    }

    /// Returns `(screen_on, brightness_norm 0..1)`. Defaults to `(true, 0.5)` if sysfs unavailable.
    fn read(&self) -> (bool, f64) {
        let Some(ref path) = self.brightness_path else {
            return (true, 0.5);
        };
        let Ok(txt) = fs::read_to_string(path) else {
            return (true, 0.5);
        };
        let Ok(v) = txt.trim().parse::<f64>() else {
            return (true, 0.5);
        };
        let on = v > 0.0;
        let norm = (v / self.max_brightness).clamp(0.0, 1.0);
        (on, norm)
    }
}

/// Persistent low-overhead telemetry hub owned by `chaos guard`.
pub struct SensorHub {
    fd_stats: i32,
    fd_gpu: i32,
    fd_pmu: i32,
    fd_vsync: i32,
    fd_touch: i32,
    fd_snap: i32,
    fd_lut: i32,
    frame_handle: *mut c_void,
    frame_attached: bool,
    frame_last_seq: u64,
    prev_sde_underruns: u64,
    comp_tgid_cache: [(u32, bool); 16],
    comp_cache_head: usize,
    cell_mult: f64,
    thermal: ThermalPaths,
    backlight: BacklightSource,
    prev_ns: u64,
    prev_boot_ns: u64,
    prev_c0_tis: Vec<(u32, u64)>,
    prev_c1_tis: Vec<(u32, u64)>,
    prev_proc_stat: [(u64, u64); CHAOS_NR_CPUS],
    prev_stats: [u64; STAT_NR],
    prev_vsync_pulses: u64,
    prev_vsync_rescues: u64,
    prev_touch_pulses: u64,
    cached_therm: ThermalReading,
    cached_power: PowerReading,
    cached_amu: (bool, u8, u8),
    cached_screen_on: bool,
    cached_brightness_norm: f64,
    has_chaos_amu: bool,
    sample_seq: u64,
    initialized: bool,
}

impl SensorHub {
    pub fn open() -> Self {
        let cell_mult = if Path::new("/sys/class/oplus_chg/battery/battery_log_content").exists() {
            2.0
        } else {
            1.0
        };
        let mut frame_tp = 0i32;
        let frame_handle = unsafe { chaos_ffi_frame_open_attach(true, &mut frame_tp) };
        let frame_attached = !frame_handle.is_null() && frame_tp >= 2;
        Self {
            fd_stats: bpf_open_pinned(CHAOS_PIN_STATS),
            fd_gpu: bpf_open_pinned(CHAOS_PIN_GPU),
            fd_pmu: bpf_open_pinned(CHAOS_PIN_PMU),
            fd_vsync: bpf_open_pinned(CHAOS_PIN_VSYNC),
            fd_touch: bpf_open_pinned(CHAOS_PIN_TOUCH),
            fd_snap: bpf_open_pinned(CHAOS_PIN_CPU_SNAP),
            fd_lut: bpf_open_pinned(CHAOS_PIN_MPC_LUT),
            frame_handle,
            frame_attached,
            frame_last_seq: 0,
            prev_sde_underruns: 0,
            comp_tgid_cache: [(0, false); 16],
            comp_cache_head: 0,
            cell_mult,
            thermal: ThermalPaths::discover(),
            backlight: BacklightSource::discover(),
            prev_ns: 0,
            prev_boot_ns: 0,
            prev_c0_tis: Vec::new(),
            prev_c1_tis: Vec::new(),
            prev_proc_stat: [(0, 0); CHAOS_NR_CPUS],
            prev_stats: [0; STAT_NR],
            prev_vsync_pulses: 0,
            prev_vsync_rescues: 0,
            prev_touch_pulses: 0,
            cached_therm: ThermalReading::default(),
            cached_power: PowerReading {
                discharging: false,
                meas_power_mw: 0.0,
                cell_mult,
            },
            cached_amu: (false, 0, 0),
            cached_screen_on: true,
            cached_brightness_norm: 0.5,
            has_chaos_amu: Path::new("/proc/chaos_amu").exists(),
            sample_seq: 0,
            initialized: false,
        }
    }

    pub fn last_screen_on(&self) -> bool {
        self.cached_screen_on
    }

    fn tgid_is_compositor_cached(&mut self, tgid: u32) -> bool {
        if tgid == 0 {
            return false;
        }
        for &(k, v) in &self.comp_tgid_cache {
            if k == tgid {
                return v;
            }
        }
        let is_c = fs::read_to_string(format!("/proc/{tgid}/comm"))
            .map(|c| {
                let s = c.trim();
                s.starts_with("surfaceflinger") || s.contains("composer")
            })
            .unwrap_or(false);
        let idx = self.comp_cache_head & 15;
        self.comp_tgid_cache[idx] = (tgid, is_c);
        self.comp_cache_head = self.comp_cache_head.wrapping_add(1);
        is_c
    }

    fn drain_frame_ring(&mut self, valid_delta: bool) -> (Vec<ChaosFrameSample>, u64) {
        if !self.frame_attached || self.frame_handle.is_null() {
            return (Vec::new(), 0);
        }
        let mut hdr = ChaosFrameHdr::default();
        if unsafe { chaos_ffi_frame_read_hdr(self.frame_handle, &mut hdr) } != 0 {
            return (Vec::new(), 0);
        }
        let d_underruns = if valid_delta {
            hdr.sde_underruns.saturating_sub(self.prev_sde_underruns)
        } else {
            0
        };
        self.prev_sde_underruns = hdr.sde_underruns;

        if !valid_delta {
            self.frame_last_seq = hdr.write_idx;
            return (Vec::new(), 0);
        }
        let w = hdr.write_idx;
        if w <= self.frame_last_seq {
            return (Vec::new(), d_underruns);
        }
        let start = if w - self.frame_last_seq > CHAOS_FRAME_RING_SIZE as u64 {
            w - CHAOS_FRAME_RING_SIZE as u64
        } else {
            self.frame_last_seq
        };
        let mut out = Vec::with_capacity((w - start) as usize);
        let mut advanced = start;
        for seq in (start + 1)..=w {
            let mut s = ChaosFrameSample::default();
            let slot = ((seq - 1) & (CHAOS_FRAME_RING_SIZE as u64 - 1)) as u32;
            if unsafe { chaos_ffi_frame_read_slot(self.frame_handle, slot, &mut s) } == 0 {
                if s.seq == seq {
                    if !s.is_comp() && self.tgid_is_compositor_cached(s.tgid()) {
                        s.tgid_flags |= 1u32 << 24;
                    }
                    out.push(s);
                    advanced = seq;
                } else if s.seq > seq {
                    advanced = w;
                    break;
                } else {
                    break;
                }
            }
        }
        self.frame_last_seq = advanced;
        (out, d_underruns)
    }

    /// Clear delta baselines (used when resuming from MPC pause so stale windows don't spike duals).
    pub fn reset_deltas(&mut self) {
        self.initialized = false;
    }

    pub fn has_mpc_map(&self) -> bool {
        self.fd_lut >= 0
    }

    pub fn write_lut(&self, lut: &ChaosMpcLut) -> bool {
        if self.fd_lut < 0 {
            return false;
        }
        let zero = 0u32;
        unsafe {
            chaos_ffi_map_update(
                self.fd_lut,
                &zero as *const u32 as *const c_void,
                lut as *const ChaosMpcLut as *const c_void,
            ) == 0
        }
    }

    pub fn sample(&mut self) -> TickTelemetry {
        let now_ns = monotonic_ns();
        let boot_ns = boottime_ns();
        let dt_ns = if self.initialized && now_ns > self.prev_ns {
            now_ns - self.prev_ns
        } else {
            100_000_000
        };
        let boot_dt_ns = if self.initialized && boot_ns > self.prev_boot_ns {
            boot_ns - self.prev_boot_ns
        } else {
            dt_ns
        };
        // Detect S3 suspend gap: CLOCK_BOOTTIME advances during suspend while CLOCK_MONOTONIC pauses.
        let resumed_from_suspend =
            self.initialized && boot_dt_ns > dt_ns.saturating_add(1_500_000_000);
        let valid_delta = self.initialized && !resumed_from_suspend;
        let dt_s = (dt_ns as f64 * 1e-9).clamp(0.02, 5.0);

        let cur_c0_tis = read_time_in_state(0);
        let cur_c1_tis = read_time_in_state(6);
        let c0_tis_delta = if valid_delta {
            diff_time_in_state(&self.prev_c0_tis, &cur_c0_tis)
        } else {
            Vec::new()
        };
        let c1_tis_delta = if valid_delta {
            diff_time_in_state(&self.prev_c1_tis, &cur_c1_tis)
        } else {
            Vec::new()
        };
        self.prev_c0_tis = cur_c0_tis;
        self.prev_c1_tis = cur_c1_tis;

        let cur_proc_stat = read_proc_stat_cpus();
        let mut cpu_busy_frac = [0.0f64; CHAOS_NR_CPUS];
        let mut cpu_util = [0u32; CHAOS_NR_CPUS];
        let mut ipc_sum = 0.0f64;
        let mut stall_sum = 0.0f64;
        let mut ipc_w = 0.0f64;

        for cpu in 0..CHAOS_NR_CPUS {
            if valid_delta {
                let db = cur_proc_stat[cpu].0.saturating_sub(self.prev_proc_stat[cpu].0);
                let dt = cur_proc_stat[cpu].1.saturating_sub(self.prev_proc_stat[cpu].1);
                if dt > 0 {
                    cpu_busy_frac[cpu] = (db as f64 / dt as f64).clamp(0.0, 1.0);
                }
            }
        }
        self.prev_proc_stat = cur_proc_stat;

        if self.fd_snap >= 0 {
            for cpu in 0..CHAOS_NR_CPUS {
                let key = cpu as u32;
                let mut sn = ChaosCpuSnap::default();
                let ok = unsafe {
                    chaos_ffi_map_lookup(
                        self.fd_snap,
                        &key as *const u32 as *const c_void,
                        &mut sn as *mut ChaosCpuSnap as *mut c_void,
                    ) == 0
                };
                if ok {
                    let bf = cpu_busy_frac[cpu];
                    // nohz_full=6-7 suppresses 4ms scheduler ticks while 1 task runs uninterrupted;
                    // allow up to 500ms snap age on actively busy CPUs so c1_avg_util never drops to 0.
                    let stale_lim_ns = if bf > 0.25 { 500_000_000 } else { 50_000_000 };
                    let stale_snap = now_ns.saturating_sub(sn.update_ns) > stale_lim_ns;
                    cpu_util[cpu] = if stale_snap { 0 } else { sn.util_ewma };
                    if sn.ipc_x100 > 0 && bf > 0.02 {
                        ipc_sum += (sn.ipc_x100 as f64 / 100.0) * bf;
                        stall_sum += (sn.mem_stall_pct as f64 / 100.0) * bf;
                        ipc_w += bf;
                    }
                }
            }
        }

        let c0_busy_cores: f64 = cpu_busy_frac[0..6].iter().sum();
        let c1_busy_cores: f64 = cpu_busy_frac[6..8].iter().sum();
        let c0_avg_util = cpu_util[0..6].iter().map(|&u| u as f64).sum::<f64>() / 6.0;
        let c1_avg_util = cpu_util[6..8].iter().map(|&u| u as f64).sum::<f64>() / 2.0;

        let zero = 0u32;
        let mut ps = ChaosPmuState::default();
        if self.fd_pmu >= 0 {
            unsafe {
                chaos_ffi_map_lookup_compat(
                    self.fd_pmu,
                    &zero as *const u32 as *const c_void,
                    &mut ps as *mut ChaosPmuState as *mut c_void,
                    size_of::<ChaosPmuState>() as u32,
                );
            }
        }
        let ipc = if ipc_w > 0.05 {
            (ipc_sum / ipc_w).clamp(0.2, 4.5)
        } else if ps.avg_ipc_x100 > 0 {
            (ps.avg_ipc_x100 as f64 / 100.0).clamp(0.2, 4.5)
        } else {
            1.30
        };
        let mem_stall_frac = if ipc_w > 0.05 {
            (stall_sum / ipc_w).clamp(0.0, 1.0)
        } else {
            (ps.avg_mem_pct as f64 / 100.0).clamp(0.0, 1.0)
        };

        let mut gs = ChaosGpuState::default();
        if self.fd_gpu >= 0 {
            unsafe {
                chaos_ffi_map_lookup(
                    self.fd_gpu,
                    &zero as *const u32 as *const c_void,
                    &mut gs as *mut ChaosGpuState as *mut c_void,
                );
            }
        }

        let mut vs = ChaosVsyncState::default();
        if self.fd_vsync >= 0 {
            unsafe {
                chaos_ffi_map_lookup(
                    self.fd_vsync,
                    &zero as *const u32 as *const c_void,
                    &mut vs as *mut ChaosVsyncState as *mut c_void,
                );
            }
        }
        let d_vsync_pulses = if valid_delta {
            vs.pulses.saturating_sub(self.prev_vsync_pulses)
        } else {
            0
        };
        let d_vsync_rescues = if valid_delta {
            vs.rescues.saturating_sub(self.prev_vsync_rescues)
        } else {
            0
        };
        self.prev_vsync_pulses = vs.pulses;
        self.prev_vsync_rescues = vs.rescues;

        let mut ts = ChaosTouchState::default();
        if self.fd_touch >= 0 {
            unsafe {
                chaos_ffi_map_lookup(
                    self.fd_touch,
                    &zero as *const u32 as *const c_void,
                    &mut ts as *mut ChaosTouchState as *mut c_void,
                );
            }
        }
        let d_touch_pulses = if valid_delta {
            ts.pulses.saturating_sub(self.prev_touch_pulses)
        } else {
            0
        };
        self.prev_touch_pulses = ts.pulses;
        let touch_active =
            (ts.touch_until_ns > 0 && now_ns < ts.touch_until_ns) || d_touch_pulses > 0;

        let mut cur_stats = [0u64; STAT_NR];
        if self.fd_stats >= 0 {
            unsafe {
                let _ = chaos_ffi_stats_sum_compat(
                    self.fd_stats,
                    cur_stats.as_mut_ptr(),
                    STAT_NR as u32,
                );
            }
        }
        let ds = |idx: usize| -> u64 {
            if valid_delta {
                cur_stats[idx].saturating_sub(self.prev_stats[idx])
            } else {
                0
            }
        };
        let d_t0 = ds(STAT_TIER0);
        let d_lat_lt50 = ds(STAT_LAT_LT50);
        let d_lat_lt200 = ds(STAT_LAT_LT200);
        let d_lat_lt500 = ds(STAT_LAT_LT500);
        let d_lat_lt2m = ds(STAT_LAT_LT2M);
        let d_lat_lt8m = ds(STAT_LAT_LT8M);
        let d_lat_ge8m = ds(STAT_LAT_GE8M);
        let d_c1_promote = ds(STAT_C1_PROMOTE);
        let d_dvfs_set = ds(STAT_DVFS_SET);
        let d_mpc_hit = ds(STAT_MPC_LUT_HIT);
        let d_mpc_fb = ds(STAT_MPC_FALLBACK);
        self.prev_stats = cur_stats;

        // Decimate sysfs thermal zone reads to ~500ms+ (mpc tracks exact therm_dt_s across held ticks).
        let therm_updated = !self.initialized || resumed_from_suspend || self.sample_seq % 5 == 0;
        if therm_updated {
            self.cached_therm = self.thermal.read();
        }
        // Read backlight every tick while screen-off (instant wakeup detection), every 3 ticks when on.
        let prev_screen_on = self.cached_screen_on;
        if !self.initialized || resumed_from_suspend || !self.cached_screen_on || self.sample_seq % 3 == 0 {
            let (on, norm) = self.backlight.read();
            self.cached_screen_on = on;
            self.cached_brightness_norm = norm;
        }
        let therm = self.cached_therm.clone();
        let screen_on = self.cached_screen_on;
        let brightness_norm = self.cached_brightness_norm;
        // Fuel gauge updates at ~1 Hz; decimate PMIC sysfs reads to every 4 ticks (~400-1000ms).
        if !screen_on {
            self.cached_power = PowerReading {
                discharging: false,
                meas_power_mw: 0.0,
                cell_mult: self.cell_mult,
            };
        } else if !self.initialized
            || resumed_from_suspend
            || !prev_screen_on
            || self.sample_seq % 4 == 0
        {
            self.cached_power = read_battery_power(self.cell_mult);
        }
        let power = self.cached_power.clone();

        let amu_refresh = !self.initialized || resumed_from_suspend || self.sample_seq % 2 == 0;
        if self.has_chaos_amu && amu_refresh {
            self.cached_amu = match read_chaos_amu_counts() {
                Some((mw, cmp)) => (true, mw, cmp),
                None => (false, 0, 0),
            };
        } else if !self.has_chaos_amu {
            self.cached_amu = (false, 0, 0);
        }
        let (amu_active, amu_memwall_cpus, amu_compute_cpus) = self.cached_amu;

        self.prev_ns = now_ns;
        self.prev_boot_ns = boot_ns;
        self.sample_seq = self.sample_seq.wrapping_add(1);
        self.initialized = true;

        // KGSL devfreq polls at ~1 Hz during steady high-clock/clamped loads; keep telemetry
        // fresh across 1.35s so 1 Hz samples never falsely drop to 0% -> +98% phantom di/dt spikes.
        let gpu_fresh =
            gs.last_busy_ts > 0 && now_ns.saturating_sub(gs.last_busy_ts) < 1_350_000_000;
        let (frame_samples, d_sde_underruns) = self.drain_frame_ring(valid_delta);
        let m12_enabled = !Path::new(CHAOS_M12_PAUSE_FILE).exists();

        TickTelemetry {
            now_ns,
            dt_s,
            c0_tis_delta,
            c1_tis_delta,
            cpu_busy_frac,
            cpu_util,
            c0_busy_cores,
            c1_busy_cores,
            c0_avg_util,
            c1_avg_util,
            ipc,
            mem_stall_frac,
            avg_l2_mpki: ps.avg_l2_mpki,
            gpu_freq_mhz: if gpu_fresh { gs.freq_mhz } else { 0 },
            gpu_busy_pct: if gpu_fresh { gs.busy_pct } else { 0 },
            gpu_waiters: if gpu_fresh { gs.active_waiters } else { 0 },
            vsync_hz: vs.hz,
            d_vsync_pulses,
            d_vsync_rescues,
            d_t0,
            d_lat_lt50,
            d_lat_lt200,
            d_lat_lt500,
            d_lat_lt2m,
            d_lat_lt8m,
            d_lat_ge8m,
            d_c1_promote,
            d_dvfs_set,
            d_mpc_hit,
            d_mpc_fb,
            screen_on,
            brightness_norm,
            resumed_from_suspend,
            therm_updated,
            therm,
            power,
            frame_obs_attached: self.frame_attached,
            m12_enabled,
            d_sde_underruns,
            touch_active,
            d_touch_pulses,
            frame_samples,
            amu_active,
            amu_memwall_cpus,
            amu_compute_cpus,
        }
    }
}

pub fn read_frame_hdr_pinned() -> Option<ChaosFrameHdr> {
    let fd = bpf_open_pinned(CHAOS_PIN_FRAME_HDR);
    if fd < 0 {
        return None;
    }
    let zero = 0u32;
    let mut hdr = ChaosFrameHdr::default();
    let rc = unsafe {
        chaos_ffi_map_lookup(
            fd,
            &zero as *const u32 as *const c_void,
            &mut hdr as *mut ChaosFrameHdr as *mut c_void,
        )
    };
    unsafe { close(fd) };
    if rc == 0 { Some(hdr) } else { None }
}

impl Drop for SensorHub {
    fn drop(&mut self) {
        if !self.frame_handle.is_null() {
            unsafe { chaos_ffi_frame_detach(self.frame_handle) };
            self.frame_handle = std::ptr::null_mut();
        }
        for fd in [
            self.fd_stats,
            self.fd_gpu,
            self.fd_pmu,
            self.fd_vsync,
            self.fd_touch,
            self.fd_snap,
            self.fd_lut,
        ] {
            if fd >= 0 {
                unsafe { close(fd) };
            }
        }
    }
}
