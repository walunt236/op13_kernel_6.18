//! M14: Frame-Closed-Loop Kernel-to-Vulkan Hardware VRS Controller.
//!
//! Publishes lockless 64-byte `ChaosVrsShm` to `/data/local/debug/vulkan/chaos_vrs.shm`
//! driven every 100ms by M12 frame-time telemetry, GPU load, and skin temperature.
//! Paired with `libVkLayer_chaos_vrs.so` (19KB ARM64 Vulkan layer) which dynamically
//! modulates Adreno 830 hardware `VK_KHR_fragment_shading_rate` ONLY on 3D color+depth
//! graphics pipelines while keeping 2D UI/HUD/text and shadow passes at native 1x1.

use std::fs;
use std::mem::size_of;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use crate::frame::Bottleneck;

pub const CHAOS_VRS_DIR: &str = "/data/local/debug/vulkan";
pub const CHAOS_VRS_SHM_PATH: &str = "/data/local/debug/vulkan/chaos_vrs.shm";
pub const CHAOS_VRS_WHITELIST_PATH: &str = "/data/local/debug/vulkan/vrs_whitelist.txt";
pub const CHAOS_VRS_MODE_FILE: &str = "/data/adb/chaos/vrs.mode";
pub const CHAOS_VRS_LAYER_NAME: &str = "VK_LAYER_CHAOS_vrs";

pub const CHAOS_VRS_MAGIC: u32 = 0x4356_5253; // "CVRS"
pub const CHAOS_VRS_VER: u32 = 1;

pub const CHAOS_VRS_MODE_1X1: u32 = 0;
pub const CHAOS_VRS_MODE_2X1: u32 = 1;
pub const CHAOS_VRS_MODE_2X2: u32 = 2;

pub const CHAOS_VRS_F_ENABLE: u32 = 1 << 0;
pub const CHAOS_VRS_F_AUTO: u32 = 1 << 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ChaosVrsShm {
    pub magic: u32,
    pub version: u32,
    pub target_mode: u32,
    pub flags: u32,
    pub update_ns: u64,
    pub pareto_trim_pct: u32,
    pub gpu_busy_pct: u32,
    pub skin_c_x10: u32,
    pub jank_pct_x10: u32,
    pub layer_frames: u64,
    pub layer_vrs_binds: u64,
    pub layer_ui_1x1: u64,
}

const _: () = assert!(size_of::<ChaosVrsShm>() == 64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VrsPolicy {
    Off,
    Auto,
    Force1x1,
    Force2x1,
    Force2x2,
}

impl VrsPolicy {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "disabled" => Self::Off,
            "1x1" => Self::Force1x1,
            "2x1" => Self::Force2x1,
            "2x2" => Self::Force2x2,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Force1x1 => "1x1",
            Self::Force2x1 => "2x1",
            Self::Force2x2 => "2x2",
        }
    }
}

pub fn vrs_mode_name(mode: u32) -> &'static str {
    match mode {
        CHAOS_VRS_MODE_2X1 => "2x1",
        CHAOS_VRS_MODE_2X2 => "2x2",
        _ => "1x1",
    }
}

pub fn read_vrs_policy() -> VrsPolicy {
    fs::read_to_string(CHAOS_VRS_MODE_FILE)
        .map(|s| VrsPolicy::parse(&s))
        .unwrap_or(VrsPolicy::Auto)
}

pub fn write_vrs_policy(pol: VrsPolicy) -> std::io::Result<()> {
    let _ = fs::create_dir_all("/data/adb/chaos");
    fs::write(CHAOS_VRS_MODE_FILE, format!("{}\n", pol.as_str()))
}

pub fn read_vrs_shm() -> Option<ChaosVrsShm> {
    let bytes = fs::read(CHAOS_VRS_SHM_PATH).ok()?;
    if bytes.len() < size_of::<ChaosVrsShm>() {
        return None;
    }
    let mut shm = ChaosVrsShm::default();
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            &mut shm as *mut ChaosVrsShm as *mut u8,
            size_of::<ChaosVrsShm>(),
        );
    }
    if shm.magic == CHAOS_VRS_MAGIC { Some(shm) } else { None }
}

pub struct VrsController {
    cur_mode: u32,
    hold_ticks: u16,
    policy_check_div: u8,
    policy: VrsPolicy,
    shm_ready: bool,
    last_pub_ns: u64,
    last_pub_state: (u32, u32, u32, u32, u32, u32),
}

impl Default for VrsController {
    fn default() -> Self {
        Self::new()
    }
}

