//! M15: WFI Wakeup Storm Eliminator & Background Timer Coalescing Engine.
//!
//! 1. Background `timerslack_ns` Coalescing:
//!    Raises `/proc/<pid>/task/<tid>/timerslack_ns` from 50us -> 25ms (screen-on)
//!    or 100ms (screen-off) strictly for non-critical background cgroup processes,
//!    so Linux `hrtimer_start_range_ns()` batches scattered background wakeups into
//!    shared timer interrupts without killing apps or breaking push delivery.
//!    Immediately restores 50us when a PID enters foreground/top-app or on pause.
//!
//! 2. Dynamic `qcom_lpm` Prediction Suppressor:
//!    Silences `qcom-cpu-lpm`'s 200+ Hz `histtimer_fn` self-wakeup storm during
//!    calm/idle/screen-off windows (`prediction_disabled=1`) while keeping short-burst
//!    prediction enabled (`0`) during heavy interactive/gaming bursts.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

pub const CHAOS_M15_PAUSE_FILE: &str = "/data/adb/chaos/m15.pause";
pub const CHAOS_M15_STATUS_FILE: &str = "/data/adb/chaos/m15_wakeup.status";

const LPM_PRED_PATH: &str = "/sys/devices/system/cpu/qcom_lpm/parameters/prediction_disabled";
const SLACK_DEFAULT_NS: u64 = 50_000;
const SLACK_BG_SCREEN_ON_NS: u64 = 25_000_000;
const SLACK_BG_SCREEN_OFF_NS: u64 = 100_000_000;
const LPM_HOLD_NS: u64 = 2_000_000_000;

const BG_CGROUPS: &[&str] = &[
    "/dev/cpuctl/background/cgroup.procs",
    "/dev/cpuctl/l-background/cgroup.procs",
    "/dev/cpuctl/restricted-background/cgroup.procs",
    "/dev/cpuctl/log/cgroup.procs",
];

const FG_CGROUPS: &[&str] = &[
    "/dev/cpuctl/top-app/cgroup.procs",
    "/dev/cpuctl/foreground/cgroup.procs",
    "/dev/cpuctl/display/cgroup.procs",
    "/dev/cpuctl/touch/cgroup.procs",
    "/dev/cpuctl/camera-daemon/cgroup.procs",
];

/// Comm substrings that must NEVER receive elevated timer slack (realtime/IM/VPN/audio/system).
const EXEMPT_COMM_SUBSTRS: &[&str] = &[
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
    "timer",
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
    "slack",
    "chaos",
    "cache_ext",
    "io_prefetch",
    "adbd",
    "logd",
];

fn is_comm_exempt(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    EXEMPT_COMM_SUBSTRS.iter().any(|pat| lower.contains(pat))
}

/// Read full process name from `/proc/<pid>/cmdline` (argv[0], NUL-delimited),
/// falling back to `/proc/<pid>/comm` when cmdline is empty (kernel threads).
/// Prevents 15-byte `comm` truncation from missing exemptions such as
/// `com.tencent.mobileqq` (`encent.mobileqq`) or `org.telegram.messenger`.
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

fn write_pid_timerslack(pid: u32, slack_ns: u64) -> usize {
    let val = format!("{slack_ns}\n");
    let mut updated = 0usize;
    let task_dir = format!("/proc/{pid}/task");
    if let Ok(entries) = fs::read_dir(&task_dir) {
        for ent in entries.flatten() {
            if let Ok(tid_s) = ent.file_name().into_string() {
                // Linux procfs exposes per-thread timerslack_ns at /proc/<tid>/timerslack_ns
                // (not /proc/<pid>/task/<tid>/timerslack_ns).
                let p = format!("/proc/{tid_s}/timerslack_ns");
                if fs::write(&p, &val).is_ok() {
                    updated += 1;
                }
            }
        }
    }
    if updated == 0 {
        let main_path = format!("/proc/{pid}/timerslack_ns");
        if fs::write(&main_path, &val).is_ok() {
            updated += 1;
        }
    }
    updated
}

