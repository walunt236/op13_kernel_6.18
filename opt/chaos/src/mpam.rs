//! M27: SM8750 ARMv8.4+ Hardware MPAM Controller (`platform_mpam` + `cpu_mpam`).
//!
//! Layer 1 (always live on SM8750 via `/config/platform_mpam/`):
//!   - Dynamic SLC (8MB LLCC) gear partitioning for `slc/gpu` and `slc/nsp`
//!     (`0 = SLC_GEAR_HIGH`, `1 = SLC_GEAR_LOW`, `2 = SLC_GEAR_BYPASS`),
//!     yielding LLCC capacity to CPU strictly during screen-off or sustained pure-CPU
//!     `MEMWALL`/`COMPUTE` windows, while keeping `SLC_GEAR_HIGH` during screen-on
//!     `IDLE`/`UI`/`GAME` to avoid SCMI churn and latency spikes.
//!   - Dynamic Memory NoC bandwidth arbitration priority (`noc_bw/{cpu_cluster0,cpu_cluster1,gpu,nsp}`,
//!     `1 = low .. 4 = veryhigh`) engaged only during real multi-master contention
//!     (`GAME`, `MEMWALL`, `COMPUTE`), staying calm (`1/1/1/1`) in normal UI/idle.
//!
//! Layer 2 (auto-activates when WALT-free `cpu_mpam.ko` exposes `/config/qcom_mpam/`):
//!   - Probes `/config/qcom_mpam/default/schemata` to adapt to actual hardware MSCs & `cpbm` width,
//!     creates `/config/qcom_mpam/bg_bully` (`slc_partid=2 -> SLC_GEAR_BYPASS` + capped L2 ways),
//!     verifies configfs readback, and retries discovery periodically if `cpu_mpam.ko` probes late.
//!   - Tags non-exempt background streaming tasks (`background`/`l-background`/`dex2oat`/`log`)
//!     with PID-reuse protection and zero dead-PID writes.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::frame::Bottleneck;
use crate::mpc::{
    REGIME_COMPUTE, REGIME_GAME, REGIME_IDLE, REGIME_MEMWALL, REGIME_MIXED, REGIME_THERMAL,
    REGIME_UI,
};
use crate::sysfs::write_text_file;

pub const CHAOS_M27_PAUSE_FILE: &str = "/data/adb/chaos/m27.pause";
pub const CHAOS_M27_STATUS_FILE: &str = "/data/adb/chaos/m27_mpam.status";

const PLATFORM_MPAM_ROOT: &str = "/config/platform_mpam";
const CPU_MPAM_ROOT: &str = "/config/qcom_mpam";

const SLC_GEAR_HIGH: u8 = 0;
const SLC_GEAR_LOW: u8 = 1;
const SLC_GEAR_BYPASS: u8 = 2;

const NOC_LOW: u8 = 1;
const NOC_MED: u8 = 2;
const NOC_HIGH: u8 = 3;
const NOC_VHIGH: u8 = 4;

/// Sentinel forcing hardware reconciliation on first step when initial configfs read failed.
const GEAR_UNKNOWN: u8 = 0xff;

/// SM8750 QTimer frequency (19.2 MHz) used by `slc/monitors_data` timestamps.
const QTIMER_KHZ: u128 = 19_200;

/// M33-3 real silicon SLC contention thresholds:
/// GPU holds >= 2.5 MiB while CPU is squeezed < 2.0 MiB and suffers >= 1.5M/s (~96 MB/s) read misses.
const SLC_THRASH_GPU_KB: u32 = 2560;
const SLC_THRASH_CPU_KB_MAX: u32 = 2048;
const SLC_THRASH_MISS_KPS: u32 = 1500;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlcMonitorSample {
    pub timestamp: u64,
    pub cpu_cap_lines: u32,
    pub cpu_miss_cnt: u64,
    pub gpu_cap_lines: u32,
    pub gpu_miss_cnt: u64,
}

/// Parse `/config/platform_mpam/slc/monitors_data` passive shared-memory snapshot.
pub fn parse_slc_monitors_data(s: &str) -> Option<SlcMonitorSample> {
    let mut out = SlcMonitorSample::default();
    let mut section = 0u8; // 1 = apps part 0, 2 = gpu
    for raw in s.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(ts) = line.strip_prefix("timestamp=") {
            if let Ok(v) = ts.trim().parse::<u64>() {
                out.timestamp = v;
            }
            continue;
        }
        if line.starts_with("apps part 0") {
            section = 1;
            continue;
        }
        if line.starts_with("gpu:") {
            section = 2;
            continue;
        }
        if line.ends_with(':') {
            section = 0;
            continue;
        }
        for tok in line.split(',') {
            let tok = tok.trim();
            if let Some(v) = tok.strip_prefix("cap_cnt=") {
                if let Ok(n) = v.parse::<u32>() {
                    match section {
                        1 => out.cpu_cap_lines = n,
                        2 => out.gpu_cap_lines = n,
                        _ => {}
                    }
                }
            } else if let Some(v) = tok.strip_prefix("miss_cnt=") {
                if let Ok(n) = v.parse::<u64>() {
                    match section {
                        1 => out.cpu_miss_cnt = n,
                        2 => out.gpu_miss_cnt = n,
                        _ => {}
                    }
                }
            }
        }
    }
    if out.timestamp > 0 { Some(out) } else { None }
}

