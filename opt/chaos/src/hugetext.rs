//! M35: Zero-Kernel-Risk 2MB PMD Huge-Text Collapse (`process_madvise(MADV_COLLAPSE)`).
//!
//! Uses Linux 6.18 `CONFIG_READ_ONLY_THP_FOR_FS=y` + `process_madvise(MADV_COLLAPSE)` to
//! promote large 2 MiB-aligned `r-xp` file-backed code segments (game engines `libUE4.so` /
//! `libil2cpp.so` / `libunity.so`, ART `.odex`/`.oat`/`libart.so`, `surfaceflinger`,
//! `system_server`) into 2 MiB PMD hardware hugepages, slashing Oryon-1 iTLB misses.

use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::{self, File};
use std::os::unix::io::AsRawFd;
use std::path::Path;

use crate::abi::{close, syscall};
use crate::sysfs::{read_sysfs, write_text_file};

pub const CHAOS_M35_STATUS_FILE: &str = "/data/adb/chaos/m35_hugetext.status";
pub const CHAOS_M35_PAUSE_FILE: &str = "/data/adb/chaos/m35_hugetext.pause";

pub const PMD_SIZE: u64 = 2 * 1024 * 1024;
pub const PMD_MASK: u64 = PMD_SIZE - 1;
const MIN_MEM_AVAIL_KB: u64 = 1_500_000; // Require >= 1.5 GiB MemAvailable
const PIN_LOCK_MIN_AVAIL_KB: u64 = 3_000_000; // Lock core ~67 MiB hot text only when >= 3.0 GiB free
const PIN_UNLOCK_BELOW_KB: u64 = 2_000_000; // Auto-release immediately below 2.0 GiB free (zero OOM risk)
const PIN_MAX_TOTAL_BYTES: usize = 96 * 1024 * 1024; // Hard 96 MiB ceiling (~0.6% of 16 GiB RAM)
const SCAN_INTERVAL_NS: u64 = 10_000_000_000; // Scan every 10s when screen is on
const MAX_PMDS_PER_TICK: u64 = 16; // At most 32 MiB collapsed per 10s tick
const MAX_PMDS_PER_VMA: u64 = 32; // Cap single VMA slice to 64 MiB per pass
const MAX_CACHE_ENTRIES: usize = 2048; // 2048 * 2 MiB = 4 GiB of tracked PMDs

/// Core system/UI/ART hot code (~67 MiB total on OnePlus 13) pinned in page cache while RAM >= 3 GiB
/// so returning from 6-8 GiB games to Home/WeChat suffers 0 major page faults on framework/UI code.
const HOT_TEXT_PIN_FILES: &[&str] = &[
    "/data/misc/apexdata/com.android.art/dalvik-cache/arm64/boot.oat",
    "/data/misc/apexdata/com.android.art/dalvik-cache/arm64/system@framework@services.jar@classes.odex",
    "/apex/com.android.art/lib64/libart.so",
    "/system/lib64/libhwui.so",
    "/system/bin/surfaceflinger",
];

const PROT_READ: i32 = 1;
const MAP_SHARED: i32 = 1;

extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
    fn mlock(addr: *const c_void, len: usize) -> i32;
    fn munlock(addr: *const c_void, len: usize) -> i32;
}