impl VrsController {
    pub fn new() -> Self {
        let mut ctl = Self {
            cur_mode: CHAOS_VRS_MODE_1X1,
            hold_ticks: 0,
            policy_check_div: 0,
            policy: read_vrs_policy(),
            shm_ready: false,
            last_pub_ns: 0,
            last_pub_state: (u32::MAX, 0, 0, 0, 0, 0),
        };
        ctl.ensure_shm();
        ctl
    }

    fn ensure_shm(&mut self) {
        if self.shm_ready && Path::new(CHAOS_VRS_SHM_PATH).exists() {
            return;
        }
        let _ = fs::create_dir_all(CHAOS_VRS_DIR);
        let _ = fs::set_permissions(CHAOS_VRS_DIR, fs::Permissions::from_mode(0o755));
        if !Path::new(CHAOS_VRS_SHM_PATH).exists() {
            let init = ChaosVrsShm {
                magic: CHAOS_VRS_MAGIC,
                version: CHAOS_VRS_VER,
                ..Default::default()
            };
            let raw = unsafe {
                std::slice::from_raw_parts(
                    &init as *const ChaosVrsShm as *const u8,
                    size_of::<ChaosVrsShm>(),
                )
            };
            if fs::write(CHAOS_VRS_SHM_PATH, raw).is_ok() {
                let _ = fs::set_permissions(CHAOS_VRS_SHM_PATH, fs::Permissions::from_mode(0o666));
                let _ = Command::new("chcon")
                    .args(["u:object_r:shell_data_file:s0", CHAOS_VRS_SHM_PATH])
                    .output();
                self.shm_ready = true;
            }
        } else {
            let _ = fs::set_permissions(CHAOS_VRS_SHM_PATH, fs::Permissions::from_mode(0o666));
            self.shm_ready = true;
        }
    }

    /// Compute next M14 hardware VRS shading rate with anti-flicker hysteresis.
    pub fn compute_mode(
        &mut self,
        policy: VrsPolicy,
        is_game: bool,
        frame_active: bool,
        bn: Bottleneck,
        gpu_freq_mhz: u32,
        gpu_busy_pct: u32,
        skin_c: f64,
        jank_pct: f64,
        pareto_trim_pct: u32,
    ) -> (u32, u32) {
        match policy {
            VrsPolicy::Off => {
                self.cur_mode = CHAOS_VRS_MODE_1X1;
                self.hold_ticks = 0;
                return (CHAOS_VRS_MODE_1X1, 0);
            }
            VrsPolicy::Force1x1 => {
                self.cur_mode = CHAOS_VRS_MODE_1X1;
                self.hold_ticks = 0;
                return (CHAOS_VRS_MODE_1X1, CHAOS_VRS_F_ENABLE);
            }
            VrsPolicy::Force2x1 => {
                self.cur_mode = CHAOS_VRS_MODE_2X1;
                self.hold_ticks = 0;
                return (CHAOS_VRS_MODE_2X1, CHAOS_VRS_F_ENABLE);
            }
            VrsPolicy::Force2x2 => {
                self.cur_mode = CHAOS_VRS_MODE_2X2;
                self.hold_ticks = 0;
                return (CHAOS_VRS_MODE_2X2, CHAOS_VRS_F_ENABLE);
            }
            VrsPolicy::Auto => {}
        }

        let want = if !frame_active && !is_game {
            CHAOS_VRS_MODE_1X1
        } else if skin_c >= 45.0
            || (is_game
                && (skin_c >= 44.0
                    || (bn == Bottleneck::Gpu && jank_pct >= 6.0 && gpu_freq_mhz >= 832)))
        {
            CHAOS_VRS_MODE_2X2
        } else if is_game
            && (skin_c >= 41.0
                || (bn == Bottleneck::Gpu && gpu_freq_mhz >= 660)
                || (gpu_busy_pct >= 80 && gpu_freq_mhz >= 734 && pareto_trim_pct < 20))
        {
            CHAOS_VRS_MODE_2X1
        } else if gpu_busy_pct <= 55 && skin_c < 39.5 && bn != Bottleneck::Gpu {
            CHAOS_VRS_MODE_1X1
        } else {
            self.cur_mode
        };

        if want > self.cur_mode {
            // Immediate escalation on thermal wall or GPU jank; hold >= 3.0s before relaxing.
            self.cur_mode = want;
            self.hold_ticks = 30;
        } else if want < self.cur_mode {
            if self.hold_ticks > 0 {
                self.hold_ticks -= 1;
            } else {
                // Step down smoothly (2x2 -> 2x1 -> 1x1) with 2.0s settle per tier.
                self.cur_mode = self.cur_mode.saturating_sub(1);
                self.hold_ticks = 20;
            }
        } else if self.cur_mode > CHAOS_VRS_MODE_1X1 && self.hold_ticks < 15 {
            self.hold_ticks = 15;
        }

        (self.cur_mode, CHAOS_VRS_F_ENABLE | CHAOS_VRS_F_AUTO)
    }