/// Compute hardware read-miss rate (kilo-misses/sec) between two 19.2 MHz QTimer snapshots.
pub fn compute_miss_rate_kps(prev: SlcMonitorSample, cur: SlcMonitorSample) -> u32 {
    if cur.timestamp <= prev.timestamp || cur.cpu_miss_cnt < prev.cpu_miss_cnt {
        return 0;
    }
    let dt_ticks = (cur.timestamp - prev.timestamp) as u128;
    let d_miss = (cur.cpu_miss_cnt - prev.cpu_miss_cnt) as u128;
    ((d_miss * QTIMER_KHZ) / dt_ticks).min(u32::MAX as u128) as u32
}

const DWELL_NS: u64 = 3_000_000_000;
const BG_SCAN_INTERVAL_NS: u64 = 2_000_000_000;
const CPU_MPAM_RETRY_NS: u64 = 10_000_000_000;
const STATUS_INTERVAL_NS: u64 = 2_000_000_000;

const BG_CGROUPS: &[&str] = &[
    "/dev/cpuctl/background/cgroup.procs",
    "/dev/cpuctl/l-background/cgroup.procs",
    "/dev/cpuctl/restricted-background/cgroup.procs",
    "/dev/cpuctl/dex2oat/cgroup.procs",
    "/dev/cpuctl/log/cgroup.procs",
];

const FG_CGROUPS: &[&str] = &[
    "/dev/cpuctl/top-app/cgroup.procs",
    "/dev/cpuctl/foreground/cgroup.procs",
    "/dev/cpuctl/display/cgroup.procs",
    "/dev/cpuctl/touch/cgroup.procs",
    "/dev/cpuctl/camera-daemon/cgroup.procs",
];