/// Pure hysteresis decision for dynamic hot-text `mlock` pinning.
pub fn decide_hot_pin_action(avail_kb: u64, currently_pinned: bool) -> bool {
    if currently_pinned {
        avail_kb >= PIN_UNLOCK_BELOW_KB
    } else {
        avail_kb >= PIN_LOCK_MIN_AVAIL_KB
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const SYS_PIDFD_OPEN: isize = 434;
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const SYS_PROCESS_MADVISE: isize = 440;
const MADV_COLLAPSE: isize = 25;

#[repr(C)]
struct Iovec {
    iov_base: *mut c_void,
    iov_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HugeTextRange {
    pub start: u64,
    pub len: u64,
    pub path: String,
}

/// Returns true if a `/proc/<pid>/maps` pathname is a high-value executable code backing file.
pub fn is_eligible_code_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('[') || path.starts_with("/dev/") || path.starts_with("/memfd:") {
        return false;
    }
    if path.ends_with(" (deleted)") {
        return false;
    }
    path.ends_with(".so")
        || path.ends_with(".odex")
        || path.ends_with(".oat")
        || path.ends_with(".apk")
        || path.starts_with("/system/bin/")
        || path.starts_with("/system_ext/bin/")
        || path.starts_with("/vendor/bin/")
        || path.starts_with("/apex/")
}

/// Parse `/proc/<pid>/maps` and extract 2 MiB-PMD-aligned executable `r-xp` slices
/// that satisfy `collapse_file()`'s `((vma_start - file_off) & PMD_MASK) == 0` invariant.
pub fn select_hugetext_ranges(maps_text: &str) -> Vec<HugeTextRange> {
    let mut out = Vec::new();
    for line in maps_text.lines() {
        let mut parts = line.split_whitespace();
        let addr_range = match parts.next() {
            Some(s) => s,
            None => continue,
        };
        let perms = match parts.next() {
            Some(s) => s,
            None => continue,
        };
        if perms != "r-xp" {
            continue;
        }
        let off_hex = match parts.next() {
            Some(s) => s,
            None => continue,
        };
        let _dev = parts.next();
        let _inode = parts.next();
        // Extract everything from the 6th whitespace-separated token to EOL without substring collision.
        let path = {
            let mut rest = line;
            let mut ok = true;
            for _ in 0..5 {
                rest = rest.trim_start();
                match rest.find(char::is_whitespace) {
                    Some(i) => rest = &rest[i..],
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                continue;
            }
            rest.trim()
        };
        if !is_eligible_code_path(path) {
            continue;
        }

        let (start_hex, end_hex) = match addr_range.split_once('-') {
            Some(p) => p,
            None => continue,
        };
        let start = match u64::from_str_radix(start_hex, 16) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let end = match u64::from_str_radix(end_hex, 16) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let file_off = match u64::from_str_radix(off_hex, 16) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if end <= start || (end - start) < PMD_SIZE {
            continue;
        }
        // Kernel `collapse_file` requires virtual address and file offset to be congruent mod 2 MiB.
        if (start.wrapping_sub(file_off) & PMD_MASK) != 0 {
            continue;
        }
        let aligned_start = (start.saturating_add(PMD_MASK)) & !PMD_MASK;
        let aligned_end = end & !PMD_MASK;
        if aligned_end <= aligned_start {
            continue;
        }
        let len = (aligned_end - aligned_start).min(MAX_PMDS_PER_VMA * PMD_SIZE);
        out.push(HugeTextRange {
            start: aligned_start,
            len,
            path: path.to_string(),
        });
    }
    out
}

/// Parse `MemAvailable:` in kB from `/proc/meminfo` text.
pub fn parse_mem_available_kb(meminfo: &str) -> u64 {
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            if let Some(tok) = rest.split_whitespace().next() {
                return tok.parse().unwrap_or(0);
            }
        }
    }
    0
}

fn thp_supported() -> bool {
    read_sysfs("/sys/kernel/mm/transparent_hugepage/enabled")
        .map(|s| s.contains("[always]") || s.contains("[madvise]"))
        .unwrap_or(false)
}

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
fn collapse_remote_range(pid: i32, start: u64, len: u64) -> Result<usize, i32> {
    let pidfd = unsafe { syscall(SYS_PIDFD_OPEN, pid as isize, 0isize) } as i32;
    if pidfd < 0 {
        return Err(-1);
    }
    let iov = Iovec {
        iov_base: start as *mut c_void,
        iov_len: len as usize,
    };
    let rc = unsafe {
        syscall(
            SYS_PROCESS_MADVISE,
            pidfd as isize,
            (&iov as *const Iovec) as isize,
            1isize,
            MADV_COLLAPSE,
            0isize,
        )
    };
    unsafe {
        close(pidfd);
    }
    if rc < 0 {
        Err(rc as i32)
    } else {
        Ok(rc as usize)
    }
}

#[cfg(not(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64"))))]
fn collapse_remote_range(_pid: i32, _start: u64, _len: u64) -> Result<usize, i32> {
    Err(-38)
}

fn discover_target_pids() -> Vec<i32> {
    let mut pids = Vec::new();
    let mut seen = HashSet::new();

    // 1. Foreground top-app processes (games, active UI apps)
    for cgroup_path in &[
        "/dev/cpuset/top-app/cgroup.procs",
        "/dev/cpuset/top-app/tasks",
    ] {
        if let Ok(txt) = fs::read_to_string(cgroup_path) {
            for tok in txt.split_whitespace() {
                if let Ok(pid) = tok.parse::<i32>() {
                    if pid > 1 && seen.insert(pid) {
                        pids.push(pid);
                    }
                }
            }
            if !pids.is_empty() {
                break;
            }
        }
    }

    // 2. Always include core compositor & system framework (surfaceflinger, system_server)
    if let Ok(rd) = fs::read_dir("/proc") {
        for ent in rd.flatten() {
            let name = ent.file_name();
            let s = name.to_string_lossy();
            let pid = match s.parse::<i32>() {
                Ok(v) if v > 1 => v,
                _ => continue,
            };
            if seen.contains(&pid) {
                continue;
            }
            let comm_path = format!("/proc/{pid}/comm");
            if let Ok(comm) = fs::read_to_string(&comm_path) {
                let c = comm.trim();
                if c == "surfaceflinger" || c == "system_server" {
                    seen.insert(pid);
                    pids.push(pid);
                }
            }
        }
    }
    pids
}

/// Apply Huge-Text 2 MiB PMD collapse to a specific PID on demand (`chaos hugetext apply <pid>`).
pub fn apply_to_pid_once(pid: i32) -> (u64, u64, u64) {
    let maps = match fs::read_to_string(format!("/proc/{pid}/maps")) {
        Ok(s) => s,
        Err(_) => return (0, 0, 1),
    };
    let ranges = select_hugetext_ranges(&maps);
    let mut ok_vmas = 0u64;
    let mut ok_pmds = 0u64;
    let mut fails = 0u64;
    for r in ranges {
        match collapse_remote_range(pid, r.start, r.len) {
            Ok(bytes) if bytes > 0 => {
                ok_vmas += 1;
                ok_pmds += (bytes as u64) / PMD_SIZE;
            }
            Ok(_) => {}
            Err(_) => fails += 1,
        }
    }
    (ok_vmas, ok_pmds, fails)
}

/// Split an eligible VMA range into maximal contiguous un-attempted 2 MiB PMD chunks,
/// capped to `budget_pmds` total PMDs.
pub fn next_unattempted_chunks(
    pid: i32,
    range: &HugeTextRange,
    attempted: &HashSet<(i32, u64)>,
    budget_pmds: u64,
) -> Vec<(u64, u64)> {
    let mut chunks = Vec::new();
    let mut rem = budget_pmds;
    let total_pmds = range.len / PMD_SIZE;
    let mut idx = 0u64;
    while idx < total_pmds && rem > 0 {
        let addr = range.start + idx * PMD_SIZE;
        if attempted.contains(&(pid, addr)) {
            idx += 1;
            continue;
        }
        let run_start = addr;
        let mut run_pmds = 0u64;
        while idx < total_pmds && run_pmds < rem {
            let cur = range.start + idx * PMD_SIZE;
            if attempted.contains(&(pid, cur)) {
                break;
            }
            run_pmds += 1;
            idx += 1;
        }
        if run_pmds > 0 {
            chunks.push((run_start, run_pmds * PMD_SIZE));
            rem -= run_pmds;
        }
    }
    chunks
}

pub struct HugeTextController {
    pub thp_ready: bool,
    last_scan_ns: u64,
    collapsed: HashSet<(i32, u64)>,
    pinned_maps: Vec<(*mut c_void, usize)>,
    pub pinned_bytes: usize,
    pub procs_touched: u64,
    pub vmas_collapsed: u64,
    pub pmds_collapsed: u64,
    pub fails: u64,
}

impl HugeTextController {
    pub fn discover() -> Self {
        let ctl = Self {
            thp_ready: thp_supported(),
            last_scan_ns: 0,
            collapsed: HashSet::new(),
            pinned_maps: Vec::new(),
            pinned_bytes: 0,
            procs_touched: 0,
            vmas_collapsed: 0,
            pmds_collapsed: 0,
            fails: 0,
        };
        ctl.write_status(false);
        ctl
    }

    pub fn release_pins(&mut self) {
        for (ptr, len) in self.pinned_maps.drain(..) {
            unsafe {
                let _ = munlock(ptr as *const c_void, len);
                let _ = munmap(ptr, len);
            }
        }
        self.pinned_bytes = 0;
    }

    fn acquire_pins(&mut self) {
        if !self.pinned_maps.is_empty() {
            return;
        }
        let mut total = 0usize;
        for path in HOT_TEXT_PIN_FILES {
            let Ok(f) = File::open(path) else {
                continue;
            };
            let Ok(meta) = f.metadata() else {
                continue;
            };
            let len = meta.len() as usize;
            if len == 0 || total.saturating_add(len) > PIN_MAX_TOTAL_BYTES {
                continue;
            }
            let ptr = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    len,
                    PROT_READ,
                    MAP_SHARED,
                    f.as_raw_fd(),
                    0,
                )
            };
            if ptr.is_null() || ptr == (-1isize as *mut c_void) {
                continue;
            }
            if unsafe { mlock(ptr as *const c_void, len) } == 0 {
                self.pinned_maps.push((ptr, len));
                total += len;
            } else {
                unsafe {
                    let _ = munmap(ptr, len);
                }
            }
        }
        self.pinned_bytes = total;
    }

    fn update_hot_pins(&mut self, avail_kb: u64, paused: bool) {
        let want_pinned = !paused && decide_hot_pin_action(avail_kb, !self.pinned_maps.is_empty());
        if want_pinned {
            self.acquire_pins();
        } else if !self.pinned_maps.is_empty() {
            self.release_pins();
        }
    }

    pub fn write_status(&self, paused: bool) {
        let line = format!(
            "m35={} paused={} thp_fs={} procs={} vmas={} pmds={} collapsed_mb={} pinned_mb={} fails={}",
            self.thp_ready && !paused,
            paused,
            self.thp_ready,
            self.procs_touched,
            self.vmas_collapsed,
            self.pmds_collapsed,
            self.pmds_collapsed * 2,
            self.pinned_bytes / (1024 * 1024),
            self.fails,
        );
        let _ = write_text_file(CHAOS_M35_STATUS_FILE, &line);
    }

    pub fn step(&mut self, now_ns: u64, screen_on: bool) {
        let paused = Path::new(CHAOS_M35_PAUSE_FILE).exists();
        if paused && !self.pinned_maps.is_empty() {
            self.release_pins();
        }
        if !self.thp_ready || paused || !screen_on {
            if now_ns.saturating_sub(self.last_scan_ns) >= SCAN_INTERVAL_NS {
                self.last_scan_ns = now_ns;
                if !paused {
                    if let Ok(mi) = fs::read_to_string("/proc/meminfo") {
                        self.update_hot_pins(parse_mem_available_kb(&mi), paused);
                    }
                }
                self.write_status(paused);
            }
            return;
        }
        if self.last_scan_ns != 0 && now_ns.saturating_sub(self.last_scan_ns) < SCAN_INTERVAL_NS {
            return;
        }
        self.last_scan_ns = now_ns;

        // Check available RAM once for both dynamic hot-text mlock hysteresis and PMD collapse guard.
        if let Ok(mi) = fs::read_to_string("/proc/meminfo") {
            let avail_kb = parse_mem_available_kb(&mi);
            self.update_hot_pins(avail_kb, false);
            if avail_kb < MIN_MEM_AVAIL_KB {
                self.write_status(false);
                return;
            }
        }

        // Bound dedup cache size & prune dead PIDs
        if self.collapsed.len() > MAX_CACHE_ENTRIES {
            self.collapsed
                .retain(|(pid, _)| Path::new(&format!("/proc/{pid}")).exists());
            if self.collapsed.len() > MAX_CACHE_ENTRIES * 2 {
                self.collapsed.clear();
            }
        }

        let mut pmds_budget = MAX_PMDS_PER_TICK;
        for pid in discover_target_pids() {
            if pmds_budget == 0 {
                break;
            }
            let maps = match fs::read_to_string(format!("/proc/{pid}/maps")) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let mut touched_this_pid = false;
            for r in select_hugetext_ranges(&maps) {
                if pmds_budget == 0 {
                    break;
                }
                let chunks = next_unattempted_chunks(pid, &r, &self.collapsed, pmds_budget);
                let mut vma_ok = false;
                for (chunk_start, chunk_len) in chunks {
                    let chunk_pmds = chunk_len / PMD_SIZE;
                    for i in 0..chunk_pmds {
                        self.collapsed.insert((pid, chunk_start + i * PMD_SIZE));
                    }
                    match collapse_remote_range(pid, chunk_start, chunk_len) {
                        Ok(bytes) if bytes >= PMD_SIZE as usize => {
                            let n = (bytes as u64) / PMD_SIZE;
                            self.pmds_collapsed += n;
                            pmds_budget = pmds_budget.saturating_sub(n);
                            vma_ok = true;
                            touched_this_pid = true;
                        }
                        Ok(_) => {}
                        Err(_) => {
                            self.fails += 1;
                            pmds_budget = pmds_budget.saturating_sub(1);
                        }
                    }
                }
                if vma_ok {
                    self.vmas_collapsed += 1;
                }
            }
            if touched_this_pid {
                self.procs_touched += 1;
            }
        }

        self.write_status(false);
    }
}

