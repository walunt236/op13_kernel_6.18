//! M27: SM8750 ARMv8.4+ Hardware MPAM Controller (`platform_mpam` + `cpu_mpam`).
//!
//! Layer 1 (always live on SM8750 via `/config/platform_mpam/`):
//!   - Dynamic SLC (8MB LLCC) gear partitioning for `slc/gpu` and `slc/nsp`
//!     (`0 = SLC_GEAR_HIGH`, `1 = SLC_GEAR_LOW`, `2 = SLC_GEAR_BYPASS`),
//!     yielding LLCC capacity to CPU during pure CPU memory-bound / screen-off windows
//!     and restoring `SLC_GEAR_HIGH` immediately on touch / GPU / game activity.
//!   - Dynamic Memory NoC bandwidth arbitration priority (`noc_bw/{cpu_cluster0,cpu_cluster1,gpu,nsp}`,
//!     `1 = low .. 4 = veryhigh`) aligned with `chaos` MPC regime and M12 frame bottleneck.
//!
//! Layer 2 (auto-activates when WALT-free `cpu_mpam.ko` exposes `/config/qcom_mpam/`):
//!   - Creates `/config/qcom_mpam/bg_bully` (`cmax=35, cpbm=0xf, prio=0, slc_partid=2`)
//!     so background streaming tasks (`background`/`l-background`/`dex2oat`/`log`)
//!     are hardware-capped in L2_0/L2_1 and routed to `slc/apps/partid2` (`SLC_GEAR_BYPASS`),
//!     preventing cache pollution of foreground apps & games.

use std::collections::HashSet;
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