#[derive(Default)]
pub struct WakeupGovernor {
    managed_pids: HashMap<u32, u64>,
    fg_scratch: HashSet<u32>,
    bg_scratch: HashSet<u32>,
    last_scan_ns: u64,
    last_fg_check_ns: u64,
    last_lpm_change_ns: u64,
    lpm_pred_disabled: Option<bool>,
    last_screen_on: Option<bool>,
    lpm_avail: bool,
    was_paused: bool,
    total_coalesced_threads: u64,
    total_restored_pids: u64,
}

impl WakeupGovernor {
    pub fn new() -> Self {
        Self {
            lpm_avail: Path::new(LPM_PRED_PATH).exists(),
            ..Default::default()
        }
    }

    /// Run one lightweight tick from `chaos guard` (100ms-500ms cadence).
    pub fn step(
        &mut self,
        now_ns: u64,
        screen_on: bool,
        frame_active: bool,
        is_game: bool,
        busy_cores: f64,
    ) {
        let paused = Path::new(CHAOS_M15_PAUSE_FILE).exists();
        if paused {
            if !self.was_paused {
                self.restore_all();
                self.was_paused = true;
                self.write_status(false, screen_on);
            }
            return;
        }
        self.was_paused = false;

        // 1. Dynamic qcom_lpm prediction_disabled gate (kills 214Hz histtimer_fn in calm/idle).
        let mut lpm_changed = false;
        if self.lpm_avail {
            let want_disable = !screen_on || (!is_game && !frame_active && busy_cores < 1.35);
            let cur = self.lpm_pred_disabled;
            let hold_ok = cur.is_none()
                || self.last_lpm_change_ns == 0
                || now_ns.saturating_sub(self.last_lpm_change_ns) >= LPM_HOLD_NS;
            if cur != Some(want_disable) && hold_ok {
                let v = if want_disable { "1\n" } else { "0\n" };
                if fs::write(LPM_PRED_PATH, v).is_ok() {
                    self.lpm_pred_disabled = Some(want_disable);
                    self.last_lpm_change_ns = now_ns;
                    lpm_changed = true;
                }
            }
        }

        // 2. Fast 1s foreground restoration: if a managed background app just entered top-app,
        //    restore its 50us timerslack within <=1s instead of waiting up to 10s.
        let screen_woke = self.last_screen_on == Some(false) && screen_on;
        self.last_screen_on = Some(screen_on);
        if screen_on
            && !self.managed_pids.is_empty()
            && (screen_woke || now_ns.saturating_sub(self.last_fg_check_ns) >= 1_000_000_000)
        {
            self.last_fg_check_ns = now_ns;
            read_cgroup_pids(FG_CGROUPS, &mut self.fg_scratch);
            let mut promoted = Vec::new();
            for &pid in self.managed_pids.keys() {
                if self.fg_scratch.contains(&pid) {
                    promoted.push(pid);
                }
            }
            if !promoted.is_empty() {
                for pid in promoted {
                    self.managed_pids.remove(&pid);
                    if Path::new(&format!("/proc/{pid}")).exists() {
                        let _ = write_pid_timerslack(pid, SLACK_DEFAULT_NS);
                        self.total_restored_pids = self.total_restored_pids.saturating_add(1);
                    }
                }
                self.write_status(true, screen_on);
            }
        }

        // 3. Background timerslack coalescing scan (every 10s screen-on, 30s screen-off,
        //    plus immediate refresh on screen-off -> screen-on wake transition).
        let interval_ns = if screen_on { 10_000_000_000 } else { 30_000_000_000 };
        if !screen_woke
            && self.last_scan_ns != 0
            && now_ns.saturating_sub(self.last_scan_ns) < interval_ns
        {
            if lpm_changed {
                self.write_status(true, screen_on);
            }
            return;
        }
        self.last_scan_ns = now_ns;

        let target_slack = if screen_on {
            SLACK_BG_SCREEN_ON_NS
        } else {
            SLACK_BG_SCREEN_OFF_NS
        };

        read_cgroup_pids(FG_CGROUPS, &mut self.fg_scratch);
        read_cgroup_pids(BG_CGROUPS, &mut self.bg_scratch);

        // Immediately restore any managed PID that promoted to foreground or exited bg.
        let mut to_restore = Vec::new();
        for &pid in self.managed_pids.keys() {
            if self.fg_scratch.contains(&pid) || !self.bg_scratch.contains(&pid) {
                to_restore.push(pid);
            }
        }
        for pid in to_restore {
            self.managed_pids.remove(&pid);
            if Path::new(&format!("/proc/{pid}")).exists() {
                let _ = write_pid_timerslack(pid, SLACK_DEFAULT_NS);
                self.total_restored_pids = self.total_restored_pids.saturating_add(1);
            }
        }

        // Apply coalesced timerslack to eligible background PIDs (only when target changed).
        let bg_list: Vec<u32> = self.bg_scratch.iter().copied().collect();
        for pid in bg_list {
            if self.fg_scratch.contains(&pid) {
                continue;
            }
            if self.managed_pids.get(&pid) == Some(&target_slack) {
                continue;
            }
            let Some(proc_name) = read_proc_name(pid) else {
                continue;
            };
            if is_comm_exempt(&proc_name) {
                continue;
            }
            let n = write_pid_timerslack(pid, target_slack);
            if n > 0 {
                self.managed_pids.insert(pid, target_slack);
                self.total_coalesced_threads = self.total_coalesced_threads.saturating_add(n as u64);
            }
        }

        self.write_status(true, screen_on);
    }