    pub fn step(
        &mut self,
        now_ns: u64,
        is_game: bool,
        frame_active: bool,
        bn: Bottleneck,
        gpu_freq_mhz: u32,
        gpu_busy_pct: u32,
        skin_c: f64,
        jank_pct: f64,
        pareto_trim_pct: u32,
    ) {
        self.policy_check_div = self.policy_check_div.wrapping_add(1);
        if self.policy_check_div % 20 == 1 {
            self.policy = read_vrs_policy();
            self.ensure_shm();
        }
        let (mode, flags) = self.compute_mode(
            self.policy,
            is_game,
            frame_active,
            bn,
            gpu_freq_mhz,
            gpu_busy_pct,
            skin_c,
            jank_pct,
            pareto_trim_pct,
        );
        let skin_c_x10 = (skin_c * 10.0).round().clamp(0.0, 1500.0) as u32;
        let jank_x10 = (jank_pct * 10.0).round().clamp(0.0, 1000.0) as u32;
        let next_state = (mode, flags, pareto_trim_pct, gpu_busy_pct, skin_c_x10, jank_x10);
        // Dirty-gate SHM writes (immediate on change, 2s heartbeat when steady) to avoid 10Hz open/write churn.
        if next_state != self.last_pub_state
            || now_ns.saturating_sub(self.last_pub_ns) >= 2_000_000_000
        {
            self.last_pub_state = next_state;
            self.last_pub_ns = now_ns;
            self.publish_header(
                now_ns,
                mode,
                flags,
                pareto_trim_pct,
                gpu_busy_pct,
                skin_c_x10,
                jank_x10,
            );
        }
    }

    /// Update only the first 40 bytes (guard-owned header) in-place so the Vulkan layer's
    /// atomic counters in bytes 40..64 (`layer_frames`, `layer_vrs_binds`, `layer_ui_1x1`)
    /// are preserved without truncation or race.
    fn publish_header(
        &self,
        now_ns: u64,
        mode: u32,
        flags: u32,
        pareto_trim_pct: u32,
        gpu_busy_pct: u32,
        skin_c_x10: u32,
        jank_pct_x10: u32,
    ) {
        use std::fs::OpenOptions;
        use std::io::{Seek, SeekFrom, Write};

        let Ok(mut f) = OpenOptions::new().write(true).open(CHAOS_VRS_SHM_PATH) else {
            return;
        };
        let mut hdr = [0u8; 40];
        hdr[0..4].copy_from_slice(&CHAOS_VRS_MAGIC.to_ne_bytes());
        hdr[4..8].copy_from_slice(&CHAOS_VRS_VER.to_ne_bytes());
        hdr[8..12].copy_from_slice(&mode.to_ne_bytes());
        hdr[12..16].copy_from_slice(&flags.to_ne_bytes());
        hdr[16..24].copy_from_slice(&now_ns.to_ne_bytes());
        hdr[24..28].copy_from_slice(&pareto_trim_pct.to_ne_bytes());
        hdr[28..32].copy_from_slice(&gpu_busy_pct.to_ne_bytes());
        hdr[32..36].copy_from_slice(&skin_c_x10.to_ne_bytes());
        hdr[36..40].copy_from_slice(&jank_pct_x10.to_ne_bytes());
        let _ = f.seek(SeekFrom::Start(0));
        let _ = f.write_all(&hdr);
    }
}

