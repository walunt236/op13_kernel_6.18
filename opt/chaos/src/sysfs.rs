use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use crate::abi::kill;

pub const CHAOS_ORIG_DIR: &str = "/data/adb/chaos/orig";
pub const CHAOS_GUARD_PID: &str = "/data/adb/chaos/guard.pid";
pub const CHAOS_GUARD_STATUS: &str = "/data/adb/chaos/guard.status";
pub const CHAOS_WALT_BUG_PATH: &str = "/proc/sys/walt/panic_on_walt_bug";
pub const CHAOS_GOV_AVAIL_PATH: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_available_governors";
pub const CHAOS_GOV_P0_PATH: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor";
pub const CHAOS_GOV_P6_PATH: &str = "/sys/devices/system/cpu/cpufreq/policy6/scaling_governor";

pub struct ConflictKnob {
    pub tag: &'static str,
    pub path: &'static str,
    pub target: Option<&'static str>,
    pub fallback_orig: &'static str,
    pub drain_after: bool,
    pub is_gov: bool,
}

pub const CONFLICT_KNOBS: &[ConflictKnob] = &[
    ConflictKnob { tag: "sched_assist", path: "/proc/oplus_scheduler/sched_assist/sched_assist_enabled", target: Some("0"), fallback_orig: "3", drain_after: false, is_gov: false },
    ConflictKnob { tag: "sched_ddl", path: "/proc/oplus_scheduler/sched_assist/sched_ddl_enabled", target: Some("0"), fallback_orig: "1", drain_after: false, is_gov: false },
    ConflictKnob { tag: "sched_group", path: "/proc/oplus_scheduler/sched_assist/sched_group_enabled", target: Some("0"), fallback_orig: "3", drain_after: true, is_gov: false },
    ConflictKnob { tag: "frame_boost", path: "/proc/sys/fbg/frame_boost_enabled", target: Some("0"), fallback_orig: "1", drain_after: false, is_gov: false },
    ConflictKnob { tag: "frame_boost_stage", path: "/proc/sys/fbg/frame_boost_stage_enabled", target: Some("0"), fallback_orig: "1", drain_after: false, is_gov: false },
    ConflictKnob { tag: "input_boost_ms", path: "/proc/sys/walt/input_boost/input_boost_ms", target: Some("0"), fallback_orig: "100", drain_after: false, is_gov: false },
    ConflictKnob { tag: "input_boost_freq", path: "/proc/sys/walt/input_boost/input_boost_freq", target: Some("0 0 0 0 0 0 0 0"), fallback_orig: "748800 0 0 0 0 0 0 0", drain_after: false, is_gov: false },
    ConflictKnob { tag: "core_ctl0", path: "/sys/devices/system/cpu/cpu0/core_ctl/enable", target: Some("0"), fallback_orig: "1", drain_after: false, is_gov: false },
    ConflictKnob { tag: "core_ctl6", path: "/sys/devices/system/cpu/cpu6/core_ctl/enable", target: Some("0"), fallback_orig: "1", drain_after: false, is_gov: false },
    ConflictKnob { tag: "bouncing", path: "/sys/module/cpufreq_bouncing/parameters/enable", target: Some("0"), fallback_orig: "1", drain_after: false, is_gov: false },
    ConflictKnob { tag: "gov0", path: CHAOS_GOV_P0_PATH, target: None, fallback_orig: "walt", drain_after: false, is_gov: true },
    ConflictKnob { tag: "gov6", path: CHAOS_GOV_P6_PATH, target: None, fallback_orig: "walt", drain_after: false, is_gov: true },
    // Asymmetric cpufreq_chaos limits: C0 1000/3000us, C1 1500/0us (no C1 NOHZ latch)
    ConflictKnob { tag: "chaos_up0", path: "/sys/devices/system/cpu/cpufreq/policy0/chaos/up_rate_limit_us", target: Some("1000"), fallback_orig: "500", drain_after: false, is_gov: true },
    ConflictKnob { tag: "chaos_dn0", path: "/sys/devices/system/cpu/cpufreq/policy0/chaos/down_rate_limit_us", target: Some("3000"), fallback_orig: "4000", drain_after: false, is_gov: true },
    ConflictKnob { tag: "chaos_up6", path: "/sys/devices/system/cpu/cpufreq/policy6/chaos/up_rate_limit_us", target: Some("1500"), fallback_orig: "500", drain_after: false, is_gov: true },
    ConflictKnob { tag: "chaos_dn6", path: "/sys/devices/system/cpu/cpufreq/policy6/chaos/down_rate_limit_us", target: Some("0"), fallback_orig: "4000", drain_after: false, is_gov: true },
];