    pub fn restore_all(&mut self) {
        if self.lpm_avail && self.lpm_pred_disabled == Some(true) {
            let _ = fs::write(LPM_PRED_PATH, "0\n");
            self.lpm_pred_disabled = Some(false);
        }
        self.last_lpm_change_ns = 0;
        self.last_scan_ns = 0;
        let pids: Vec<u32> = self.managed_pids.drain().map(|(p, _)| p).collect();
        for pid in pids {
            let _ = write_pid_timerslack(pid, SLACK_DEFAULT_NS);
            self.total_restored_pids = self.total_restored_pids.saturating_add(1);
        }
    }

    fn write_status(&self, enabled: bool, screen_on: bool) {
        let slack_ms = if !enabled {
            0
        } else if screen_on {
            SLACK_BG_SCREEN_ON_NS / 1_000_000
        } else {
            SLACK_BG_SCREEN_OFF_NS / 1_000_000
        };
        let pred_dis = match self.lpm_pred_disabled {
            Some(true) => "1",
            Some(false) => "0",
            None => "na",
        };
        let line = format!(
            "m15={} lpm_pred_dis={} bg_procs={} target_slack_ms={} coalesced_tids={} restored_pids={}\n",
            enabled,
            pred_dis,
            self.managed_pids.len(),
            slack_ms,
            self.total_coalesced_threads,
            self.total_restored_pids,
        );
        let tmp = format!("{CHAOS_M15_STATUS_FILE}.tmp");
        if fs::write(&tmp, line).is_ok() {
            let _ = fs::rename(&tmp, CHAOS_M15_STATUS_FILE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_m15_exempt_comms_protected() {
        assert!(is_comm_exempt("system_server\n"));
        assert!(is_comm_exempt("com.tencent.mm"));
        assert!(is_comm_exempt("com.tencent.mobileqq"));
        assert!(is_comm_exempt("org.telegram.messenger"));
        assert!(is_comm_exempt("com.wireguard.android"));
        assert!(is_comm_exempt("nekohasekai.sfa"));
        assert!(is_comm_exempt("AudioFlinger"));
        assert!(is_comm_exempt("chaos"));
        assert!(is_comm_exempt(""));
        assert!(!is_comm_exempt("com.microsoft.appmanager"));
        assert!(!is_comm_exempt("update_engine"));
        assert!(!is_comm_exempt("statsd"));
    }
}