impl Drop for HugeTextController {
    fn drop(&mut self) {
        self.release_pins();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_select_hugetext_exact_pmd_windows() {
        let sample_maps = "\
734ce32000-734d25a000 r-xp 00232000 fe:48 55 /apex/com.android.art/lib64/libart.so
734d25b000-734d4cb000 r-xp 0065b000 fe:48 55 /apex/com.android.art/lib64/libart.so
734e000000-734e400000 rw-p 00000000 00:00 0 [anon:libc_malloc]
7350001000-7350401000 r-xp 00000000 fe:48 99 /data/app/game/lib/arm64/libmisaligned.so
7360000000-7361000000 r-xp 00000000 fe:48 100 /data/app/game/lib/arm64/libUE4.so
7370000000-7370400000 r-xp 00000000 fe:48 101 /data/app/game/lib/arm64/libdeleted.so (deleted)
";
        let ranges = select_hugetext_ranges(sample_maps);
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].start, 0x734d000000);
        assert_eq!(ranges[0].len, PMD_SIZE);
        assert_eq!(ranges[1].start, 0x7360000000);
        assert_eq!(ranges[1].len, 8 * PMD_SIZE);
    }

    #[test]
    fn test_parse_mem_available_kb() {
        let mi = "MemTotal:       15600000 kB\nMemFree:         200000 kB\nMemAvailable:    6450123 kB\n";
        assert_eq!(parse_mem_available_kb(mi), 6_450_123);
    }

    #[test]
    fn test_chunked_multi_tick_budget() {
        let r = HugeTextRange {
            start: 0x7000_0000,
            len: 32 * PMD_SIZE, // 64 MiB libUE4.so
            path: "/data/app/game/libUE4.so".to_string(),
        };
        let mut attempted = HashSet::new();
        // Tick 1: budget 16 PMDs -> first 32 MiB
        let c1 = next_unattempted_chunks(1234, &r, &attempted, 16);
        assert_eq!(c1, vec![(0x7000_0000, 16 * PMD_SIZE)]);
        for i in 0..16u64 {
            attempted.insert((1234, 0x7000_0000 + i * PMD_SIZE));
        }
        // Tick 2: budget 16 PMDs -> remaining 32 MiB
        let c2 = next_unattempted_chunks(1234, &r, &attempted, 16);
        assert_eq!(c2, vec![(0x7000_0000 + 16 * PMD_SIZE, 16 * PMD_SIZE)]);
        for i in 16..32u64 {
            attempted.insert((1234, 0x7000_0000 + i * PMD_SIZE));
        }
        // Tick 3: fully collapsed -> empty
        assert!(next_unattempted_chunks(1234, &r, &attempted, 16).is_empty());
    }

    #[test]
    fn test_hot_text_pin_hysteresis_thresholds() {
        // Unpinned: requires >= 3.0 GiB MemAvailable to acquire ~67 MiB mlock pins.
        assert!(!decide_hot_pin_action(2_500_000, false));
        assert!(decide_hot_pin_action(3_000_000, false));
        // Already pinned: holds down to 2.0 GiB, auto-releases below 2.0 GiB (zero OOM risk).
        assert!(decide_hot_pin_action(2_500_000, true));
        assert!(decide_hot_pin_action(2_000_000, true));
        assert!(!decide_hot_pin_action(1_999_999, true));
    }
}