pub fn ensure_state_dirs() {
    let _ = fs::create_dir_all(CHAOS_ORIG_DIR);
}

pub fn write_sysfs(path: &str, val: &str) -> io::Result<()> {
    if let Ok(meta) = fs::metadata(path) {
        let mode = meta.permissions().mode();
        if (mode & 0o200) == 0 {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode((mode & 0o777) | 0o200));
        }
    }
    let f = match OpenOptions::new().write(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o644));
            OpenOptions::new().write(true).open(path)?
        }
        Err(e) => return Err(e),
    };
    let mut f = f;
    f.write_all(val.as_bytes())
}

pub fn read_sysfs(path: &str) -> io::Result<String> {
    let s = fs::read_to_string(path)?;
    Ok(s.trim_end_matches(['\n', '\r', ' ', '\t']).to_owned())
}

pub fn read_u64_sysfs(path: &str) -> Option<u64> {
    read_sysfs(path).ok()?.trim().parse::<u64>().ok()
}

pub fn normalize_knob_val(raw: &str) -> String {
    let s = raw.strip_prefix("enabled=").unwrap_or(raw);
    let mut out = String::new();
    for tok in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(tok);
    }
    out
}

pub fn write_text_file(path: &str, val: &str) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(val.as_bytes())
}

pub fn has_word(haystack: &str, word: &str) -> bool {
    haystack.split_whitespace().any(|w| w == word)
}

pub fn select_target_governor() -> &'static str {
    if read_sysfs(CHAOS_GOV_AVAIL_PATH).is_ok_and(|avail| has_word(&avail, "chaos")) {
        "chaos"
    } else {
        "schedutil"
    }
}

pub fn select_fallback_governor_from_avail(avail: &str) -> &'static str {
    if has_word(avail, "walt") {
        "walt"
    } else {
        "schedutil"
    }
}

pub fn select_fallback_governor() -> &'static str {
    read_sysfs(CHAOS_GOV_AVAIL_PATH)
        .map(|avail| select_fallback_governor_from_avail(&avail))
        .unwrap_or("schedutil")
}

fn orig_path(tag: &str) -> String {
    format!("{CHAOS_ORIG_DIR}/{tag}")
}

/// Returns `Ok(true)` if WALT's `panic_on_walt_bug` sysctl is present and backed up,
/// or `Ok(false)` on WALT-free kernels (M17+).
pub fn save_walt_bug_original() -> Result<bool, String> {
    let orig = match read_sysfs(CHAOS_WALT_BUG_PATH) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("chaos: read {CHAOS_WALT_BUG_PATH} failed: {e}")),
    };
    if orig.is_empty() {
        return Err(format!("chaos: {CHAOS_WALT_BUG_PATH} is empty; refusing to disarm"));
    }
    ensure_state_dirs();
    let bp = orig_path("panic_on_walt_bug");
    write_text_file(&bp, &orig).map_err(|e| format!("chaos: write {bp} failed: {e}"))?;
    Ok(true)
}

pub fn restore_walt_bug_original() {
    let bp = orig_path("panic_on_walt_bug");
    if Path::new(CHAOS_WALT_BUG_PATH).exists() {
        if let Ok(orig) = read_sysfs(&bp) {
            if !orig.is_empty() {
                if let Err(e) = write_sysfs(CHAOS_WALT_BUG_PATH, &orig) {
                    eprintln!("chaos: restore {CHAOS_WALT_BUG_PATH} to '{orig}' failed: {e}");
                }
            }
        }
    }
    let _ = fs::remove_file(&bp);
}

pub fn kernel_has_native_chaos_gate() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| {
        let Ok(f) = File::open("/proc/kallsyms") else { return false };
        for line in BufReader::new(f).lines().map_while(Result::ok) {
            if line.ends_with(" chaos_vendor_task_hint_fn")
                || line.contains(" chaos_vendor_task_hint_fn\t")
            {
                return true;
            }
        }
        false
    })
}