const DWELL_NS: u64 = 1_500_000_000;
const BG_SCAN_INTERVAL_NS: u64 = 2_000_000_000;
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
pub fn compute_mpam_policy(
    regime: u16,
    screen_on: bool,
    gpu_busy_pct: u32,
    touch_active: bool,
    frame_active: bool,
    bottleneck: Bottleneck,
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

    let slc_gpu = if regime == REGIME_GAME
        || gpu_busy_pct >= 12
        || touch_active
        || (frame_active && bottleneck == Bottleneck::Gpu)
    {
        SLC_GEAR_HIGH
    } else if (regime == REGIME_MEMWALL || regime == REGIME_COMPUTE) && gpu_busy_pct < 5 {
        SLC_GEAR_BYPASS
    } else if regime == REGIME_IDLE && gpu_busy_pct < 5 {
        SLC_GEAR_LOW
    } else {
        SLC_GEAR_HIGH
    };

    let slc_nsp = if matches!(
        regime,
        REGIME_GAME | REGIME_MEMWALL | REGIME_COMPUTE
    ) {
        SLC_GEAR_LOW
    } else {
        SLC_GEAR_HIGH
    };

    let (noc_c0, noc_c1, noc_gpu, noc_nsp) = match regime {
        REGIME_IDLE => (NOC_LOW, NOC_LOW, NOC_LOW, NOC_LOW),
        REGIME_GAME => {
            if bottleneck == Bottleneck::Gpu || gpu_busy_pct >= 75 {
                (NOC_MED, NOC_HIGH, NOC_VHIGH, NOC_LOW)
            } else if bottleneck == Bottleneck::Mem {
                (NOC_HIGH, NOC_VHIGH, NOC_HIGH, NOC_LOW)
            } else {
                (NOC_MED, NOC_HIGH, NOC_HIGH, NOC_LOW)
            }
        }
        REGIME_MEMWALL => (NOC_HIGH, NOC_VHIGH, NOC_LOW, NOC_LOW),
        REGIME_COMPUTE => (NOC_HIGH, NOC_HIGH, NOC_LOW, NOC_LOW),
        REGIME_THERMAL => (NOC_MED, NOC_MED, NOC_MED, NOC_LOW),
        REGIME_UI | REGIME_MIXED => {
            if bottleneck == Bottleneck::Mem {
                (NOC_HIGH, NOC_VHIGH, NOC_MED, NOC_LOW)
            } else if touch_active || frame_active {
                (NOC_HIGH, NOC_HIGH, NOC_MED, NOC_LOW)
            } else {
                (NOC_MED, NOC_MED, NOC_LOW, NOC_LOW)
            }
        }
        _ => (NOC_LOW, NOC_LOW, NOC_LOW, NOC_LOW),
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
    fs::read_to_string(format!("/proc/{pid}/comm")).ok()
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
    cpu_mpam_ready: bool,
    cpu_bully_tasks: PathBuf,
    cpu_default_tasks: PathBuf,
    tagged_bg_pids: HashSet<u32>,
    fg_buf: HashSet<u32>,
    bg_buf: HashSet<u32>,
    cur: MpamPolicy,
    paused: bool,
    last_gear_ns: u64,
    last_bg_ns: u64,
    last_status_ns: u64,
    writes: u64,
    bg_tags: u64,
}

impl MpamController {
    pub fn discover() -> Self {
        let opt = |rel: &str| {
            let p = Path::new(PLATFORM_MPAM_ROOT).join(rel);
            if p.exists() { Some(p) } else { None }
        };
        let mut ctl = Self {
            slc_gpu_path: opt("slc/gpu/schemata"),
            slc_nsp_path: opt("slc/nsp/schemata"),
            noc_c0_path: opt("noc_bw/cpu_cluster0/schemata"),
            noc_c1_path: opt("noc_bw/cpu_cluster1/schemata"),
            noc_gpu_path: opt("noc_bw/gpu/schemata"),
            noc_nsp_path: opt("noc_bw/nsp/schemata"),
            cpu_mpam_ready: false,
            cpu_bully_tasks: Path::new(CPU_MPAM_ROOT).join("bg_bully/tasks"),
            cpu_default_tasks: Path::new(CPU_MPAM_ROOT).join("default/tasks"),
            tagged_bg_pids: HashSet::new(),
            fg_buf: HashSet::new(),
            bg_buf: HashSet::new(),
            cur: MpamPolicy::stock(),
            paused: false,
            last_gear_ns: 0,
            last_bg_ns: 0,
            last_status_ns: 0,
            writes: 0,
            bg_tags: 0,
        };
        ctl.try_init_cpu_mpam();
        ctl.write_status(0);
        ctl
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
        let schemata = bully_dir.join("schemata");
        // Cap background streaming tasks to 35% L2 ways and bypass SLC (partid2 = SLC_GEAR_BYPASS).
        let _ = fs::write(
            &schemata,
            "L2_0:cmax=35,cpbm=0xf,prio=0,slc_partid=2;L2_1:cmax=35,cpbm=0xf,prio=0,slc_partid=2\n",
        );
        self.cpu_mpam_ready = self.cpu_bully_tasks.exists();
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
        let mut ok = false;
        if let Ok(entries) = fs::read_dir(format!("/proc/{pid}/task")) {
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
        } else if fs::write(tasks_path, format!("{pid}")).is_ok() {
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

        let mut to_restore = Vec::new();
        for &pid in &self.tagged_bg_pids {
            if self.fg_buf.contains(&pid)
                || !self.bg_buf.contains(&pid)
                || !Path::new(&format!("/proc/{pid}")).exists()
            {
                to_restore.push(pid);
            }
        }
        for pid in to_restore {
            let _ = Self::tag_pid_threads(&self.cpu_default_tasks, pid);
            self.tagged_bg_pids.remove(&pid);
        }

        for &pid in &self.bg_buf {
            if self.fg_buf.contains(&pid) || self.tagged_bg_pids.contains(&pid) {
                continue;
            }
            let Some(name) = read_proc_name(pid) else {
                continue;
            };
            if is_comm_exempt(&name) {
                continue;
            }
            if Self::tag_pid_threads(&self.cpu_bully_tasks, pid) {
                self.tagged_bg_pids.insert(pid);
                self.bg_tags += 1;
            }
        }
    }

    pub fn restore_all(&mut self) {
        self.apply_policy(MpamPolicy::stock());
        if self.cpu_mpam_ready {
            let pids: Vec<u32> = self.tagged_bg_pids.drain().collect();
            for pid in pids {
                let _ = Self::tag_pid_threads(&self.cpu_default_tasks, pid);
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
    ) {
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

        let target = compute_mpam_policy(
            regime,
            screen_on,
            gpu_busy_pct,
            touch_active,
            frame_active,
            bottleneck,
        );
        // Immediate promotion when restoring GPU LLCC to HIGH; apply 1.5s dwell on
        // all other SLC/NoC transitions to avoid SCMI churn on brief UI frame bursts.
        let urgent_upgrade = target.slc_gpu < self.cur.slc_gpu;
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
            "m27={} paused={} plat={} cpu_mpam={} slc_gpu={} slc_nsp={} noc={}/{}/{}/{} bg_pids={} bg_tags={} writes={}",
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
            self.tagged_bg_pids.len(),
            self.bg_tags,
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
        let off = compute_mpam_policy(REGIME_IDLE, false, 0, false, false, Bottleneck::None);
        assert_eq!(off.slc_gpu, SLC_GEAR_BYPASS);
        assert_eq!(off.slc_nsp, SLC_GEAR_LOW);
        assert_eq!((off.noc_c0, off.noc_c1, off.noc_gpu), (NOC_LOW, NOC_LOW, NOC_LOW));

        let game_gpu = compute_mpam_policy(REGIME_GAME, true, 82, false, true, Bottleneck::Gpu);
        assert_eq!(game_gpu.slc_gpu, SLC_GEAR_HIGH);
        assert_eq!(game_gpu.slc_nsp, SLC_GEAR_LOW);
        assert_eq!(game_gpu.noc_gpu, NOC_VHIGH);
        assert_eq!(game_gpu.noc_c1, NOC_HIGH);

        let memwall = compute_mpam_policy(REGIME_MEMWALL, true, 2, false, false, Bottleneck::Mem);
        assert_eq!(memwall.slc_gpu, SLC_GEAR_BYPASS);
        assert_eq!(memwall.noc_c1, NOC_VHIGH);
        assert_eq!(memwall.noc_c0, NOC_HIGH);
        assert_eq!(memwall.noc_gpu, NOC_LOW);

        let ui_touch = compute_mpam_policy(REGIME_UI, true, 18, true, true, Bottleneck::Cpu);
        assert_eq!(ui_touch.slc_gpu, SLC_GEAR_HIGH);
        assert_eq!(ui_touch.slc_nsp, SLC_GEAR_HIGH);
        assert_eq!((ui_touch.noc_c0, ui_touch.noc_c1, ui_touch.noc_gpu), (NOC_HIGH, NOC_HIGH, NOC_MED));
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