pub fn set_vrs_app_target(pkg: Option<&str>) {
    let _ = fs::create_dir_all(CHAOS_VRS_DIR);
    match pkg {
        Some(p) => {
            let _ = fs::write(CHAOS_VRS_WHITELIST_PATH, format!("{p}\nchaos_vk_bench\n"));
            let _ = fs::set_permissions(CHAOS_VRS_WHITELIST_PATH, fs::Permissions::from_mode(0o644));
            let _ = Command::new("chcon")
                .args(["u:object_r:shell_data_file:s0", CHAOS_VRS_WHITELIST_PATH])
                .output();
            let _ = Command::new("settings")
                .args(["put", "global", "enable_gpu_debug_layers", "1"])
                .output();
            let _ = Command::new("settings")
                .args(["put", "global", "gpu_debug_app", p])
                .output();
            let _ = Command::new("settings")
                .args(["put", "global", "gpu_debug_layers", CHAOS_VRS_LAYER_NAME])
                .output();
        }
        None => {
            let _ = fs::remove_file(CHAOS_VRS_WHITELIST_PATH);
            let _ = Command::new("settings")
                .args(["delete", "global", "enable_gpu_debug_layers"])
                .output();
            let _ = Command::new("settings")
                .args(["delete", "global", "gpu_debug_app"])
                .output();
            let _ = Command::new("settings")
                .args(["delete", "global", "gpu_debug_layers"])
                .output();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_m14_vrs_auto_escalation_and_hysteresis() {
        let mut ctl = VrsController {
            cur_mode: CHAOS_VRS_MODE_1X1,
            hold_ticks: 0,
            policy_check_div: 0,
            policy: VrsPolicy::Auto,
            shm_ready: true,
            last_pub_ns: 0,
            last_pub_state: (u32::MAX, 0, 0, 0, 0, 0),
        };

        // Calm game below cliff -> stays 1x1.
        let (m0, f0) = ctl.compute_mode(
            VrsPolicy::Auto, true, true, Bottleneck::None, 525, 45, 36.0, 0.0, 60,
        );
        assert_eq!(m0, CHAOS_VRS_MODE_1X1);
        assert_ne!(f0 & CHAOS_VRS_F_ENABLE, 0);

        // High-cliff GPU bottleneck -> immediate 2x1.
        let (m1, _) = ctl.compute_mode(
            VrsPolicy::Auto, true, true, Bottleneck::Gpu, 734, 86, 39.0, 3.0, 0,
        );
        assert_eq!(m1, CHAOS_VRS_MODE_2X1);

        // Thermal wall (44.5C) -> immediate 2x2.
        let (m2, _) = ctl.compute_mode(
            VrsPolicy::Auto, true, true, Bottleneck::Gpu, 900, 92, 44.5, 8.0, 0,
        );
        assert_eq!(m2, CHAOS_VRS_MODE_2X2);

        // Single calm tick must NOT flicker down immediately (hysteresis holds 2x2).
        let (m3, _) = ctl.compute_mode(
            VrsPolicy::Auto, true, true, Bottleneck::None, 443, 35, 37.0, 0.0, 50,
        );
        assert_eq!(m3, CHAOS_VRS_MODE_2X2, "hysteresis must hold 2x2 against flicker");

        // After hold expires, relaxes stepwise 2x2 -> 2x1 -> 1x1.
        for _ in 0..35 {
            ctl.compute_mode(
                VrsPolicy::Auto, true, true, Bottleneck::None, 443, 35, 37.0, 0.0, 50,
            );
        }
        assert_eq!(ctl.cur_mode, CHAOS_VRS_MODE_2X1);
        for _ in 0..25 {
            ctl.compute_mode(
                VrsPolicy::Auto, true, true, Bottleneck::None, 443, 35, 37.0, 0.0, 50,
            );
        }
        assert_eq!(ctl.cur_mode, CHAOS_VRS_MODE_1X1);
    }

    #[test]
    fn test_v11_vrs_non_game_ui_stays_1x1_while_charging() {
        let mut ctl = VrsController {
            cur_mode: CHAOS_VRS_MODE_1X1,
            hold_ticks: 0,
            policy_check_div: 0,
            policy: VrsPolicy::Auto,
            shm_ready: true,
            last_pub_ns: 0,
            last_pub_state: (u32::MAX, 0, 0, 0, 0, 0),
        };
        // Non-game UI scrolling while charging at 42.5C skin -> must remain native 1x1.
        let (m_ui, _) = ctl.compute_mode(
            VrsPolicy::Auto, false, true, Bottleneck::None, 360, 18, 42.5, 0.0, 0,
        );
        assert_eq!(m_ui, CHAOS_VRS_MODE_1X1);
        // Only extreme thermal emergency (>= 45.0C) escalates non-game VRS.
        let (m_emg, _) = ctl.compute_mode(
            VrsPolicy::Auto, false, true, Bottleneck::None, 360, 18, 45.2, 0.0, 0,
        );
        assert_eq!(m_emg, CHAOS_VRS_MODE_2X2);
    }
}