fn save_conflict_originals(gov_only: bool) {
    ensure_state_dirs();
    for k in CONFLICT_KNOBS {
        if gov_only && !k.is_gov {
            continue;
        }
        let bp = orig_path(k.tag);
        if Path::new(&bp).exists() {
            continue;
        }
        if let Ok(raw) = read_sysfs(k.path) {
            let norm = normalize_knob_val(&raw);
            if !norm.is_empty() {
                let _ = write_text_file(&bp, &norm);
            }
        }
    }
}

pub fn isolate_oppo_conflicts(gov_only: bool) -> (&'static str, usize) {
    let gov = select_target_governor();
    let mut touched = 0usize;
    save_conflict_originals(gov_only);

    for k in CONFLICT_KNOBS {
        if gov_only && !k.is_gov {
            continue;
        }
        let want = k.target.unwrap_or(gov);
        if k.tag.starts_with("chaos_") {
            if gov != "chaos" {
                continue;
            }
            let bp = orig_path(k.tag);
            if !Path::new(&bp).exists() {
                if let Ok(raw) = read_sysfs(k.path) {
                    let norm = normalize_knob_val(&raw);
                    if !norm.is_empty() {
                        let _ = write_text_file(&bp, &norm);
                    }
                }
            }
        }
        if write_sysfs(k.path, want).is_ok() {
            touched += 1;
            if k.drain_after {
                thread::sleep(Duration::from_millis(80));
            }
        }
    }
    (gov, touched)
}

pub fn restore_oppo_conflicts() -> usize {
    let gov_only = kernel_has_native_chaos_gate();
    let fallback_gov = select_fallback_governor();
    let mut restored = 0usize;

    for k in CONFLICT_KNOBS.iter().rev() {
        let bp = orig_path(k.tag);
        let saved = read_sysfs(&bp).ok().filter(|s| !s.is_empty());
        if gov_only && !k.is_gov && saved.is_none() {
            continue;
        }
        let val = if k.tag == "gov0" || k.tag == "gov6" {
            match saved.as_deref() {
                Some("walt") if fallback_gov != "walt" => fallback_gov,
                Some(v) => v,
                None => fallback_gov,
            }
        } else {
            saved.as_deref().unwrap_or(k.fallback_orig)
        };
        if Path::new(k.path).exists() && write_sysfs(k.path, val).is_ok() {
            restored += 1;
        }
        let _ = fs::remove_file(&bp);
    }
    restored
}

pub const CHAOS_NET_GRO_IFACES: &[&str] = &["wlan0", "rmnet_ipa0"];
pub const CHAOS_NET_GRO_TIMEOUT_NS: &str = "20000";
pub const CHAOS_NET_GRO_DEFER_IRQS: &str = "1";

/// M31 adaptive hardware-paced GRO micro-coalescing (20us / 1 deferred hard IRQ).
/// Returns number of sysfs knobs updated (skips unchanged values for zero churn).
pub fn apply_net_gro_coalesce(enable: bool) -> usize {
    let want_defer = if enable { CHAOS_NET_GRO_DEFER_IRQS } else { "0" };
    let want_timeout = if enable { CHAOS_NET_GRO_TIMEOUT_NS } else { "0" };
    let mut updated = 0usize;
    for iface in CHAOS_NET_GRO_IFACES {
        let base = format!("/sys/class/net/{iface}");
        if !Path::new(&base).exists() {
            continue;
        }
        let p_defer = format!("{base}/napi_defer_hard_irqs");
        let p_timeout = format!("{base}/gro_flush_timeout");
        if read_sysfs(&p_defer).is_ok_and(|cur| cur != want_defer)
            && write_sysfs(&p_defer, want_defer).is_ok()
        {
            updated += 1;
        }
        if read_sysfs(&p_timeout).is_ok_and(|cur| cur != want_timeout)
            && write_sysfs(&p_timeout, want_timeout).is_ok()
        {
            updated += 1;
        }
    }
    updated
}