const EXEMPT_SUBSTRS: &[&str] = &[
    "system_server",
    "surfaceflinger",
    "audioserver",
    "cameraserver",
    "media",
    "audio",
    "bluetooth",
    "nfc",
    "telecom",
    "phone",
    "clock",
    "alarm",
    "nekohasekai",
    "sing-box",
    "clash",
    "v2ray",
    "mihomo",
    "wireguard",
    "tencent.mm",
    "tencent.mobile",
    "wechat",
    "telegram",
    "whatsapp",
    "discord",
    "chaos",
    "cache_ext",
    "io_prefetch",
    "adbd",
    "logd",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MpamPolicy {
    pub slc_gpu: u8,
    pub slc_nsp: u8,
    pub noc_c0: u8,
    pub noc_c1: u8,
    pub noc_gpu: u8,
    pub noc_nsp: u8,
}

impl Default for MpamPolicy {
    fn default() -> Self {
        Self::stock()
    }
}

impl MpamPolicy {
    pub const fn stock() -> Self {
        Self {
            slc_gpu: SLC_GEAR_HIGH,
            slc_nsp: SLC_GEAR_HIGH,
            noc_c0: NOC_LOW,
            noc_c1: NOC_LOW,
            noc_gpu: NOC_LOW,
            noc_nsp: NOC_LOW,
        }
    }
}

/// Pure deterministic policy solver mapping MPC regime + telemetry to hardware MPAM gears.
///
/// Design invariant: normal screen-on `IDLE` / `UI` / `MIXED` / `THERMAL` stay at calm stock
/// gears (`slc_gpu=HIGH, noc=1/1/1/1`) so everyday reading & scrolling incur ZERO SCMI IPC churn.
/// Hardware arbitration only engages on screen-off or genuine multi-master contention
/// (`GAME`, `MEMWALL`, `COMPUTE`).
pub fn compute_mpam_policy(
    regime: u16,
    screen_on: bool,
    gpu_busy_pct: u32,
    touch_active: bool,
    frame_active: bool,
    bottleneck: Bottleneck,
    amu_memwall_cpus: u8,
    slc_gpu_thrash: bool,
) -> MpamPolicy {
    if !screen_on {
        return MpamPolicy {
            slc_gpu: SLC_GEAR_BYPASS,
            slc_nsp: SLC_GEAR_LOW,
            noc_c0: NOC_LOW,
            noc_c1: NOC_LOW,
            noc_gpu: NOC_LOW,
            noc_nsp: NOC_LOW,
        };
    }

    let amu_memwall_burst = amu_memwall_cpus >= 2
        && gpu_busy_pct < 5
        && !touch_active
        && !(frame_active && bottleneck == Bottleneck::Gpu);

    let slc_thrash_shield = slc_gpu_thrash
        && gpu_busy_pct < 40
        && !touch_active
        && regime != REGIME_GAME
        && !(frame_active && bottleneck == Bottleneck::Gpu);

    let slc_gpu = if ((regime == REGIME_MEMWALL || regime == REGIME_COMPUTE)
        && gpu_busy_pct < 5
        && !touch_active
        && !(frame_active && bottleneck == Bottleneck::Gpu))
        || amu_memwall_burst
    {
        SLC_GEAR_BYPASS
    } else if slc_thrash_shield {
        SLC_GEAR_LOW
    } else {
        SLC_GEAR_HIGH
    };

    let slc_nsp = if matches!(regime, REGIME_GAME | REGIME_MEMWALL | REGIME_COMPUTE)
        || amu_memwall_burst
        || slc_thrash_shield
    {
        SLC_GEAR_LOW
    } else {
        SLC_GEAR_HIGH
    };

    let (noc_c0, noc_c1, noc_gpu, noc_nsp) = match regime {
        REGIME_GAME => {
            if bottleneck == Bottleneck::Gpu || gpu_busy_pct >= 75 {
                (NOC_MED, NOC_HIGH, NOC_VHIGH, NOC_LOW)
            } else if bottleneck == Bottleneck::Mem || amu_memwall_cpus >= 2 {
                (NOC_HIGH, NOC_VHIGH, NOC_HIGH, NOC_LOW)
            } else {
                (NOC_MED, NOC_HIGH, NOC_HIGH, NOC_LOW)
            }
        }
        REGIME_MEMWALL => (NOC_HIGH, NOC_VHIGH, NOC_LOW, NOC_LOW),
        REGIME_COMPUTE => (NOC_HIGH, NOC_HIGH, NOC_LOW, NOC_LOW),
        REGIME_IDLE | REGIME_UI | REGIME_MIXED | REGIME_THERMAL | _ => {
            if amu_memwall_burst || slc_thrash_shield {
                (NOC_HIGH, NOC_VHIGH, NOC_LOW, NOC_LOW)
            } else {
                (NOC_LOW, NOC_LOW, NOC_LOW, NOC_LOW)
            }
        }
    };

    MpamPolicy {
        slc_gpu,
        slc_nsp,
        noc_c0,
        noc_c1,
        noc_gpu,
        noc_nsp,
    }
}

/// Parse `gear=<N>` from a `platform_mpam` configfs `schemata` string.
pub fn parse_gear_str(s: &str) -> Option<u8> {
    for tok in s.split(|c: char| c == ',' || c.is_whitespace()) {
        if let Some(v) = tok.strip_prefix("gear=") {
            if let Ok(g) = v.parse::<u8>() {
                return Some(g);
            }
        }
    }
    None
}

/// Derive a safe `bg_bully` schemata string from `/config/qcom_mpam/default/schemata`.
/// Adapts to actual MSC names, `can_monitor` (`cmax`/`prio` presence), and hardware `cpbm` width.
pub fn build_bully_schemata_from_default(default_schemata: &str) -> String {
    let mut parts = Vec::new();
    for line in default_schemata.lines() {
        let line = line.trim();
        let Some((msc, kvs)) = line.split_once(':') else {
            continue;
        };
        let has_cmax = kvs.contains("cmax=");
        let mut cpbm_default: u32 = 0;
        for tok in kvs.split(',') {
            if let Some(v) = tok.strip_prefix("cpbm=") {
                cpbm_default = u32::from_str_radix(v.trim_start_matches("0x"), 16).unwrap_or(0);
            }
        }
        // Allocate ~25% of available L2 cache portions (minimum 1 bit) to background streams.
        let bits = cpbm_default.count_ones();
        let bully_bits = (bits / 4).max(1).min(31);
        let bully_cpbm = if bits > 0 { (1u32 << bully_bits) - 1 } else { 0x3 };
        if has_cmax {
            parts.push(format!(
                "{msc}:cmax=35,cpbm=0x{bully_cpbm:x},prio=0,slc_partid=2"
            ));
        } else {
            parts.push(format!("{msc}:cpbm=0x{bully_cpbm:x},slc_partid=2"));
        }
    }
    if parts.is_empty() {
        "slc_partid=2".to_owned()
    } else {
        parts.join(";")
    }
}

fn read_gear(path: &Option<PathBuf>) -> u8 {
    let Some(p) = path else {
        return GEAR_UNKNOWN;
    };
    fs::read_to_string(p)
        .ok()
        .and_then(|s| parse_gear_str(&s))
        .unwrap_or(GEAR_UNKNOWN)
}

fn is_comm_exempt(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    EXEMPT_SUBSTRS.iter().any(|pat| lower.contains(pat))
}

fn read_proc_name(pid: u32) -> Option<String> {
    if let Ok(raw) = fs::read(format!("/proc/{pid}/cmdline")) {
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        if end > 0 {
            let s = String::from_utf8_lossy(&raw[..end]);
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim().to_owned())
}

fn read_cgroup_pids(paths: &[&str], out: &mut HashSet<u32>) {
    out.clear();
    for p in paths {
        let Ok(s) = fs::read_to_string(p) else {
            continue;
        };
        for line in s.lines() {
            if let Ok(pid) = line.trim().parse::<u32>() {
                if pid > 1 {
                    out.insert(pid);
                }
            }
        }
    }
}

fn write_gear(path: &Path, gear: u8) -> bool {
    fs::write(path, format!("gear={gear}\n")).is_ok()
}

pub struct MpamController {
    slc_gpu_path: Option<PathBuf>,
    slc_nsp_path: Option<PathBuf>,
    noc_c0_path: Option<PathBuf>,
    noc_c1_path: Option<PathBuf>,
    noc_gpu_path: Option<PathBuf>,
    noc_nsp_path: Option<PathBuf>,
    slc_mon_data_path: Option<PathBuf>,
    slc_mon_cpu_cfg: Option<PathBuf>,
    slc_mon_gpu_cfg: Option<PathBuf>,
    slc_mon_enabled: bool,
    slc_prev_sample: Option<SlcMonitorSample>,
    slc_cpu_kb: u32,
    slc_gpu_kb: u32,
    slc_cpu_miss_kps: u32,
    slc_gpu_thrash: bool,
    cpu_mpam_ready: bool,
    cpu_bully_tasks: PathBuf,
    cpu_default_tasks: PathBuf,
    tagged_bg_pids: HashMap<u32, String>,
    fg_buf: HashSet<u32>,
    bg_buf: HashSet<u32>,
    cur: MpamPolicy,
    paused: bool,
    last_gear_ns: u64,
    last_bg_ns: u64,
    last_cpu_probe_ns: u64,
    last_status_ns: u64,
    writes: u64,
    bg_tags: u64,
    last_amu_mw: u8,
}

impl MpamController {
    pub fn discover() -> Self {
        let opt = |rel: &str| {
            let p = Path::new(PLATFORM_MPAM_ROOT).join(rel);
            if p.exists() { Some(p) } else { None }
        };
        let slc_gpu_path = opt("slc/gpu/schemata");
        let slc_nsp_path = opt("slc/nsp/schemata");
        let noc_c0_path = opt("noc_bw/cpu_cluster0/schemata");
        let noc_c1_path = opt("noc_bw/cpu_cluster1/schemata");
        let noc_gpu_path = opt("noc_bw/gpu/schemata");
        let noc_nsp_path = opt("noc_bw/nsp/schemata");
        let slc_mon_data_path = opt("slc/monitors_data");
        let slc_mon_cpu_cfg = opt("slc/apps/partid0/monitor_schemata");
        let slc_mon_gpu_cfg = opt("slc/gpu/monitor_schemata");

        // Sync initial cache from actual hardware configfs gears so a crash/SIGKILL restart
        // never leaves GPU stuck in SLC_GEAR_BYPASS or stale NoC gears.
        let cur = MpamPolicy {
            slc_gpu: read_gear(&slc_gpu_path),
            slc_nsp: read_gear(&slc_nsp_path),
            noc_c0: read_gear(&noc_c0_path),
            noc_c1: read_gear(&noc_c1_path),
            noc_gpu: read_gear(&noc_gpu_path),
            noc_nsp: read_gear(&noc_nsp_path),
        };

        let mut ctl = Self {
            slc_gpu_path,
            slc_nsp_path,
            noc_c0_path,
            noc_c1_path,
            noc_gpu_path,
            noc_nsp_path,
            slc_mon_data_path,
            slc_mon_cpu_cfg,
            slc_mon_gpu_cfg,
            slc_mon_enabled: false,
            slc_prev_sample: None,
            slc_cpu_kb: 0,
            slc_gpu_kb: 0,
            slc_cpu_miss_kps: 0,
            slc_gpu_thrash: false,
            cpu_mpam_ready: false,
            cpu_bully_tasks: Path::new(CPU_MPAM_ROOT).join("bg_bully/tasks"),
            cpu_default_tasks: Path::new(CPU_MPAM_ROOT).join("default/tasks"),
            tagged_bg_pids: HashMap::new(),
            fg_buf: HashSet::new(),
            bg_buf: HashSet::new(),
            cur,
            paused: false,
            last_gear_ns: 0,
            last_bg_ns: 0,
            last_cpu_probe_ns: 0,
            last_status_ns: 0,
            writes: 0,
            bg_tags: 0,
            last_amu_mw: 0,
        };
        ctl.try_init_cpu_mpam();
        ctl.write_status(0);
        ctl
    }

    fn set_slc_monitors(&mut self, enable: bool) {
        if self.slc_mon_enabled == enable {
            return;
        }
        let val = if enable { "cap=1,miss=1\n" } else { "cap=0,miss=0\n" };
        let mut any_ok = false;
        if let Some(p) = &self.slc_mon_cpu_cfg {
            if fs::write(p, val).is_ok() {
                any_ok = true;
            }
        }
        if let Some(p) = &self.slc_mon_gpu_cfg {
            if fs::write(p, val).is_ok() {
                any_ok = true;
            }
        }
        if enable {
            self.slc_mon_enabled = any_ok;
        } else {
            self.slc_mon_enabled = false;
            self.slc_prev_sample = None;
            self.slc_gpu_thrash = false;
        }
    }

    fn poll_slc_monitors(&mut self) {
        if !self.slc_mon_enabled {
            return;
        }
        let Some(p) = &self.slc_mon_data_path else {
            return;
        };
        let Ok(raw) = fs::read_to_string(p) else {
            return;
        };
        let Some(sample) = parse_slc_monitors_data(&raw) else {
            return;
        };
        // 64B cache lines -> KiB = lines >> 4
        self.slc_cpu_kb = sample.cpu_cap_lines >> 4;
        self.slc_gpu_kb = sample.gpu_cap_lines >> 4;
        if let Some(prev) = self.slc_prev_sample {
            self.slc_cpu_miss_kps = compute_miss_rate_kps(prev, sample);
            self.slc_gpu_thrash = self.slc_gpu_kb >= SLC_THRASH_GPU_KB
                && self.slc_cpu_kb < SLC_THRASH_CPU_KB_MAX
                && self.slc_cpu_miss_kps >= SLC_THRASH_MISS_KPS;
        }
        self.slc_prev_sample = Some(sample);
    }

    pub fn is_available(&self) -> bool {
        self.slc_gpu_path.is_some()
            || self.noc_c0_path.is_some()
            || self.cpu_mpam_ready
    }

    fn try_init_cpu_mpam(&mut self) {
        let root = Path::new(CPU_MPAM_ROOT);
        if !root.is_dir() || !self.cpu_default_tasks.exists() {
            return;
        }
        let bully_dir = root.join("bg_bully");
        if !bully_dir.is_dir() && fs::create_dir(&bully_dir).is_err() {
            return;
        }
        if !self.cpu_bully_tasks.exists() {
            return;
        }
        let def_schemata = fs::read_to_string(root.join("default/schemata")).unwrap_or_default();
        let bully_schemata = bully_dir.join("schemata");
        let want = build_bully_schemata_from_default(&def_schemata);
        let _ = fs::write(&bully_schemata, format!("{want}\n"));

        // Readback verification: cpu_mpam_schemata_store returns `count` even if SCMI rejects a param.
        // Fall back to `slc_partid=2` alone if full L2+SLC schemata wasn't accepted by firmware.
        let got = fs::read_to_string(&bully_schemata).unwrap_or_default();
        if got.contains("slc_partid=2") {
            self.cpu_mpam_ready = true;
            return;
        }
        let _ = fs::write(&bully_schemata, "slc_partid=2\n");
        let got_fb = fs::read_to_string(&bully_schemata).unwrap_or_default();
        self.cpu_mpam_ready = got_fb.contains("slc_partid=2");
    }

    fn apply_policy(&mut self, target: MpamPolicy) {
        if target.slc_gpu != self.cur.slc_gpu {
            if let Some(p) = &self.slc_gpu_path {
                if write_gear(p, target.slc_gpu) {
                    self.cur.slc_gpu = target.slc_gpu;
                    self.writes += 1;
                }
            } else {
                self.cur.slc_gpu = target.slc_gpu;
            }
        }
        if target.slc_nsp != self.cur.slc_nsp {
            if let Some(p) = &self.slc_nsp_path {
                if write_gear(p, target.slc_nsp) {
                    self.cur.slc_nsp = target.slc_nsp;
                    self.writes += 1;
                }
            } else {
                self.cur.slc_nsp = target.slc_nsp;
            }
        }
        if target.noc_c0 != self.cur.noc_c0 {
            if let Some(p) = &self.noc_c0_path {
                if write_gear(p, target.noc_c0) {
                    self.cur.noc_c0 = target.noc_c0;
                    self.writes += 1;
                }
            } else {
                self.cur.noc_c0 = target.noc_c0;
            }
        }
        if target.noc_c1 != self.cur.noc_c1 {
            if let Some(p) = &self.noc_c1_path {
                if write_gear(p, target.noc_c1) {
                    self.cur.noc_c1 = target.noc_c1;
                    self.writes += 1;
                }
            } else {
                self.cur.noc_c1 = target.noc_c1;
            }
        }
        if target.noc_gpu != self.cur.noc_gpu {
            if let Some(p) = &self.noc_gpu_path {
                if write_gear(p, target.noc_gpu) {
                    self.cur.noc_gpu = target.noc_gpu;
                    self.writes += 1;
                }
            } else {
                self.cur.noc_gpu = target.noc_gpu;
            }
        }
        if target.noc_nsp != self.cur.noc_nsp {
            if let Some(p) = &self.noc_nsp_path {
                if write_gear(p, target.noc_nsp) {
                    self.cur.noc_nsp = target.noc_nsp;
                    self.writes += 1;
                }
            } else {
                self.cur.noc_nsp = target.noc_nsp;
            }
        }
    }

    fn tag_pid_threads(tasks_path: &Path, pid: u32) -> bool {
        let Ok(entries) = fs::read_dir(format!("/proc/{pid}/task")) else {
            return false;
        };
        let mut ok = false;
        let mut batch = String::new();
        for ent in entries.flatten() {
            if let Some(tid) = ent.file_name().to_str() {
                if tid.bytes().all(|b| b.is_ascii_digit()) {
                    if !batch.is_empty() {
                        batch.push(' ');
                    }
                    batch.push_str(tid);
                    if batch.len() >= 256 {
                        if fs::write(tasks_path, &batch).is_ok() {
                            ok = true;
                        }
                        batch.clear();
                    }
                }
            }
        }
        if !batch.is_empty() && fs::write(tasks_path, &batch).is_ok() {
            ok = true;
        }
        ok
    }

    fn sync_cpu_mpam_bg(&mut self) {
        if !self.cpu_mpam_ready {
            return;
        }
        read_cgroup_pids(FG_CGROUPS, &mut self.fg_buf);
        read_cgroup_pids(BG_CGROUPS, &mut self.bg_buf);

        let mut to_remove = Vec::new();
        for (&pid, orig_name) in &self.tagged_bg_pids {
            let cur_name = read_proc_name(pid);
            let alive = cur_name.is_some();
            let recycled_exempt = cur_name
                .as_deref()
                .is_some_and(|n| n != orig_name.as_str() && is_comm_exempt(n));
            if !alive || self.fg_buf.contains(&pid) || !self.bg_buf.contains(&pid) || recycled_exempt {
                to_remove.push((pid, alive));
            }
        }
        for (pid, alive) in to_remove {
            if alive {
                let _ = Self::tag_pid_threads(&self.cpu_default_tasks, pid);
            }
            self.tagged_bg_pids.remove(&pid);
        }

        for &pid in &self.bg_buf {
            if self.fg_buf.contains(&pid) || self.tagged_bg_pids.contains_key(&pid) {
                continue;
            }
            let Some(name) = read_proc_name(pid) else {
                continue;
            };
            if is_comm_exempt(&name) {
                continue;
            }
            if Self::tag_pid_threads(&self.cpu_bully_tasks, pid) {
                self.tagged_bg_pids.insert(pid, name);
                self.bg_tags += 1;
            }
        }
    }

    pub fn restore_all(&mut self) {
        self.apply_policy(MpamPolicy::stock());
        self.set_slc_monitors(false);
        if self.cpu_mpam_ready {
            let pids: Vec<u32> = self.tagged_bg_pids.drain().map(|(pid, _)| pid).collect();
            for pid in pids {
                if Path::new(&format!("/proc/{pid}")).exists() {
                    let _ = Self::tag_pid_threads(&self.cpu_default_tasks, pid);
                }
            }
        }
    }

    pub fn step(
        &mut self,
        now_ns: u64,
        regime: u16,
        screen_on: bool,
        gpu_busy_pct: u32,
        touch_active: bool,
        frame_active: bool,
        bottleneck: Bottleneck,
        amu_memwall_cpus: u8,
    ) {
        self.last_amu_mw = amu_memwall_cpus;
        if !self.cpu_mpam_ready && now_ns.saturating_sub(self.last_cpu_probe_ns) >= CPU_MPAM_RETRY_NS
        {
            self.last_cpu_probe_ns = now_ns;
            self.try_init_cpu_mpam();
        }
        if !self.is_available() {
            return;
        }
        let want_pause = Path::new(CHAOS_M27_PAUSE_FILE).exists();
        if want_pause {
            if !self.paused {
                self.restore_all();
                self.paused = true;
                self.write_status(now_ns);
            }
            return;
        }
        if self.paused {
            self.paused = false;
            self.last_gear_ns = 0;
        }

        // Only arm CPUCP firmware SLC monitor capture while screen is ON (zero s2idle overhead).
        self.set_slc_monitors(screen_on);
        if screen_on && now_ns.saturating_sub(self.last_status_ns) >= STATUS_INTERVAL_NS {
            self.poll_slc_monitors();
        }

        let target = compute_mpam_policy(
            regime,
            screen_on,
            gpu_busy_pct,
            touch_active,
            frame_active,
            bottleneck,
            amu_memwall_cpus,
            self.slc_gpu_thrash,
        );
        // Immediate promotion when restoring GPU LLCC from BYPASS/LOW -> HIGH or initial reconcile;
        // apply 3.0s dwell on all other SLC/NoC transitions to avoid SCMI churn.
        let urgent_upgrade = target.slc_gpu < self.cur.slc_gpu || self.cur.slc_gpu == GEAR_UNKNOWN;
        if target != self.cur && (urgent_upgrade || now_ns.saturating_sub(self.last_gear_ns) >= DWELL_NS) {
            self.apply_policy(target);
            self.last_gear_ns = now_ns;
        }

        if self.cpu_mpam_ready && now_ns.saturating_sub(self.last_bg_ns) >= BG_SCAN_INTERVAL_NS {
            self.sync_cpu_mpam_bg();
            self.last_bg_ns = now_ns;
        }

        if now_ns.saturating_sub(self.last_status_ns) >= STATUS_INTERVAL_NS {
            self.write_status(now_ns);
        }
    }

    fn write_status(&mut self, now_ns: u64) {
        self.last_status_ns = now_ns;
        let line = format!(
            "m27={} paused={} plat={} cpu_mpam={} slc_gpu={} slc_nsp={} noc={}/{}/{}/{} slc_mon={} slc_kb={}/{} miss_kps={} thrash={} bg_pids={} bg_tags={} amu_mw={} writes={}",
            self.is_available(),
            self.paused,
            self.slc_gpu_path.is_some() || self.noc_c0_path.is_some(),
            self.cpu_mpam_ready,
            self.cur.slc_gpu,
            self.cur.slc_nsp,
            self.cur.noc_c0,
            self.cur.noc_c1,
            self.cur.noc_gpu,
            self.cur.noc_nsp,
            self.slc_mon_enabled,
            self.slc_cpu_kb,
            self.slc_gpu_kb,
            self.slc_cpu_miss_kps,
            self.slc_gpu_thrash as u8,
            self.tagged_bg_pids.len(),
            self.bg_tags,
            self.last_amu_mw,
            self.writes,
        );
        let _ = write_text_file(CHAOS_M27_STATUS_FILE, &line);
    }
}

impl Drop for MpamController {
    fn drop(&mut self) {
        if self.is_available() {
            self.restore_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mpam_policy_regimes() {
        let off = compute_mpam_policy(REGIME_IDLE, false, 0, false, false, Bottleneck::None, 0, false);
        assert_eq!(off.slc_gpu, SLC_GEAR_BYPASS);
        assert_eq!(off.slc_nsp, SLC_GEAR_LOW);
        assert_eq!((off.noc_c0, off.noc_c1, off.noc_gpu), (NOC_LOW, NOC_LOW, NOC_LOW));

        // Screen-on IDLE and UI MUST match identical calm stock gears (zero IDLE<->UI SCMI churn).
        let idle_on = compute_mpam_policy(REGIME_IDLE, true, 0, false, false, Bottleneck::None, 0, false);
        let ui_touch = compute_mpam_policy(REGIME_UI, true, 18, true, true, Bottleneck::Cpu, 0, false);
        assert_eq!(idle_on, MpamPolicy::stock());
        assert_eq!(ui_touch, MpamPolicy::stock());

        let game_gpu = compute_mpam_policy(REGIME_GAME, true, 82, false, true, Bottleneck::Gpu, 0, true);
        assert_eq!(game_gpu.slc_gpu, SLC_GEAR_HIGH);
        assert_eq!(game_gpu.slc_nsp, SLC_GEAR_LOW);
        assert_eq!(game_gpu.noc_gpu, NOC_VHIGH);
        assert_eq!(game_gpu.noc_c1, NOC_HIGH);

        let memwall = compute_mpam_policy(REGIME_MEMWALL, true, 2, false, false, Bottleneck::Mem, 0, false);
        assert_eq!(memwall.slc_gpu, SLC_GEAR_BYPASS);
        assert_eq!(memwall.noc_c1, NOC_VHIGH);
        assert_eq!(memwall.noc_c0, NOC_HIGH);
        assert_eq!(memwall.noc_gpu, NOC_LOW);

        // M28 AMU hardware memory-wall burst promotes SLC/NoC even in MIXED regime,
        // while staying calm if touch is active or GPU is busy.
        let amu_mw = compute_mpam_policy(REGIME_MIXED, true, 1, false, false, Bottleneck::None, 2, false);
        assert_eq!(amu_mw.slc_gpu, SLC_GEAR_BYPASS);
        assert_eq!(amu_mw.slc_nsp, SLC_GEAR_LOW);
        assert_eq!((amu_mw.noc_c0, amu_mw.noc_c1), (NOC_HIGH, NOC_VHIGH));

        let amu_touch_safe = compute_mpam_policy(REGIME_MIXED, true, 1, true, false, Bottleneck::None, 3, false);
        assert_eq!(amu_touch_safe, MpamPolicy::stock());

        // M33-3 real silicon SLC contention shields CPU with gentle SLC_GEAR_LOW + NoC boost
        // while never throttling busy/gaming/touch-active GPU.
        let slc_shield = compute_mpam_policy(REGIME_MIXED, true, 18, false, false, Bottleneck::Cpu, 0, true);
        assert_eq!(slc_shield.slc_gpu, SLC_GEAR_LOW);
        assert_eq!(slc_shield.slc_nsp, SLC_GEAR_LOW);
        assert_eq!((slc_shield.noc_c0, slc_shield.noc_c1), (NOC_HIGH, NOC_VHIGH));

        let slc_gpu_busy_safe = compute_mpam_policy(REGIME_MIXED, true, 55, false, true, Bottleneck::Gpu, 0, true);
        assert_eq!(slc_gpu_busy_safe, MpamPolicy::stock());
    }

    #[test]
    fn test_slc_monitors_data_parser_and_miss_rate() {
        let s1 = "timestamp=371968486175\napps part 0:\ncap_cnt=115193,miss_cnt=4059232\ngpu:\ncap_cnt=49152,miss_cnt=100\nnsp:\ncap_cnt=0\n";
        let s2 = "timestamp=371987686175\napps part 0:\ncap_cnt=24576,miss_cnt=6559232\ngpu:\ncap_cnt=49152,miss_cnt=200\nnsp:\ncap_cnt=0\n";
        let p1 = parse_slc_monitors_data(s1).expect("parse s1");
        let p2 = parse_slc_monitors_data(s2).expect("parse s2");
        assert_eq!(p1.cpu_cap_lines >> 4, 7199);
        assert_eq!(p1.gpu_cap_lines >> 4, 3072);
        // dt = 19_200_000 ticks = exactly 1.0s; d_miss = 2_500_000 -> 2500 kps
        assert_eq!(compute_miss_rate_kps(p1, p2), 2500);
        assert_eq!(compute_miss_rate_kps(p2, p1), 0);
    }

    #[test]
    fn test_mpam_parsers_and_bully_schemata() {
        assert_eq!(parse_gear_str("gear=2\n"), Some(2));
        assert_eq!(parse_gear_str("gear=4,limit_ratio=80\n"), Some(4));
        assert_eq!(parse_gear_str("invalid"), None);

        let s16 = build_bully_schemata_from_default(
            "L2_0:cmax=100,cpbm=0xffff,prio=0,slc_partid=0\nL2_1:cmax=100,cpbm=0xfff,prio=0,slc_partid=0\n",
        );
        assert_eq!(
            s16,
            "L2_0:cmax=35,cpbm=0xf,prio=0,slc_partid=2;L2_1:cmax=35,cpbm=0x7,prio=0,slc_partid=2"
        );

        let legacy = build_bully_schemata_from_default("L2_0:cpbm=0xff,slc_partid=0\n");
        assert_eq!(legacy, "L2_0:cpbm=0x3,slc_partid=2");
    }

    #[test]
    fn test_mpam_exemptions() {
        assert!(is_comm_exempt("com.tencent.mm"));
        assert!(is_comm_exempt("surfaceflinger"));
        assert!(is_comm_exempt("sing-box"));
        assert!(!is_comm_exempt("dex2oat64"));
        assert!(!is_comm_exempt("com.example.bgbackup"));
    }
}