pub fn format_net_gro_status() -> Option<String> {
    let mut parts = Vec::new();
    for iface in CHAOS_NET_GRO_IFACES {
        let base = format!("/sys/class/net/{iface}");
        let Ok(d) = read_sysfs(&format!("{base}/napi_defer_hard_irqs")) else { continue };
        let Ok(t) = read_sysfs(&format!("{base}/gro_flush_timeout")) else { continue };
        parts.push(format!("{iface}:{d}/{t}ns"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

pub fn enforce_conflicts_once(gov: &str, gov_only: bool, per_knob: &mut [u64]) -> u64 {
    let mut fixed = 0u64;
    for (i, k) in CONFLICT_KNOBS.iter().enumerate() {
        if gov_only && !k.is_gov {
            continue;
        }
        if k.tag.starts_with("chaos_") && gov != "chaos" {
            continue;
        }
        let want = k.target.unwrap_or(gov);
        let Ok(raw) = read_sysfs(k.path) else { continue };
        if normalize_knob_val(&raw) != want && write_sysfs(k.path, want).is_ok() {
            per_knob[i] += 1;
            fixed += 1;
        }
    }
    fixed
}

/// Dynamic zero-standby-tax hardware pulse guard owned by `chaos guard`:
/// - UFS 4.0 `auto_hibern8`: 50 ms screen-on (aligned with stock `clkgate_delay_ms=50`) to eliminate
///   5..50 ms random-read Hibern8 wake stalls; snaps back to 5 ms (`5000`) immediately on screen-off.
/// - Adreno 830 `bus_split` / `idle_timer`: locks GPU bus scaling (`bus_split=0`, `idle_timer=128`)
///   exclusively during `REGIME_GAME`; restores stock (`bus_split=1`, `idle_timer=64`) on exit.
/// - M39 Xkernel `/proc/chaos_xconst`: drives single-instruction ARM64 dynamic perf-consts on
///   regime changes (zero-op when running on kernels without `/proc/chaos_xconst`).
pub struct HardwarePulseGuard {
    ufs_hibern8_path: Option<String>,
    gpu_bus_split_path: Option<String>,
    gpu_idle_timer_path: Option<String>,
    has_xconst: bool,
    last_screen_on: Option<bool>,
    last_is_game: Option<bool>,
    last_xconst_regime: Option<&'static str>,
}

pub fn hw_pulse_targets(screen_on: bool, is_game: bool) -> (&'static str, &'static str, &'static str) {
    let ufs_h8 = if screen_on { "50000" } else { "5000" };
    let (bus_split, idle_timer) = if is_game { ("0", "128") } else { ("1", "64") };
    (ufs_h8, bus_split, idle_timer)
}

pub fn xconst_regime_name(regime_id: u16) -> &'static str {
    match regime_id {
        0 => "idle",    // REGIME_IDLE
        4 => "memwall", // REGIME_MEMWALL
        5 => "game",    // REGIME_GAME
        _ => "ui",      // REGIME_UI / MIXED / COMPUTE / THERMAL
    }
}

impl HardwarePulseGuard {
    pub fn discover() -> Self {
        let mut ufs_hibern8_path = None;
        if let Ok(rd) = fs::read_dir("/sys/devices/platform/soc") {
            for ent in rd.flatten() {
                let name = ent.file_name();
                if name.to_string_lossy().ends_with(".ufshc") {
                    let p = ent.path().join("auto_hibern8");
                    if p.exists() {
                        ufs_hibern8_path = Some(p.to_string_lossy().into_owned());
                        break;
                    }
                }
            }
        }
        let gpu_bus_split_path = if Path::new("/sys/class/kgsl/kgsl-3d0/bus_split").exists() {
            Some("/sys/class/kgsl/kgsl-3d0/bus_split".to_string())
        } else {
            None
        };
        let gpu_idle_timer_path = if Path::new("/sys/class/kgsl/kgsl-3d0/idle_timer").exists() {
            Some("/sys/class/kgsl/kgsl-3d0/idle_timer".to_string())
        } else {
            None
        };
        Self {
            ufs_hibern8_path,
            gpu_bus_split_path,
            gpu_idle_timer_path,
            has_xconst: Path::new("/proc/chaos_xconst").exists(),
            last_screen_on: None,
            last_is_game: None,
            last_xconst_regime: None,
        }
    }

    pub fn step(&mut self, screen_on: bool, is_game: bool, regime_id: u16) {
        let (ufs_h8, bus_split, idle_timer) = hw_pulse_targets(screen_on, is_game);
        if self.last_screen_on != Some(screen_on) {
            if let Some(ref p) = self.ufs_hibern8_path {
                let _ = write_sysfs(p, ufs_h8);
            }
            self.last_screen_on = Some(screen_on);
        }
        if self.last_is_game != Some(is_game) {
            if let Some(ref p) = self.gpu_bus_split_path {
                let _ = write_sysfs(p, bus_split);
            }
            if let Some(ref p) = self.gpu_idle_timer_path {
                let _ = write_sysfs(p, idle_timer);
            }
            self.last_is_game = Some(is_game);
        }
        if self.has_xconst {
            let xr = xconst_regime_name(regime_id);
            if self.last_xconst_regime != Some(xr) {
                let _ = write_sysfs("/proc/chaos_xconst", &format!("regime {xr}"));
                self.last_xconst_regime = Some(xr);
            }
        }
    }

    pub fn restore_all(&mut self) {
        if let Some(ref p) = self.ufs_hibern8_path {
            let _ = write_sysfs(p, "5000");
        }
        if let Some(ref p) = self.gpu_bus_split_path {
            let _ = write_sysfs(p, "1");
        }
        if let Some(ref p) = self.gpu_idle_timer_path {
            let _ = write_sysfs(p, "64");
        }
        if self.has_xconst {
            let _ = write_sysfs("/proc/chaos_xconst", "regime ui");
        }
        self.last_screen_on = None;
        self.last_is_game = None;
        self.last_xconst_regime = None;
    }
}

pub fn write_guard_status(total: u64, gpu_unclamps: u64, per_knob: &[u64]) {
    let mut buf = format!(
        "pid={} fixes_total={total} gpu_unclamps={gpu_unclamps}",
        std::process::id()
    );
    for (i, &cnt) in per_knob.iter().enumerate() {
        if cnt > 0 {
            buf.push_str(&format!(" {}={cnt}", CONFLICT_KNOBS[i].tag));
        }
    }
    buf.push('\n');
    let _ = write_text_file(CHAOS_GUARD_STATUS, &buf);
}

pub fn read_guard_pid() -> Option<i32> {
    let s = read_sysfs(CHAOS_GUARD_PID).ok()?;
    let pid: i32 = s.trim().parse().ok()?;
    if pid <= 1 {
        return None;
    }
    if unsafe { kill(pid, 0) } != 0 {
        let _ = fs::remove_file(CHAOS_GUARD_PID);
        return None;
    }
    Some(pid)
}

pub fn wait_sched_ext_disabled() -> bool {
    let mut last_state = String::from("unknown");
    let mut last_err: Option<io::Error> = None;

    for _ in 0..250 {
        match read_sysfs("/sys/kernel/sched_ext/state") {
            Ok(st) => {
                if st == "disabled" {
                    return true;
                }
                last_state = st;
                last_err = None;
            }
            Err(e) => last_err = Some(e),
        }
        thread::sleep(Duration::from_millis(20));
    }
    if let Some(e) = last_err {
        eprintln!("chaos: timeout waiting for sched_ext disabled (state read: {e})");
    } else {
        eprintln!("chaos: timeout waiting for sched_ext disabled (state={last_state} after 5000 ms)");
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_governor_handles_walt_free_and_walt_kernels() {
        assert_eq!(
            select_fallback_governor_from_avail("conservative powersave performance chaos schedutil"),
            "schedutil"
        );
        assert_eq!(
            select_fallback_governor_from_avail("walt conservative powersave performance chaos schedutil"),
            "walt"
        );
        assert_eq!(select_fallback_governor_from_avail(""), "schedutil");
    }

    #[test]
    fn walt_bug_absent_is_non_fatal() {
        // Host Linux lacks /proc/sys/walt/panic_on_walt_bug -> must return Ok(false).
        if !Path::new(CHAOS_WALT_BUG_PATH).exists() {
            assert_eq!(save_walt_bug_original(), Ok(false));
        }
    }

    #[test]
    fn hw_pulse_guard_targets_protect_standby_and_unlock_game() {
        assert_eq!(hw_pulse_targets(false, false), ("5000", "1", "64"));
        assert_eq!(hw_pulse_targets(true, false), ("50000", "1", "64"));
        assert_eq!(hw_pulse_targets(true, true), ("50000", "0", "128"));
        assert_eq!(xconst_regime_name(0), "idle");
        assert_eq!(xconst_regime_name(1), "ui");
        assert_eq!(xconst_regime_name(4), "memwall");
        assert_eq!(xconst_regime_name(5), "game");
    }
}
