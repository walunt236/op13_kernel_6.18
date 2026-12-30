mod abi;
mod bench;
mod energy;
mod frame;
mod gpu_surf;
mod hugetext;
mod mpam;
mod mpc;
mod sensors;
mod sysfs;
mod topo;
mod vrs;
mod wakeup;

use std::ffi::{c_void, CStr, CString};
use std::fs;
use std::io::{self, Write};
use std::mem::size_of;
use std::path::Path;
use std::ptr;
use std::thread;
use std::time::Duration;

use abi::{
    chaos_ffi_attach_binder, chaos_ffi_attach_gpu, chaos_ffi_attach_lock, chaos_ffi_attach_ops,
    chaos_ffi_attach_pmu, chaos_ffi_attach_touch, chaos_ffi_attach_vsync, chaos_ffi_destroy,
    chaos_ffi_frame_detach, chaos_ffi_frame_open_attach, chaos_ffi_frame_read_hdr,
    chaos_ffi_link_destroy, chaos_ffi_link_pin, chaos_ffi_map_lookup, chaos_ffi_map_lookup_compat,
    chaos_ffi_map_update, chaos_ffi_obj_get, chaos_ffi_open_load, chaos_ffi_pin_core_maps,
    chaos_ffi_read_states, chaos_ffi_seed_cfg, chaos_ffi_stats_sum_compat, chaos_ffi_update_pmu_cpu,
    close, dup2, fork, get_profile_preset, kill, nice, open, open_pmu_event, profile_name,
    reset_and_install_signals, setsid, stop_requested, ChaosBinderState, ChaosCfg, ChaosFrameHdr,
    ChaosGpuState, ChaosLockState, ChaosPmuState, ChaosTouchState, ChaosVsyncState, ALL_PIN_FILES,
    CHAOS_MPC_F_ACTIVE, CHAOS_MPC_F_BUS_GATE, CHAOS_MPC_F_C1_SANCTUARY, CHAOS_MPC_F_FRAME_LIVE,
    CHAOS_MPC_F_LAT_BOOST, CHAOS_MPC_F_PARETO, CHAOS_MPC_F_RLS_LIVE, CHAOS_MPC_F_THERM_GUARD,
    CHAOS_NR_CPUS, decode_bus_policy_flags, CHAOS_PIN_BINDER, CHAOS_PIN_CFG, CHAOS_PIN_DIR,
    CHAOS_PIN_GPU, CHAOS_PIN_LINK, CHAOS_PIN_LOCK, CHAOS_PIN_PMU, CHAOS_PIN_STATS, CHAOS_PIN_TOUCH,
    CHAOS_PIN_VSYNC, O_RDWR, PERF_TYPE_RAW, PRESET_AUTO, PROFILE_CUSTOM, SIGTERM,
    STAT_DVFS_RATELIMIT, STAT_DVFS_SET, STAT_DVFS_SKIP, STAT_LAT_GE8M, STAT_LAT_LT200,
    STAT_LAT_LT2M, STAT_LAT_LT50, STAT_LAT_LT500, STAT_LAT_LT8M, STAT_MPC_FALLBACK,
    STAT_MPC_LUT_HIT, STAT_NAMES, STAT_NR, STAT_TIER0, STAT_TIER1, STAT_TIER2, STAT_TIER3,
    TUNE_TABLE,
};
use bench::{cmd_bench_abba, set_mpc_paused, CHAOS_MPC_PAUSE_FILE};
use gpu_surf::{
    format_shadow_table, load_learned_table_from, parse_gpu_uv_snapshot, GpuMaxFreqGuard,
    ShadowGpuSurfer, CHAOS_GPU_SHADOW_CONF, CHAOS_GPU_UV_PATH,
};

/// RAII temporary kernel wake_lock guard preventing Doze autosleep freezer from
/// interrupting BPF verifier with -EAGAIN (kernel/bpf/verifier.c:20672).
struct WakeLockGuard(&'static str);

impl WakeLockGuard {
    fn acquire(name: &'static str) -> Self {
        let _ = fs::write("/sys/power/wake_lock", format!("{name}\n"));
        Self(name)
    }
}

impl Drop for WakeLockGuard {
    fn drop(&mut self) {
        let _ = fs::write("/sys/power/wake_unlock", format!("{}\n", self.0));
    }
}
use energy::EnergyModel;
use frame::{
    FramePackedSummary, CHAOS_M12_PAUSE_FILE, M12_S_ACTIVE, M12_S_COMP, M12_S_ENABLED,
    M12_S_OBS_OK, M12_S_SDE_SRC, M12_S_WARMUP,
};
use hugetext::{
    apply_to_pid_once, HugeTextController, CHAOS_M35_PAUSE_FILE, CHAOS_M35_STATUS_FILE,
};
use mpam::{MpamController, CHAOS_M27_PAUSE_FILE, CHAOS_M27_STATUS_FILE};
use mpc::{regime_name, MpcController, REGIME_GAME};
use sensors::{
    monotonic_ns, read_battery_power, read_frame_hdr_pinned, read_mpc_lut_pinned, SensorHub,
};
use sysfs::{
    apply_net_gro_coalesce, enforce_conflicts_once, ensure_state_dirs, format_net_gro_status,
    isolate_oppo_conflicts, kernel_has_native_chaos_gate,
    read_guard_pid, read_sysfs, read_u64_sysfs, restore_oppo_conflicts, restore_walt_bug_original,
    save_walt_bug_original, select_target_governor, wait_sched_ext_disabled, write_guard_status,
    write_sysfs, write_text_file, HardwarePulseGuard, CHAOS_GOV_P0_PATH, CHAOS_GOV_P6_PATH,
    CHAOS_GUARD_PID, CHAOS_GUARD_STATUS, CHAOS_WALT_BUG_PATH, CONFLICT_KNOBS,
};
use topo::detect_soc_topology;
use vrs::{
    read_vrs_policy, read_vrs_shm, set_vrs_app_target, vrs_mode_name, write_vrs_policy,
    VrsController, VrsPolicy, CHAOS_VRS_F_ENABLE, CHAOS_VRS_WHITELIST_PATH,
};
use wakeup::{WakeupGovernor, CHAOS_M15_PAUSE_FILE, CHAOS_M15_STATUS_FILE};

fn kernel_has_native_amu() -> bool {
    fs::read_to_string("/proc/chaos_amu")
        .map(|s| s.contains("amu_ready=1") && s.contains("enable=1"))
        .unwrap_or(false)
}

fn setup_pmu_events(skel: *mut c_void) -> i32 {
    let pmu_type = read_u64_sysfs("/sys/bus/event_source/devices/armv8_pmuv3/type")
        .map_or(PERF_TYPE_RAW, |v| v as u32);
    let mut ready = 0;

    for cpu in 0..CHAOS_NR_CPUS {
        let fd_c = open_pmu_event(cpu as i32, pmu_type, 0x0011);
        let fd_i = open_pmu_event(cpu as i32, pmu_type, 0x0008);
        let fd_s = open_pmu_event(cpu as i32, pmu_type, 0x4005);
        let fd_l2 = open_pmu_event(cpu as i32, pmu_type, 0x0017);
        if fd_c < 0 || fd_i < 0 || fd_s < 0 {
            if cpu == 0 {
                let err = io::Error::last_os_error().raw_os_error().unwrap_or(0);
                eprintln!(
                    "chaos: pmu open cpu0 (type={pmu_type}) failed: cyc={fd_c} inst={fd_i} stall={fd_s} l2r={fd_l2} errno={err}"
                );
            }
        } else if unsafe { chaos_ffi_update_pmu_cpu(skel, cpu as u32, fd_c, fd_i, fd_s, fd_l2) } == 0 {
            ready += 1;
        } else if cpu == 0 {
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(0);
            eprintln!("chaos: pmu map update cpu0 failed: errno={err}");
        }
        unsafe {
            if fd_c >= 0 { close(fd_c); }
            if fd_i >= 0 { close(fd_i); }
            if fd_s >= 0 { close(fd_s); }
            if fd_l2 >= 0 { close(fd_l2); }
        }
    }
    ready
}

fn bpf_obj_get_path(path: &str) -> i32 {
    let Ok(c) = CString::new(path) else { return -1 };
    unsafe { chaos_ffi_obj_get(c.as_ptr() as *const u8) }
}

fn cmd_start(prof_arg: Option<&str>, force_legacy: bool) -> i32 {
    let init_cfg = match prof_arg {
        Some(name) => match get_profile_preset(name) {
            Some(c) => c,
            None => {
                eprintln!("chaos: unknown profile '{name}' (expected auto|balanced|performance|powersave)");
                return 1;
            }
        },
        None => PRESET_AUTO,
    };

    if Path::new(CHAOS_PIN_LINK).exists() {
        eprintln!("chaos: already pinned at {CHAOS_PIN_LINK} (run 'stop' first)");
        return 1;
    }
    if let Err(e) = fs::create_dir(CHAOS_PIN_DIR) {
        if e.kind() != io::ErrorKind::AlreadyExists {
            eprintln!("chaos: mkdir {CHAOS_PIN_DIR}: {e}");
            return 1;
        }
    }
    let has_walt_bug = match save_walt_bug_original() {
        Ok(present) => present,
        Err(msg) => {
            eprintln!("{msg}");
            let _ = fs::remove_dir(CHAOS_PIN_DIR);
            return 1;
        }
    };
    if has_walt_bug {
        if let Err(e) = write_sysfs(CHAOS_WALT_BUG_PATH, "0") {
            eprintln!("chaos: write {CHAOS_WALT_BUG_PATH}=0 failed: {e}");
            restore_walt_bug_original();
            let _ = fs::remove_dir(CHAOS_PIN_DIR);
            return 1;
        }
    }

    // Unlock SM8750 C1 Prime 4.20/4.32 GHz boost OPPs before topology probe so c1_fmin_perf scales to 4.32 GHz;
    // MPC's c1_boost_unlocked guardrail restricts >4.09 GHz strictly to cool non-game bursts.
    if Path::new("/sys/devices/system/cpu/cpufreq/boost").exists() {
        let _ = write_sysfs("/sys/devices/system/cpu/cpufreq/boost", "1");
    }

    let topo = detect_soc_topology();
    let mut err_code = 0i32;
    let skel = {
        let _wl = WakeLockGuard::acquire("chaos_bpf_load");
        unsafe { chaos_ffi_open_load(&topo, &mut err_code) }
    };
    if skel.is_null() {
        eprintln!("chaos: failed to open/load BPF skeleton: {}", io::Error::from_raw_os_error(err_code));
        restore_walt_bug_original();
        let _ = fs::remove_dir(CHAOS_PIN_DIR);
        return 1;
    }

    let rc = unsafe { chaos_ffi_seed_cfg(skel, &init_cfg) };
    if rc != 0 {
        eprintln!("chaos: seed cfg map failed: {}", io::Error::from_raw_os_error(-rc));
        unsafe { chaos_ffi_destroy(skel) };
        restore_walt_bug_original();
        let _ = fs::remove_dir(CHAOS_PIN_DIR);
        return 1;
    }

    let native_gate = !force_legacy && kernel_has_native_chaos_gate();
    let (gov, touched_knobs) = isolate_oppo_conflicts(native_gate);
    let _ = apply_net_gro_coalesce(true);

    let link = unsafe { chaos_ffi_attach_ops(skel) };
    if link.is_null() {
        eprintln!("chaos: attach_struct_ops failed: {}", io::Error::last_os_error());
        restore_oppo_conflicts();
        restore_walt_bug_original();
        unsafe { chaos_ffi_destroy(skel) };
        let _ = fs::remove_dir(CHAOS_PIN_DIR);
        return 1;
    }

    let pin_c = CString::new(CHAOS_PIN_LINK).unwrap();
    let pin_rc = unsafe { chaos_ffi_link_pin(link, pin_c.as_ptr() as *const u8) };
    if pin_rc != 0 {
        eprintln!("chaos: pin link {CHAOS_PIN_LINK} failed: {}", io::Error::from_raw_os_error(-pin_rc));
        unsafe { chaos_ffi_link_destroy(link) };
        wait_sched_ext_disabled();
        restore_oppo_conflicts();
        restore_walt_bug_original();
        unsafe { chaos_ffi_destroy(skel) };
        let _ = fs::remove_dir(CHAOS_PIN_DIR);
        return 1;
    }

    unsafe { chaos_ffi_pin_core_maps(skel) };

    let mut gpu_links = [ptr::null_mut::<c_void>(); 6];
    let kgsl_tp = unsafe { chaos_ffi_attach_gpu(skel, gpu_links.as_mut_ptr(), true) };
    for l in gpu_links {
        unsafe { chaos_ffi_link_destroy(l) };
    }

    let mut binder_links = [ptr::null_mut::<c_void>(); 4];
    let binder_tp = unsafe { chaos_ffi_attach_binder(skel, binder_links.as_mut_ptr(), true) };
    for l in binder_links {
        unsafe { chaos_ffi_link_destroy(l) };
    }

    let vlink = unsafe { chaos_ffi_attach_vsync(skel, true) };
    let vsync_tp = i32::from(!vlink.is_null());
    unsafe { chaos_ffi_link_destroy(vlink) };

    let tlink = unsafe { chaos_ffi_attach_touch(skel, true) };
    let touch_kp = i32::from(!tlink.is_null());
    unsafe { chaos_ffi_link_destroy(tlink) };

    let mut lock_links = [ptr::null_mut::<c_void>(); 3];
    let lock_tp = unsafe { chaos_ffi_attach_lock(skel, lock_links.as_mut_ptr(), true) };
    for l in lock_links {
        unsafe { chaos_ffi_link_destroy(l) };
    }

    let native_amu = kernel_has_native_amu();
    let pmu_cpus = if native_amu {
        0
    } else {
        let n = setup_pmu_events(skel);
        if n > 0 {
            let plink = unsafe { chaos_ffi_attach_pmu(skel, true) };
            unsafe { chaos_ffi_link_destroy(plink) };
        }
        n
    };
    let _ = fs::remove_file("/sys/fs/bpf/chaos/timer");

    unsafe {
        chaos_ffi_link_destroy(link);
        chaos_ffi_destroy(skel);
    }

    let state = read_sysfs("/sys/kernel/sched_ext/state").unwrap_or_else(|_| "unknown".into());
    println!(
        "chaos: started v11.0 (state={state}, mode={}, profile={}, pinned={CHAOS_PIN_LINK}, gov={gov}, knobs={touched_knobs}, kgsl_tp={kgsl_tp}/6, binder_tp={binder_tp}/4, vsync_tp={vsync_tp}/1, touch_kp={touch_kp}/1, lock_tp={lock_tp}/3, pmu={}, topo=c0:0x{:x}({},fmin={}) c1:0x{:x}({},fmin={}), lb_enable=untouched, {})",
        if native_gate { "native-gated" } else { "legacy-isolated" },
        profile_name(init_cfg.profile_id),
        if native_amu { "native_amu(0-pmuv3)".to_owned() } else { format!("pmuv3({pmu_cpus}/8)") },
        topo.c0_mask, topo.c0_cap, topo.c0_fmin_perf,
        topo.c1_mask, topo.c1_cap, topo.c1_fmin_perf,
        if has_walt_bug { "panic_on_walt_bug=0" } else { "walt=absent" },
    );
    if state == "enabled" { 0 } else { 1 }
}

fn cmd_verify() -> i32 {
    let topo = detect_soc_topology();
    let mut err_code = 0i32;
    let skel = {
        let _wl = WakeLockGuard::acquire("chaos_bpf_load");
        unsafe { chaos_ffi_open_load(&topo, &mut err_code) }
    };
    if skel.is_null() {
        eprintln!("chaos verify: bpf load failed: {}", io::Error::from_raw_os_error(err_code));
        return 1;
    }

    let mut gpu_links = [ptr::null_mut::<c_void>(); 6];
    let mut binder_links = [ptr::null_mut::<c_void>(); 4];
    let mut lock_links = [ptr::null_mut::<c_void>(); 3];
    let kgsl_tp = unsafe { chaos_ffi_attach_gpu(skel, gpu_links.as_mut_ptr(), false) };
    let binder_tp = unsafe { chaos_ffi_attach_binder(skel, binder_links.as_mut_ptr(), false) };
    let vlink = unsafe { chaos_ffi_attach_vsync(skel, false) };
    let vsync_tp = i32::from(!vlink.is_null());
    let tlink = unsafe { chaos_ffi_attach_touch(skel, false) };
    let touch_kp = i32::from(!tlink.is_null());
    let lock_tp = unsafe { chaos_ffi_attach_lock(skel, lock_links.as_mut_ptr(), false) };
    let native_amu = kernel_has_native_amu();
    let pmu_cpus = if native_amu { 0 } else { setup_pmu_events(skel) };
    let plink = if !native_amu && pmu_cpus > 0 {
        unsafe { chaos_ffi_attach_pmu(skel, false) }
    } else {
        ptr::null_mut()
    };
    let mut frame_tp = 0i32;
    let fhandle = unsafe { chaos_ffi_frame_open_attach(false, &mut frame_tp) };

    thread::sleep(Duration::from_millis(1500));

    let mut gs = ChaosGpuState::default();
    let mut ps = ChaosPmuState::default();
    let mut bs = ChaosBinderState::default();
    let mut vs = ChaosVsyncState::default();
    let mut ls = ChaosLockState::default();
    let mut fhdr = ChaosFrameHdr::default();
    unsafe {
        if !fhandle.is_null() {
            let _ = chaos_ffi_frame_read_hdr(fhandle, &mut fhdr);
            chaos_ffi_frame_detach(fhandle);
        }
        chaos_ffi_read_states(skel, &mut gs, &mut ps, &mut bs, &mut vs, &mut ls);
        chaos_ffi_link_destroy(plink);
        for l in lock_links { chaos_ffi_link_destroy(l); }
        chaos_ffi_link_destroy(tlink);
        chaos_ffi_link_destroy(vlink);
        for l in binder_links { chaos_ffi_link_destroy(l); }
        for l in gpu_links { chaos_ffi_link_destroy(l); }
        chaos_ffi_destroy(skel);
    }

    let amu_samples: u64 = if native_amu {
        fs::read_to_string("/proc/chaos_amu")
            .unwrap_or_default()
            .lines()
            .skip(1)
            .flat_map(|ln| ln.split_whitespace())
            .filter_map(|tok| tok.strip_prefix("samples=").and_then(|v| v.parse::<u64>().ok()))
            .sum()
    } else {
        0
    };
    let pmu_tag = if native_amu {
        format!("pmu_mode=native_amu amu_samples={amu_samples}")
    } else {
        format!(
            "pmu_cpus={pmu_cpus}/8 pmu_samples={} avg_ipc={:.2} avg_mem={}% avg_l2_mpki={} l2_bully={}",
            ps.samples,
            ps.avg_ipc_x100 as f64 / 100.0,
            ps.avg_mem_pct,
            ps.avg_l2_mpki,
            ps.l2_bully_hits
        )
    };
    println!(
        "chaos verify: OK (bpf_load=0 kgsl_tp={kgsl_tp}/6 binder_tp={binder_tp}/4 vsync_tp={vsync_tp}/1 touch_kp={touch_kp}/1 lock_tp={lock_tp}/3 frame_tp={frame_tp}/5 eof_q={} eof_d={} sde_c={} underrun={} vsync_hz={} vsync_pulses={} lock_kboost={} lock_fboost={} lock_fhandoff={} binder_sync={} binder_hops={} binder_bg={} binder_sel={} binder_recv={} {pmu_tag} gpu_busy={}% gpu_submits={} gpu_samples={})",
        fhdr.eof_queued, fhdr.eof_done, fhdr.sde_commits, fhdr.sde_underruns,
        vs.hz, vs.pulses, ls.kernel_boosts, ls.futex_boosts, ls.futex_handoffs,
        bs.sync_txns, bs.chain_hops, bs.async_bg_txns, bs.sel_hits, bs.recv_hits,
        gs.busy_pct, gs.submit_cnt, gs.busy_samples
    );
    if kgsl_tp == 6 && binder_tp == 4 && frame_tp >= 4 && ((native_amu && amu_samples > 0) || (pmu_cpus == 8 && ps.samples > 0)) { 0 } else { 1 }
}

fn stop_internal(quiet: bool) -> i32 {
    for p in ALL_PIN_FILES {
        let _ = fs::remove_file(p);
    }
    let _ = fs::remove_dir(CHAOS_PIN_DIR);

    if !wait_sched_ext_disabled() {
        eprintln!("chaos: stop aborted: sched_ext was not disabled; conflict nodes left untouched");
        return 1;
    }

    thread::sleep(Duration::from_millis(50));
    let _ = apply_net_gro_coalesce(false);
    let restored = restore_oppo_conflicts();
    restore_walt_bug_original();
    let _ = fs::remove_file(CHAOS_GUARD_PID);
    let _ = fs::remove_file(CHAOS_GUARD_STATUS);

    let state = read_sysfs("/sys/kernel/sched_ext/state").unwrap_or_else(|_| "unknown".into());
    if !quiet {
        println!("chaos: stopped (state={state}, restored {restored} knobs + panic_on_walt_bug, lb_enable=untouched)");
    }
    0
}

fn cmd_stop() -> i32 {
    if let Some(gpid) = read_guard_pid() {
        unsafe { kill(gpid, SIGTERM) };
        for _ in 0..60 {
            if unsafe { kill(gpid, 0) } != 0 {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        if !Path::new(CHAOS_PIN_LINK).exists() && read_guard_pid().is_none() {
            if read_sysfs("/sys/kernel/sched_ext/state").is_ok_and(|s| s == "disabled") {
                println!("chaos: stopped (guard pid={gpid} exited cleanly, state=disabled)");
                return 0;
            }
        }
    }
    stop_internal(false)
}

fn cmd_guard(args: &[String]) -> i32 {
    let mut daemonize = false;
    let mut enable_mpc = true;
    let mut prof_arg: Option<&str> = None;
    for a in args {
        if a == "--daemon" || a == "-d" {
            daemonize = true;
        } else if a == "--no-mpc" {
            enable_mpc = false;
        } else if prof_arg.is_none() {
            prof_arg = Some(a.as_str());
        }
    }

    if read_guard_pid().is_some() {
        eprintln!("chaos: guard already running (run 'chaos stop' first)");
        return 1;
    }
    if !Path::new(CHAOS_PIN_LINK).exists() && cmd_start(prof_arg, false) != 0 {
        return 1;
    }

    if daemonize {
        let pid = unsafe { fork() };
        if pid < 0 {
            eprintln!("chaos: fork: {}", io::Error::last_os_error());
            return 1;
        }
        if pid > 0 {
            println!("chaos: guard daemon launched (pid={pid})");
            return 0;
        }
        unsafe {
            setsid();
            let devnull = open(b"/dev/null\0".as_ptr(), O_RDWR);
            if devnull >= 0 {
                dup2(devnull, 0);
                dup2(devnull, 1);
                dup2(devnull, 2);
                if devnull > 2 {
                    close(devnull);
                }
            }
        }
    }

    ensure_state_dirs();
    let _ = write_text_file(CHAOS_GUARD_PID, &format!("{}\n", std::process::id()));
    // Run control-plane guard at nice(-2): above T3 background so heavy bursts never starve
    // MPC lease refreshes, while staying below T0 interactive VIPs (uses ~0.6% CPU / <1 MB RSS).
    unsafe { nice(-2) };
    reset_and_install_signals();

    let gov = select_target_governor();
    let gov_only = kernel_has_native_chaos_gate();
    let mut per_knob = vec![0u64; CONFLICT_KNOBS.len()];
    let mut total_fixes = 0u64;
    let mut fast_cycles = 5u32;
    let mut hub = SensorHub::open();
    let mut mpc_ctl = MpcController::new(EnergyModel::load_or_default());
    mpc_ctl.has_dcvs_fp = fs::read_to_string("/proc/chaos_soc")
        .map(|s| s.contains("dcvs_fp="))
        .unwrap_or(false);
    mpc_ctl.c1_boost_unlocked =
        read_u64_sysfs("/sys/devices/system/cpu/cpufreq/policy6/cpuinfo_max_freq")
            .unwrap_or(0)
            >= 4_200_000;
    let mut vrs_ctl = VrsController::new();
    let mut wakeup_gov = WakeupGovernor::new();
    let mut mpam_ctl = MpamController::discover();
    let mut hugetext_ctl = HugeTextController::discover();
    let mut gpu_surfer = ShadowGpuSurfer::new();
    let mut gpu_max_guard = GpuMaxFreqGuard::discover();
    let mut hw_pulse = HardwarePulseGuard::discover();
    let mut last_unclamps = 0u64;
    let mut last_gro_en: Option<bool> = None;
    let mut tick_idx = 0u64;

    write_guard_status(0, 0, &per_knob);

    while !stop_requested() {
        let do_conflict_check = !enable_mpc || !hub.has_mpc_map() || tick_idx % 15 == 0 || fast_cycles > 0;
        if do_conflict_check {
            if read_sysfs("/sys/kernel/sched_ext/state").is_ok_and(|s| s != "enabled") {
                stop_internal(true);
                return 0;
            }
            let fixed = enforce_conflicts_once(gov, gov_only, &mut per_knob);
            if fixed > 0 {
                total_fixes += fixed;
                fast_cycles = 5;
                write_guard_status(total_fixes, gpu_max_guard.unclamp_count, &per_knob);
            }
        }

        if enable_mpc && hub.has_mpc_map() {
            let mut active_burst = false;
            let mut last_busy = 0.0f64;
            if Path::new("/data/adb/chaos/rls.reset").exists() {
                let _ = fs::remove_file("/data/adb/chaos/rls.reset");
                mpc_ctl.reset_rls_live();
            }
            if !Path::new(CHAOS_MPC_PAUSE_FILE).exists() {
                let tel = hub.sample();
                let lut = mpc_ctl.step(&tel);
                let _ = hub.write_lut(&lut);
                let fsum = FramePackedSummary::from_lut(&lut);
                let frame_active = (fsum.state_flags & M12_S_ACTIVE) != 0;
                let is_game = lut.regime_id == REGIME_GAME;
                last_busy = tel.c0_busy_cores + tel.c1_busy_cores;
                active_burst = tel.touch_active
                    || frame_active
                    || is_game
                    || last_busy >= 0.60
                    || mpc_ctl.dual_lat >= 0.10
                    || mpc_ctl.dual_therm >= 0.35;
                let want_gro = !is_game;
                if last_gro_en != Some(want_gro) || tick_idx % 60 == 0 {
                    let _ = apply_net_gro_coalesce(want_gro);
                    last_gro_en = Some(want_gro);
                }
                vrs_ctl.step(
                    tel.now_ns,
                    is_game,
                    frame_active,
                    fsum.bottleneck,
                    tel.gpu_freq_mhz,
                    tel.gpu_busy_pct,
                    tel.therm.skin_c,
                    fsum.jank_pm as f64 / 10.0,
                    fsum.pareto_trim_pct as u32,
                );
                wakeup_gov.step(
                    tel.now_ns,
                    tel.screen_on,
                    frame_active,
                    is_game,
                    tel.c0_busy_cores + tel.c1_busy_cores,
                );
                mpam_ctl.step(
                    tel.now_ns,
                    lut.regime_id,
                    tel.screen_on,
                    tel.gpu_busy_pct,
                    tel.touch_active,
                    frame_active,
                    fsum.bottleneck,
                    tel.amu_memwall_cpus,
                );
                hugetext_ctl.step(tel.now_ns, tel.screen_on);
                hw_pulse.step(tel.screen_on, is_game, lut.regime_id);
                gpu_surfer.step(
                    tel.now_ns,
                    tel.therm.gpu_c,
                    tel.gpu_busy_pct,
                    tel.gpu_freq_mhz,
                    tel.screen_on,
                );
                let hard_gpu_therm_cap = lut.gpu_max_mhz > 0 && (lut.gpu_max_mhz & 1) == 0;
                gpu_max_guard.step(
                    tel.now_ns,
                    tel.screen_on,
                    tel.therm.skin_c,
                    tel.therm.gpu_c,
                    tel.therm.batt_c,
                    mpc_ctl.dual_therm,
                    hard_gpu_therm_cap,
                );
                if gpu_max_guard.unclamp_count != last_unclamps {
                    last_unclamps = gpu_max_guard.unclamp_count;
                    write_guard_status(total_fixes, last_unclamps, &per_knob);
                }
                if tick_idx % 100 == 0 {
                    mpc_ctl.maybe_persist_rls();
                }
            } else {
                hub.reset_deltas();
                mpc_ctl.reset_rls_window();
            }
            if fast_cycles > 0 {
                fast_cycles -= 1;
            }
            tick_idx = tick_idx.wrapping_add(1);
            let sleep_ms = if !hub.last_screen_on() {
                if last_busy >= 1.0 { 250 } else { 900 }
            } else if active_burst || fast_cycles > 0 {
                100
            } else {
                250
            };
            thread::sleep(Duration::from_millis(sleep_ms));
        } else if fast_cycles > 0 {
            fast_cycles -= 1;
            tick_idx = tick_idx.wrapping_add(1);
            thread::sleep(Duration::from_millis(300));
        } else {
            tick_idx = tick_idx.wrapping_add(1);
            thread::sleep(Duration::from_millis(1500));
        }
    }

    hw_pulse.restore_all();
    hugetext_ctl.release_pins();
    wakeup_gov.restore_all();
    mpc_ctl.maybe_persist_rls();
    stop_internal(daemonize)
}

fn cmd_mpc(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "on" => {
            set_mpc_paused(false);
            println!("chaos mpc: enabled (guard daemon will resume 100ms LUT updates)");
            0
        }
        "off" => {
            set_mpc_paused(true);
            println!("chaos mpc: disabled (live zero-unload fallback to v8.0 static cfg)");
            0
        }
        "reset-rls" => {
            let mut em = EnergyModel::load_or_default();
            em.reset_rls();
            let _ = fs::write("/data/adb/chaos/rls.reset", "1\n");
            println!("chaos mpc: RLS energy model state reset to SM8750 prior");
            0
        }
        "status" => {
            let Some(lut) = read_mpc_lut_pinned() else {
                eprintln!("chaos mpc: mpc_lut map unavailable (is chaos v9.0 started?)");
                return 1;
            };
            let now = monotonic_ns();
            let active = (lut.flags & CHAOS_MPC_F_ACTIVE) != 0 && now < lut.lease_expire_ns;
            let lease_ms = lut.lease_expire_ns.saturating_sub(now) / 1_000_000;
            let paused = Path::new(CHAOS_MPC_PAUSE_FILE).exists();
            let em = EnergyModel::load_or_default();
            println!(
                "mpc={} paused={} regime={} seq={} lease_rem={}ms flags=0x{:x} (therm={} lat={} rls_live={} frame={} pareto={})",
                if active { "on" } else { "fallback" },
                paused,
                regime_name(lut.regime_id),
                lut.seq,
                lease_ms,
                lut.flags,
                (lut.flags & CHAOS_MPC_F_THERM_GUARD) != 0,
                (lut.flags & CHAOS_MPC_F_LAT_BOOST) != 0,
                (lut.flags & CHAOS_MPC_F_RLS_LIVE) != 0,
                (lut.flags & CHAOS_MPC_F_FRAME_LIVE) != 0,
                (lut.flags & CHAOS_MPC_F_PARETO) != 0,
            );
            println!(
                "power: pred={}mW meas={}mW ({}) | dual_lat={:.3} dual_therm={:.3}",
                lut.pred_power_mw,
                lut.meas_power_mw,
                if lut.meas_power_mw > 0 { "batt_2s" } else { "em_physics/usb" },
                lut.dual_lat_x1000 as f64 / 1000.0,
                lut.dual_therm_x1000 as f64 / 1000.0,
            );
            println!(
                "rls:   updates={} ema_err={:.1}mW theta=[c0={:.2} c1={:.2} gpu={:.0} leak={:.1} base={:.0}]",
                em.rls_updates, em.ema_err_mw, em.theta[0], em.theta[1], em.theta[2], em.theta[3], em.theta[4]
            );
            println!(
                "dvfs:  headroom=[bal:{}% cmp:{}% mem:{}% gpu:{}%] c0_cap=[bal:{} cmp:{} mem:{} gpu:{}] c1_cap={} t0_floor={} c1_min={} deadband={} pack={} ddr_floor={}%",
                lut.headroom_pct[0], lut.headroom_pct[1], lut.headroom_pct[2], lut.headroom_pct[3],
                lut.c0_perf_cap[0], lut.c0_perf_cap[1], lut.c0_perf_cap[2], lut.c0_perf_cap[3],
                lut.c1_perf_cap, lut.c0_t0_floor, lut.c1_min_perf,
                lut.dvfs_deadband, lut.pack_util_thresh, lut.soc_ddr_floor_pct,
            );
            if (lut.flags & CHAOS_MPC_F_BUS_GATE) != 0 {
                let (di, li, dc, lc) = decode_bus_policy_flags(lut.flags);
                let ddr_t = energy::SM8750_DDR_OPPS_MHZ.get(di as usize).copied().unwrap_or(547);
                let llcc_t = energy::SM8750_LLCC_OPPS_MHZ.get(li as usize).copied().unwrap_or(350);
                let ddr_c = if dc == 0 {
                    0
                } else {
                    energy::SM8750_DDR_OPPS_MHZ.get((dc - 1) as usize).copied().unwrap_or(4761)
                };
                let llcc_c = if lc == 0 {
                    0
                } else {
                    energy::SM8750_LLCC_OPPS_MHZ.get((lc - 1) as usize).copied().unwrap_or(1211)
                };
                println!(
                    "bus4r: gate=on ddr={}MHz(ceil={}MHz) llcc={}MHz(ceil={}MHz) c1_sanctuary={}",
                    ddr_t,
                    ddr_c,
                    llcc_t,
                    llcc_c,
                    (lut.flags & CHAOS_MPC_F_C1_SANCTUARY) != 0,
                );
            }
            let gpu_max_str = if lut.gpu_max_mhz == 0 {
                "0MHz".to_string()
            } else if (lut.gpu_max_mhz & 1) != 0 {
                format!("{}MHz(pace)", lut.gpu_max_mhz & !1)
            } else {
                format!("{}MHz(therm)", lut.gpu_max_mhz)
            };
            println!(
                "soc:   gpu=[min:{}MHz max:{} hr:{}%] llcc_boost={}",
                lut.gpu_min_mhz, gpu_max_str, lut.gpu_headroom_pct, lut.llcc_boost,
            );
            let fsum = FramePackedSummary::from_lut(&lut);
            let src_tag = if (fsum.state_flags & M12_S_SDE_SRC) != 0 {
                "vk/sde"
            } else if (fsum.state_flags & M12_S_COMP) != 0 {
                "comp"
            } else {
                "app"
            };
            println!(
                "frame: m12={} obs={} active={} warmup={} ctx={}:{} target={}fps actual={:.1}fps p95={:.2}ms gpu_e2e={:.2}ms jank={:.1}% bn={} pareto={}% hy_rej={}",
                (fsum.state_flags & M12_S_ENABLED) != 0,
                (fsum.state_flags & M12_S_OBS_OK) != 0,
                (fsum.state_flags & M12_S_ACTIVE) != 0,
                (fsum.state_flags & M12_S_WARMUP) != 0,
                src_tag,
                fsum.dom_tgid,
                fsum.target_fps,
                fsum.actual_fps_x10 as f64 / 10.0,
                fsum.dt_p95_us as f64 / 1000.0,
                fsum.gpu_e2e_p95_us as f64 / 1000.0,
                fsum.jank_pm as f64 / 10.0,
                fsum.bottleneck.name(),
                fsum.pareto_trim_pct,
                fsum.hygiene_rej_u16,
            );
            println!("c1_promo_util[sib][mclass] (demote_offset={}):", lut.c1_demote_offset);
            let sib_lbl = ["solo(0-1)", "light(2) ", "med(3-4) ", "heavy(5+)"];
            for s in 0..4 {
                println!(
                    "  {} : bal={:3}  cmp={:3}  mem={:3}  gpu={:3}",
                    sib_lbl[s],
                    lut.c1_promo_util[s][0],
                    lut.c1_promo_util[s][1],
                    lut.c1_promo_util[s][2],
                    lut.c1_promo_util[s][3],
                );
            }
            0
        }
        other => {
            eprintln!("chaos mpc: unknown subcommand '{other}' (expected status|on|off|reset-rls)");
            1
        }
    }
}

fn read_comm_for_tgid(tgid: u32) -> String {
    if tgid == 0 {
        return "-".into();
    }
    fs::read_to_string(format!("/proc/{tgid}/comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "?".into())
}

fn cmd_frame(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "on" => {
            let _ = fs::remove_file(CHAOS_M12_PAUSE_FILE);
            println!("chaos frame: M12 closed-loop actuation enabled (live zero-unload)");
            0
        }
        "off" => {
            ensure_state_dirs();
            let _ = write_text_file(CHAOS_M12_PAUSE_FILE, "1\n");
            println!("chaos frame: M12 actuation paused (telemetry still live for A/B)");
            0
        }
        "status" | "watch" => {
            let secs: u64 = if sub == "watch" {
                args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10).clamp(1, 300)
            } else {
                1
            };
            for i in 0..secs {
                let Some(lut) = read_mpc_lut_pinned() else {
                    eprintln!("chaos frame: mpc_lut unavailable");
                    return 1;
                };
                let f = FramePackedSummary::from_lut(&lut);
                let comm = read_comm_for_tgid(f.dom_tgid);
                let hdr = read_frame_hdr_pinned().unwrap_or_default();
                let src_tag = if (f.state_flags & M12_S_SDE_SRC) != 0 {
                    "vk/sde"
                } else if (f.state_flags & M12_S_COMP) != 0 {
                    "comp"
                } else {
                    "app"
                };
                println!(
                    "m12={} obs={} active={} warmup={} ctx={}:{}({}) target={}fps actual={:.1}fps p95={:.2}ms gpu_e2e={:.2}ms jank={:.1}% bn={} pareto={}% | pred={}mW gpu=[min:{} max:{} hr:{}%] ddr={}% llcc={} | bpf=[eof_q:{} eof_d:{} sde_c:{} non_eof:{} mk_sync:{} dup:{} gap:{} underrun:{}] hy_rej={}",
                    (f.state_flags & M12_S_ENABLED) != 0,
                    (f.state_flags & M12_S_OBS_OK) != 0,
                    (f.state_flags & M12_S_ACTIVE) != 0,
                    (f.state_flags & M12_S_WARMUP) != 0,
                    src_tag,
                    f.dom_tgid,
                    comm,
                    f.target_fps,
                    f.actual_fps_x10 as f64 / 10.0,
                    f.dt_p95_us as f64 / 1000.0,
                    f.gpu_e2e_p95_us as f64 / 1000.0,
                    f.jank_pm as f64 / 10.0,
                    f.bottleneck.name(),
                    f.pareto_trim_pct,
                    lut.pred_power_mw,
                    lut.gpu_min_mhz,
                    lut.gpu_max_mhz,
                    lut.gpu_headroom_pct,
                    lut.soc_ddr_floor_pct,
                    lut.llcc_boost,
                    hdr.eof_queued,
                    hdr.eof_done,
                    hdr.sde_commits,
                    hdr.rej_non_eof,
                    hdr.rej_marker_sync,
                    hdr.rej_dup_eof,
                    hdr.rej_gap_pause,
                    hdr.sde_underruns,
                    f.hygiene_rej_u16,
                );
                if i + 1 < secs {
                    thread::sleep(Duration::from_secs(1));
                }
            }
            0
        }
        "audit" => {
            let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(8).clamp(2, 120);
            let hdr0 = read_frame_hdr_pinned().unwrap_or_default();
            let c0_max = read_sysfs("/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq")
                .unwrap_or_else(|_| "?".into());
            let c1_max = read_sysfs("/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq")
                .unwrap_or_else(|_| "?".into());
            let batt = read_battery_power(2.0);
            let m12_on = !Path::new(CHAOS_M12_PAUSE_FILE).exists();
            println!(
                "=== chaos frame audit ({secs}s, m12={}) | confounders: {} ({:.0}mW) c0_max={} c1_max={} ===",
                if m12_on { "ON" } else { "OFF" },
                if batt.discharging { "BATTERY" } else { "USB/CHARGING" },
                batt.meas_power_mw,
                c0_max,
                c1_max,
            );
            let mut ticks = 0u64;
            let mut active_ticks = 0u64;
            let mut warmup_ticks = 0u64;
            let mut clean_ticks = 0u64;
            let mut fps_sum = 0.0f64;
            let mut p95_sum = 0.0f64;
            let mut gpu_sum = 0.0f64;
            let mut jank_sum = 0.0f64;
            let mut pareto_sum = 0.0f64;
            let mut pred_mw_sum = 0.0f64;
            let mut ddr_sum = 0.0f64;
            let mut ghr_sum = 0.0f64;
            let mut bn_counts = [0u64; 4];
            let mut last_tgid = 0u32;
            let mut last_target = 0u16;
            for _ in 0..(secs * 5) {
                if let Some(lut) = read_mpc_lut_pinned() {
                    let f = FramePackedSummary::from_lut(&lut);
                    ticks += 1;
                    if (f.state_flags & M12_S_WARMUP) != 0 {
                        warmup_ticks += 1;
                    } else if (f.state_flags & M12_S_ACTIVE) != 0 {
                        active_ticks += 1;
                        if f.jank_pm == 0 {
                            clean_ticks += 1;
                        }
                        fps_sum += f.actual_fps_x10 as f64 / 10.0;
                        p95_sum += f.dt_p95_us as f64 / 1000.0;
                        gpu_sum += f.gpu_e2e_p95_us as f64 / 1000.0;
                        jank_sum += f.jank_pm as f64 / 10.0;
                        pareto_sum += f.pareto_trim_pct as f64;
                        pred_mw_sum += lut.pred_power_mw as f64;
                        ddr_sum += lut.soc_ddr_floor_pct as f64;
                        ghr_sum += lut.gpu_headroom_pct as f64;
                        bn_counts[f.bottleneck as usize] += 1;
                        last_tgid = f.dom_tgid;
                        last_target = f.target_fps;
                    }
                }
                thread::sleep(Duration::from_millis(200));
            }
            let hdr1 = read_frame_hdr_pinned().unwrap_or_default();
            let d_eof_q = hdr1.eof_queued.saturating_sub(hdr0.eof_queued);
            let d_eof_d = hdr1.eof_done.saturating_sub(hdr0.eof_done);
            let d_sde_c = hdr1.sde_commits.saturating_sub(hdr0.sde_commits);
            let d_non = hdr1.rej_non_eof.saturating_sub(hdr0.rej_non_eof);
            let d_mk = hdr1.rej_marker_sync.saturating_sub(hdr0.rej_marker_sync);
            let d_dup = hdr1.rej_dup_eof.saturating_sub(hdr0.rej_dup_eof);
            let d_gap = hdr1.rej_gap_pause.saturating_sub(hdr0.rej_gap_pause);
            let d_und = hdr1.sde_underruns.saturating_sub(hdr0.sde_underruns);
            println!(
                "bpf_delta: eof_q={d_eof_q} eof_d={d_eof_d} sde_c={d_sde_c} rej=[non_eof:{d_non} mk_sync:{d_mk} dup:{d_dup} gap_pause:{d_gap}] sde_underrun={d_und}"
            );
            if active_ticks == 0 {
                println!(
                    "result: NO_CLEAN_ACTIVE_FRAMES (ticks={ticks} warmup={warmup_ticks} — static screen or below 4-frame cadence gate; interference cleanly excluded)"
                );
            } else {
                let n = active_ticks as f64;
                println!(
                    "result: ctx={}({}) target={}fps active_ticks={}/{ticks} (warmup_excl={warmup_ticks}) clean={:.1}% avg_fps={:.1} avg_p95={:.2}ms avg_gpu_e2e={:.2}ms avg_jank={:.2}% pareto_avg={:.1}% pred_mw={:.0}mW gpu_hr={:.1}% ddr_floor={:.1}% bn=[none:{} gpu:{} mem:{} cpu:{}]",
                    last_tgid,
                    read_comm_for_tgid(last_tgid),
                    last_target,
                    active_ticks,
                    100.0 * clean_ticks as f64 / n,
                    fps_sum / n,
                    p95_sum / n,
                    gpu_sum / n,
                    jank_sum / n,
                    pareto_sum / n,
                    pred_mw_sum / n,
                    ghr_sum / n,
                    ddr_sum / n,
                    bn_counts[0],
                    bn_counts[1],
                    bn_counts[2],
                    bn_counts[3],
                );
            }
            0
        }
        other => {
            eprintln!("chaos frame: unknown subcommand '{other}' (expected status|watch|on|off|audit)");
            1
        }
    }
}

fn cmd_profile(prof_arg: &str) -> i32 {
    let Some(next_cfg) = get_profile_preset(prof_arg) else {
        eprintln!("chaos: unknown profile '{prof_arg}' (expected auto|balanced|performance|powersave)");
        return 1;
    };
    let fd = bpf_obj_get_path(CHAOS_PIN_CFG);
    if fd < 0 {
        eprintln!("chaos: cannot open {CHAOS_PIN_CFG} ({}) — is chaos started?", io::Error::last_os_error());
        return 1;
    }
    let zero = 0u32;
    let rc = unsafe {
        chaos_ffi_map_update(fd, &zero as *const u32 as *const c_void, &next_cfg as *const ChaosCfg as *const c_void)
    };
    unsafe { close(fd) };
    if rc != 0 {
        eprintln!("chaos: update cfg failed: {}", io::Error::last_os_error());
        return 1;
    }
    println!("chaos: profile switched live -> {}", profile_name(next_cfg.profile_id));
    0
}

fn apply_tune_pairs(cur: &mut ChaosCfg, pairs: &[String]) -> Result<(), String> {
    for pair in pairs {
        let Some((k, v_str)) = pair.split_once('=') else {
            return Err(format!("chaos: invalid pair '{pair}' (expected key=val)"));
        };
        if k.is_empty() || v_str.is_empty() {
            return Err(format!("chaos: invalid pair '{pair}' (expected key=val)"));
        }
        let v: u32 = v_str
            .parse()
            .map_err(|_| format!("chaos: invalid numeric value in '{pair}'"))?;
        let Some(desc) = TUNE_TABLE.iter().find(|d| d.name == k) else {
            return Err(format!("chaos: unknown tunable '{k}' (run 'chaos config' to list)"));
        };
        if v < desc.min_val || v > desc.max_val {
            return Err(format!(
                "chaos: {}={v} out of range [{}..{}]",
                desc.name, desc.min_val, desc.max_val
            ));
        }
        (desc.set)(cur, v);
    }
    cur.profile_id = PROFILE_CUSTOM;
    Ok(())
}

fn cmd_tune(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("usage: chaos tune <key=val> [key2=val2 ...]");
        return 1;
    }
    let fd = bpf_obj_get_path(CHAOS_PIN_CFG);
    if fd < 0 {
        eprintln!("chaos: cannot open {CHAOS_PIN_CFG} ({}) — is chaos started?", io::Error::last_os_error());
        return 1;
    }
    let zero = 0u32;
    let mut cur = ChaosCfg::default();
    if unsafe { chaos_ffi_map_lookup(fd, &zero as *const u32 as *const c_void, &mut cur as *mut ChaosCfg as *mut c_void) } != 0 {
        eprintln!("chaos: read cfg failed: {}", io::Error::last_os_error());
        unsafe { close(fd) };
        return 1;
    }
    if let Err(msg) = apply_tune_pairs(&mut cur, args) {
        eprintln!("{msg}");
        unsafe { close(fd) };
        return 1;
    }
    if unsafe { chaos_ffi_map_update(fd, &zero as *const u32 as *const c_void, &cur as *const ChaosCfg as *const c_void) } != 0 {
        eprintln!("chaos: update cfg failed: {}", io::Error::last_os_error());
        unsafe { close(fd) };
        return 1;
    }
    unsafe { close(fd) };
    println!("chaos: live tune applied (profile=custom)");
    for a in args {
        println!("  {a}");
    }
    0
}

fn cmd_config() -> i32 {
    let fd = bpf_obj_get_path(CHAOS_PIN_CFG);
    if fd < 0 {
        eprintln!("chaos: cannot open {CHAOS_PIN_CFG} ({}) — is chaos started?", io::Error::last_os_error());
        return 1;
    }
    let zero = 0u32;
    let mut cur = ChaosCfg::default();
    let rc = unsafe {
        chaos_ffi_map_lookup(fd, &zero as *const u32 as *const c_void, &mut cur as *mut ChaosCfg as *mut c_void)
    };
    unsafe { close(fd) };
    if rc != 0 {
        eprintln!("chaos: read cfg failed: {}", io::Error::last_os_error());
        return 1;
    }
    println!("profile={} ({})", profile_name(cur.profile_id), cur.profile_id);
    for d in TUNE_TABLE {
        println!("  {:<20} = {}  [{}..{}]", d.name, (d.get)(&cur), d.min_val, d.max_val);
    }
    0
}

fn cmd_status() -> i32 {
    let r = |p: &str, d: &str| read_sysfs(p).unwrap_or_else(|_| d.to_owned());
    let state = r("/sys/kernel/sched_ext/state", "unknown");
    let ops = r("/sys/kernel/sched_ext/root/ops", "?");
    let rej = r("/sys/kernel/sched_ext/nr_rejected", "?");
    let gov0 = r(CHAOS_GOV_P0_PATH, "?");
    let gov6 = r(CHAOS_GOV_P6_PATH, "?");
    let cc0 = r("/sys/devices/system/cpu/cpu0/core_ctl/enable", "?");
    let cc6 = r("/sys/devices/system/cpu/cpu6/core_ctl/enable", "?");
    let cb = r("/sys/module/cpufreq_bouncing/parameters/enable", "?");
    let sa = r("/proc/oplus_scheduler/sched_assist/sched_assist_enabled", "?");
    let sg = r("/proc/oplus_scheduler/sched_assist/sched_group_enabled", "?");
    let fb = r("/proc/sys/fbg/frame_boost_enabled", "?");
    let ib = r("/proc/sys/walt/input_boost/input_boost_ms", "off");
    let lb = r("/proc/oplus_scheduler/sched_assist/lb_enable", "?");
    let nohz = r("/sys/devices/system/cpu/nohz_full", "off");
    let walt_state = if Path::new("/proc/sys/walt").exists() { "loaded" } else { "absent" };

    let mut prof = "-";
    let cfd = bpf_obj_get_path(CHAOS_PIN_CFG);
    if cfd >= 0 {
        let zero = 0u32;
        let mut cur = ChaosCfg::default();
        if unsafe { chaos_ffi_map_lookup(cfd, &zero as *const u32 as *const c_void, &mut cur as *mut ChaosCfg as *mut c_void) } == 0 {
            prof = profile_name(cur.profile_id);
        }
        unsafe { close(cfd) };
    }

    let native_gate = kernel_has_native_chaos_gate();
    let pinned = i32::from(Path::new(CHAOS_PIN_LINK).exists());
    println!(
        "state={state} ops={ops} mode={} sensor_bridge={} profile={prof} nr_rejected={rej} pinned={pinned} gov={gov0}/{gov6} walt={walt_state} nohz_full={nohz} core_ctl={cc0}/{cc6} bouncing={cb} sa={sa} sg={sg} fb={fb} ib={ib} lb={lb}",
        if native_gate { "native-gated" } else { "legacy-isolated" },
        if native_gate { "yes" } else { "no" },
    );

    if read_guard_pid().is_some() {
        let gstat = read_sysfs(CHAOS_GUARD_STATUS).unwrap_or_default();
        println!("guard=running {}", if gstat.is_empty() { "(initializing)" } else { &gstat });
    } else {
        println!("guard=stopped");
    }

    let zero = 0u32;
    let gfd = bpf_obj_get_path(CHAOS_PIN_GPU);
    if gfd >= 0 {
        let mut gs = ChaosGpuState::default();
        if unsafe { chaos_ffi_map_lookup(gfd, &zero as *const u32 as *const c_void, &mut gs as *mut ChaosGpuState as *mut c_void) } == 0 {
            println!(
                "gpu=on freq={}MHz busy={}% ewma={} therm_cap={}MHz waiters={} submits={} waits={} samples={}",
                gs.freq_mhz, gs.busy_pct, gs.util_ewma, gs.therm_max_mhz,
                gs.active_waiters, gs.submit_cnt, gs.wait_cnt, gs.busy_samples
            );
        }
        unsafe { close(gfd) };
    }

    let pfd = bpf_obj_get_path(CHAOS_PIN_PMU);
    if pfd >= 0 {
        let mut ps = ChaosPmuState::default();
        if unsafe {
            chaos_ffi_map_lookup_compat(
                pfd,
                &zero as *const u32 as *const c_void,
                &mut ps as *mut ChaosPmuState as *mut c_void,
                size_of::<ChaosPmuState>() as u32,
            )
        } == 0
        {
            println!(
                "pmu=on mode={} samples={} avg_ipc={:.2} avg_mem_stall={}% avg_l2_mpki={} memwall={} compute={} l2_bully={}",
                if kernel_has_native_amu() { "native_amu" } else { "pmuv3" },
                ps.samples, ps.avg_ipc_x100 as f64 / 100.0, ps.avg_mem_pct, ps.avg_l2_mpki,
                ps.memwall_hits, ps.compute_hits, ps.l2_bully_hits
            );
        }
        unsafe { close(pfd) };
    }
    if let Ok(amu_txt) = fs::read_to_string("/proc/chaos_amu") {
        if let Some(hdr) = amu_txt.lines().next() {
            println!("amu={hdr}");
        }
    }
    if let Ok(dir_txt) = fs::read_to_string("/proc/chaos_direct") {
        if let Some(hdr) = dir_txt.lines().next() {
            println!("direct={hdr}");
        }
    }
    if let Ok(hw_txt) = fs::read_to_string("/sys/class/kgsl/kgsl-3d0/chaos_hwsched") {
        if let Some(hdr) = hw_txt.lines().next() {
            println!("gpu_hwsched={hdr}");
        }
    }
    if let Some(gro) = format_net_gro_status() {
        println!("net_gro={gro}");
    }

    let bfd = bpf_obj_get_path(CHAOS_PIN_BINDER);
    if bfd >= 0 {
        let mut bs = ChaosBinderState::default();
        if unsafe { chaos_ffi_map_lookup(bfd, &zero as *const u32 as *const c_void, &mut bs as *mut ChaosBinderState as *mut c_void) } == 0 {
            println!(
                "binder=on sync={} hops={} async_bg={} sel={} recv={}",
                bs.sync_txns, bs.chain_hops, bs.async_bg_txns, bs.sel_hits, bs.recv_hits
            );
        }
        unsafe { close(bfd) };
    }

    let vfd = bpf_obj_get_path(CHAOS_PIN_VSYNC);
    if vfd >= 0 {
        let mut vs = ChaosVsyncState::default();
        if unsafe { chaos_ffi_map_lookup(vfd, &zero as *const u32 as *const c_void, &mut vs as *mut ChaosVsyncState as *mut c_void) } == 0 {
            println!(
                "vsync=on hz={} period_us={} pulses={} rescues={} crtc={}",
                vs.hz, vs.period_ns / 1000, vs.pulses, vs.rescues, vs.crtc
            );
        }
        unsafe { close(vfd) };
    }

    let tfd = bpf_obj_get_path(CHAOS_PIN_TOUCH);
    if tfd >= 0 {
        let mut ts = ChaosTouchState::default();
        if unsafe { chaos_ffi_map_lookup(tfd, &zero as *const u32 as *const c_void, &mut ts as *mut ChaosTouchState as *mut c_void) } == 0 {
            let now = monotonic_ns();
            let active = ts.touch_until_ns > 0 && now < ts.touch_until_ns;
            println!("touch=on pulses={} active={}", ts.pulses, active);
        }
        unsafe { close(tfd) };
    }

    let lfd = bpf_obj_get_path(CHAOS_PIN_LOCK);
    if lfd >= 0 {
        let mut ls = ChaosLockState::default();
        if unsafe { chaos_ffi_map_lookup(lfd, &zero as *const u32 as *const c_void, &mut ls as *mut ChaosLockState as *mut c_void) } == 0 {
            println!(
                "lock=on kboost={} fboost={} fhandoff={} clears={} eval_hits={}",
                ls.kernel_boosts, ls.futex_boosts, ls.futex_handoffs, ls.lock_clears, ls.owner_eval_hits
            );
        }
        unsafe { close(lfd) };
    }

    if let Some(lut) = read_mpc_lut_pinned() {
        let now = monotonic_ns();
        let active = (lut.flags & CHAOS_MPC_F_ACTIVE) != 0 && now < lut.lease_expire_ns;
        println!(
            "mpc={} regime={} seq={} pred={}mW meas={}mW promo_bal=[{},{},{},{}] hr=[{},{},{},{}] c0_cap_mem={} c1_cap={} d_lat={:.2} d_th={:.2}",
            if active { "on" } else { "fallback" },
            regime_name(lut.regime_id),
            lut.seq,
            lut.pred_power_mw,
            lut.meas_power_mw,
            lut.c1_promo_util[0][0], lut.c1_promo_util[1][0],
            lut.c1_promo_util[2][0], lut.c1_promo_util[3][0],
            lut.headroom_pct[0], lut.headroom_pct[1], lut.headroom_pct[2], lut.headroom_pct[3],
            lut.c0_perf_cap[2], lut.c1_perf_cap,
            lut.dual_lat_x1000 as f64 / 1000.0,
            lut.dual_therm_x1000 as f64 / 1000.0,
        );
    }

    if let Ok(s) = fs::read_to_string("/proc/chaos_synth") {
        let mut lines = s.lines();
        if let Some(first) = lines.next() {
            let mut active_slots = 0u32;
            let mut total_hits = 0u64;
            let mut total_vfails = 0u64;
            for ln in lines {
                if !ln.starts_with("slot[") {
                    continue;
                }
                if ln.contains("self_test=PASS") {
                    active_slots += 1;
                }
                for tok in ln.split_whitespace() {
                    if let Some(v) = tok.strip_prefix("hits=") {
                        total_hits = total_hits.saturating_add(v.parse().unwrap_or(0));
                    } else if let Some(v) = tok.strip_prefix("vfails=") {
                        total_vfails = total_vfails.saturating_add(v.parse().unwrap_or(0));
                    }
                }
            }
            println!("synth={first} active_slots={active_slots} total_hits={total_hits} vfails={total_vfails}");
        }
    }
    if let Ok(sb_txt) = fs::read_to_string("/proc/chaos_superblock") {
        let sum = parse_superblock_summary(&sb_txt);
        println!(
            "superblock={} active_slots={}/{} traces={} hits={} deopts={} fallbacks={} vfails={}",
            sum.header, sum.pass_slots, sum.total_slots, sum.total_traces,
            sum.total_hits, sum.total_deopts, sum.total_fallbacks, sum.total_vfails
        );
    }
    if let Ok(s) = fs::read_to_string("/proc/chaos_causal") {
        if let Some(first) = s.lines().next() {
            println!("causal={first}");
        }
    }
    if let Ok(s) = fs::read_to_string(CHAOS_GPU_UV_PATH) {
        let snap = parse_gpu_uv_snapshot(&s);
        if snap.has_shadow_support {
            println!(
                "gpu_uv=active:{} shadow:{} surf:{} slots:{} rb:{} sw:{} prearm:{}",
                snap.active as u8,
                snap.shadow_enabled as u8,
                snap.surf_uv as u8,
                snap.gmu_slots,
                snap.rollbacks,
                snap.switches,
                snap.prearms,
            );
        } else if let Some(first) = s.lines().next() {
            let hdr = first.split("arc_corners:").next().unwrap_or(first).trim();
            println!("gpu_uv={hdr}");
        }
    }

    let fd = bpf_obj_get_path(CHAOS_PIN_STATS);
    if fd < 0 {
        return 0;
    }

    let mut sums = [0u64; STAT_NR];
    if unsafe { chaos_ffi_stats_sum_compat(fd, sums.as_mut_ptr(), STAT_NR as u32) } == 0 {
        for i in 0..STAT_NR {
            println!("  {:<22} {}", STAT_NAMES[i], sums[i]);
        }
    }
    unsafe { close(fd) };

    let t_tot = sums[STAT_TIER0] + sums[STAT_TIER1] + sums[STAT_TIER2] + sums[STAT_TIER3];
    if t_tot > 0 {
        let pct = |v: u64| 100.0 * v as f64 / t_tot as f64;
        println!(
            "  tier_share             T0={:.1}% T1={:.1}% T2={:.1}% T3={:.1}%",
            pct(sums[STAT_TIER0]), pct(sums[STAT_TIER1]), pct(sums[STAT_TIER2]), pct(sums[STAT_TIER3])
        );
    }

    let d_tot = sums[STAT_DVFS_SET] + sums[STAT_DVFS_SKIP] + sums[STAT_DVFS_RATELIMIT];
    if d_tot > 0 {
        let pct = |v: u64| 100.0 * v as f64 / d_tot as f64;
        println!(
            "  dvfs_saved             {:.1}% (deadband={:.1}% ratelimit={:.1}%)",
            pct(sums[STAT_DVFS_SKIP] + sums[STAT_DVFS_RATELIMIT]),
            pct(sums[STAT_DVFS_SKIP]),
            pct(sums[STAT_DVFS_RATELIMIT])
        );
    }

    let m_tot = sums[STAT_MPC_LUT_HIT] + sums[STAT_MPC_FALLBACK];
    if m_tot > 0 {
        println!(
            "  mpc_lut_coverage       {:.1}% (hit={} fallback={})",
            100.0 * sums[STAT_MPC_LUT_HIT] as f64 / m_tot as f64,
            sums[STAT_MPC_LUT_HIT],
            sums[STAT_MPC_FALLBACK],
        );
    }

    let bvals = [
        sums[STAT_LAT_LT50], sums[STAT_LAT_LT200], sums[STAT_LAT_LT500],
        sums[STAT_LAT_LT2M], sums[STAT_LAT_LT8M], sums[STAT_LAT_GE8M],
    ];
    let l_tot: u64 = bvals.iter().sum();
    if l_tot > 0 {
        const BLABELS: [&str; 6] = ["<50us", "<200us", "<500us", "<2ms", "<8ms", ">=8ms"];
        let mut acc = 0u64;
        let (mut p50, mut p95, mut p99) = ("-", "-", "-");
        for (val, &lbl) in bvals.iter().zip(BLABELS.iter()) {
            acc += *val;
            let pct = 100.0 * acc as f64 / l_tot as f64;
            if p50 == "-" && pct >= 50.0 { p50 = lbl; }
            if p95 == "-" && pct >= 95.0 { p95 = lbl; }
            if p99 == "-" && pct >= 99.0 { p99 = lbl; }
        }
        println!("  t0_wakeup_lat          n={l_tot} P50={p50} P95={p95} P99={p99}");
    }
    0
}

fn cmd_vrs(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "auto" | "1x1" | "2x1" | "2x2" | "off" => {
            let pol = VrsPolicy::parse(sub);
            if let Err(e) = write_vrs_policy(pol) {
                eprintln!("chaos vrs: write policy failed: {e}");
                return 1;
            }
            println!("chaos vrs: policy={}", pol.as_str());
            0
        }
        "app" => {
            let Some(pkg) = args.get(1) else {
                eprintln!("usage: chaos vrs app <package.name>");
                return 1;
            };
            set_vrs_app_target(Some(pkg));
            println!("chaos vrs: enabled VK_LAYER_CHAOS_vrs for {pkg} (strictly opt-in)");
            0
        }
        "clear" => {
            set_vrs_app_target(None);
            println!("chaos vrs: cleared Android gpu_debug_app & whitelist");
            0
        }
        "status" => {
            let pol = read_vrs_policy();
            let shm = read_vrs_shm().unwrap_or_default();
            let en = (shm.flags & CHAOS_VRS_F_ENABLE) != 0;
            let wl = fs::read_to_string(CHAOS_VRS_WHITELIST_PATH)
                .map(|s| s.lines().collect::<Vec<_>>().join(","))
                .unwrap_or_else(|_| "none".to_string());
            let so_ok = Path::new("/data/local/debug/vulkan/libVkLayer_chaos_vrs.so").exists();
            println!(
                "vrs: policy={} enabled={} live_mode={} layer_so={} whitelist=[{}] | gpu_busy={}% skin={:.1}C jank={:.1}% pareto={}% | layer=[frames:{} vrs_3d_binds:{} ui_1x1_binds:{}]",
                pol.as_str(),
                en,
                vrs_mode_name(shm.target_mode),
                so_ok,
                wl,
                shm.gpu_busy_pct,
                shm.skin_c_x10 as f64 / 10.0,
                shm.jank_pct_x10 as f64 / 10.0,
                shm.pareto_trim_pct,
                shm.layer_frames,
                shm.layer_vrs_binds,
                shm.layer_ui_1x1,
            );
            0
        }
        other => {
            eprintln!("chaos vrs: unknown subcommand '{other}' (expected status|auto|1x1|2x1|2x2|off|app <pkg>|clear)");
            1
        }
    }
}

fn cmd_wakeup(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "on" => {
            let _ = fs::remove_file(CHAOS_M15_PAUSE_FILE);
            println!("chaos wakeup (M15): enabled");
            0
        }
        "off" => {
            ensure_state_dirs();
            let _ = fs::write(CHAOS_M15_PAUSE_FILE, "1\n");
            println!("chaos wakeup (M15): paused (guard will restore 50us slack & lpm prediction)");
            0
        }
        "status" => {
            let paused = Path::new(CHAOS_M15_PAUSE_FILE).exists();
            let st = fs::read_to_string(CHAOS_M15_STATUS_FILE)
                .unwrap_or_else(|_| "no_status_yet\n".to_string());
            print!("paused={paused} {st}");
            0
        }
        other => {
            eprintln!("chaos wakeup: unknown subcommand '{other}' (expected status|on|off)");
            1
        }
    }
}

fn cmd_mpam(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "status" => {
            match read_sysfs(CHAOS_M27_STATUS_FILE) {
                Ok(s) => println!("mpam: {s}"),
                Err(_) => println!("mpam: status unavailable (guard not running?)"),
            }
            0
        }
        "on" => {
            let _ = fs::remove_file(CHAOS_M27_PAUSE_FILE);
            println!("chaos mpam: enabled (M27 hardware MPAM active)");
            0
        }
        "off" => {
            ensure_state_dirs();
            if write_text_file(CHAOS_M27_PAUSE_FILE, "1").is_err() {
                eprintln!("chaos mpam: failed to create {CHAOS_M27_PAUSE_FILE}");
                return 1;
            }
            println!("chaos mpam: paused (restoring stock MPAM gears)");
            0
        }
        other => {
            eprintln!("chaos mpam: unknown subcommand '{other}' (expected status|on|off)");
            1
        }
    }
}

fn cmd_hugetext(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "status" => {
            match read_sysfs(CHAOS_M35_STATUS_FILE) {
                Ok(s) => println!("hugetext: {s}"),
                Err(_) => println!("hugetext: status unavailable (guard not running?)"),
            }
            0
        }
        "on" => {
            let _ = fs::remove_file(CHAOS_M35_PAUSE_FILE);
            println!("chaos hugetext: enabled (M35 2MB PMD Huge-Text collapse active)");
            0
        }
        "off" => {
            ensure_state_dirs();
            if write_text_file(CHAOS_M35_PAUSE_FILE, "1").is_err() {
                eprintln!("chaos hugetext: failed to create {CHAOS_M35_PAUSE_FILE}");
                return 1;
            }
            println!("chaos hugetext: paused");
            0
        }
        "apply" => {
            let pid = match args.get(1).and_then(|s| s.parse::<i32>().ok()) {
                Some(p) if p > 1 => p,
                _ => {
                    eprintln!("usage: chaos hugetext apply <pid>");
                    return 1;
                }
            };
            let (vmas, pmds, fails) = apply_to_pid_once(pid);
            println!(
                "chaos hugetext: pid={pid} collapsed vmas={vmas} pmds={pmds} ({} MiB) fails={fails}",
                pmds * 2
            );
            0
        }
        other => {
            eprintln!("chaos hugetext: unknown subcommand '{other}' (expected status|on|off|apply <pid>)");
            1
        }
    }
}

fn cmd_energy() -> i32 {
    let em = EnergyModel::load_or_default();
    println!(
        "chaos energy: updates={} ema_err={:.1}mW theta=[c0={:.3} c1={:.3} gpu={:.0} leak={:.1} base={:.0}]",
        em.rls_updates, em.ema_err_mw, em.theta[0], em.theta[1], em.theta[2], em.theta[3], em.theta[4]
    );
    for (cluster, name, opps) in [(0usize, "C0(Oryon-L)", &em.c0_opps), (1usize, "C1(Oryon-M)", &em.c1_opps)] {
        let mut best_mhz = 0u32;
        let mut best_eff = f64::MAX;
        println!("  {name} silicon-calibrated OPP curve (single-core @ 40C, IPC=1.8):");
        for p in opps {
            let mw = em.coupled_cluster_power_mw(cluster, p.perf as f64, p.perf as f64, 1.0, 40.0, 1.8, 0.15);
            let eff = mw / (p.perf as f64).max(1.0);
            if eff < best_eff {
                best_eff = eff;
                best_mhz = p.freq_khz / 1000;
            }
            println!(
                "    {:4} MHz  perf={:4}  est={:6.1} mW  cost={:.3} mW/perf",
                p.freq_khz / 1000,
                p.perf,
                mw,
                eff
            );
        }
        println!("    -> silicon sweet-spot: {best_mhz} MHz ({best_eff:.3} mW/perf)");
    }
    0
}

fn cmd_bpf_fault(args: &[String]) -> i32 {
    const PROC: &str = "/proc/chaos_bpf_fault";
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "status" => match fs::read_to_string(PROC) {
            Ok(s) => {
                print!("{s}");
                0
            }
            Err(_) => {
                println!("bpf-fault: {PROC} unavailable (requires M36 kernel 0061)");
                1
            }
        },
        "on" | "off" => {
            if write_text_file(PROC, sub).is_err() {
                eprintln!("chaos bpf-fault: failed to write '{sub}' to {PROC}");
                return 1;
            }
            println!("chaos bpf-fault: {sub}");
            0
        }
        "reset" => {
            if write_text_file(PROC, "reset_stats").is_err() {
                eprintln!("chaos bpf-fault: failed to reset stats");
                return 1;
            }
            println!("chaos bpf-fault: stats reset");
            0
        }
        other => {
            eprintln!("chaos bpf-fault: unknown subcommand '{other}' (expected status|on|off|reset)");
            1
        }
    }
}

fn cmd_gpu_uv(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    if sub == "learn-reset" {
        match fs::remove_file(CHAOS_GPU_SHADOW_CONF) {
            Ok(()) => println!("chaos gpu-uv: removed learned table {CHAOS_GPU_SHADOW_CONF}"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                println!("chaos gpu-uv: no learned table present");
            }
            Err(e) => {
                eprintln!("chaos gpu-uv: failed to remove {CHAOS_GPU_SHADOW_CONF}: {e}");
                return 1;
            }
        }
        return 0;
    }

    let raw = match fs::read_to_string(CHAOS_GPU_UV_PATH) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("chaos gpu-uv: {CHAOS_GPU_UV_PATH} unavailable ({e})");
            return 1;
        }
    };
    let snap = parse_gpu_uv_snapshot(&raw);

    let require_shadow = || -> bool {
        if !snap.has_shadow_support {
            eprintln!("chaos gpu-uv: kernel supports M16 static UV only (flash M21+ kernel for 23-slot shadow/surf)");
            return false;
        }
        true
    };

    let write_cmd = |cmd: &str| -> i32 {
        match fs::write(CHAOS_GPU_UV_PATH, format!("{cmd}\n")) {
            Ok(()) => {
                println!("chaos gpu-uv: applied '{cmd}'");
                0
            }
            Err(e) => {
                eprintln!("chaos gpu-uv: write '{cmd}' failed: {e}");
                1
            }
        }
    };

    match sub {
        "status" => {
            let mode = if snap.has_shadow_support {
                "M21/M22 Shadow-Dual-Voltage"
            } else {
                "M16 Static-ARC"
            };
            println!(
                "gpu-uv ({mode}): active={} shadow={} surf={} strict_khz={} slots={} rollbacks={} hfi_rejects={} switches={} prearms={}",
                snap.active as u8,
                snap.shadow_enabled as u8,
                snap.surf_uv as u8,
                snap.strict_khz,
                snap.gmu_slots,
                snap.rollbacks,
                snap.hfi_rejects,
                snap.switches,
                snap.prearms,
            );
            if !snap.arc_corners.is_empty() {
                println!("arc_corners: {:?}", snap.arc_corners);
            }
            for l in &snap.levels {
                let mark = if l.uv_vlvl < l.orig_vlvl || l.cur_vlvl < l.orig_vlvl {
                    "*"
                } else {
                    " "
                };
                println!(
                    " {mark} lvl@{:2} {:4}MHz  orig={:3}  cur={:3}  uv={:3}",
                    l.idx, l.freq_mhz, l.orig_vlvl, l.cur_vlvl, l.uv_vlvl
                );
            }
            if let Some(learned) = load_learned_table_from(CHAOS_GPU_SHADOW_CONF) {
                println!("learned_conf: {} ({CHAOS_GPU_SHADOW_CONF})", format_shadow_table(&learned));
            } else {
                println!("learned_conf: none");
            }
            0
        }
        "shadow" | "strict" => {
            if !require_shadow() {
                return 1;
            }
            let Some(step) = args.get(1).and_then(|s| s.parse::<u32>().ok()) else {
                eprintln!("usage: chaos gpu-uv {sub} <1..6>");
                return 1;
            };
            if !(1..=6).contains(&step) {
                eprintln!("chaos gpu-uv: {sub} step must be 1..6");
                return 1;
            }
            let prefix = if sub == "strict" { "shadow_strict" } else { "shadow" };
            write_cmd(&format!("{prefix} {step}"))
        }
        "surf" => {
            if !require_shadow() {
                return 1;
            }
            let Some(m) = args.get(1).and_then(|s| s.parse::<u32>().ok()) else {
                eprintln!("usage: chaos gpu-uv surf <0|1>");
                return 1;
            };
            if m > 1 {
                eprintln!("chaos gpu-uv: surf must be 0 or 1");
                return 1;
            }
            write_cmd(&format!("surf {m}"))
        }
        "step" => {
            let Some(step) = args.get(1).and_then(|s| s.parse::<u32>().ok()) else {
                eprintln!("usage: chaos gpu-uv step <0..8>");
                return 1;
            };
            if step > 8 {
                eprintln!("chaos gpu-uv: step must be 0..8");
                return 1;
            }
            write_cmd(&format!("step {step}"))
        }
        "apply-learned" => {
            if !require_shadow() {
                return 1;
            }
            let Some(mut tbl) = load_learned_table_from(CHAOS_GPU_SHADOW_CONF) else {
                eprintln!("chaos gpu-uv: no learned table in {CHAOS_GPU_SHADOW_CONF}");
                return 1;
            };
            let before = tbl.clone();
            gpu_surf::enforce_monotonic_shadow(&mut tbl, &snap.levels);
            if tbl != before {
                let _ = gpu_surf::save_learned_table_to(CHAOS_GPU_SHADOW_CONF, &tbl);
            }
            write_cmd(&format!("shadow_table {}", format_shadow_table(&tbl)))
        }
        "reset" => write_cmd("reset"),
        other => {
            eprintln!("chaos gpu-uv: unknown subcommand '{other}' (expected status|shadow <1..6>|strict <1..6>|surf <0|1>|step <0..8>|apply-learned|reset|learn-reset)");
            1
        }
    }
}

fn cmd_audit() -> i32 {
    let mut fails = 0u32;
    let mut warns = 0u32;
    let mut report = |level: &str, name: &str, detail: &str| {
        match level {
            "FAIL" => fails += 1,
            "WARN" => warns += 1,
            _ => {}
        }
        println!("[{level:4}] {name:<22} {detail}");
    };

    // 1. Scheduler & guard liveness
    let state = read_sysfs("/sys/kernel/sched_ext/state").unwrap_or_else(|_| "?".into());
    let nr_rej = read_u64_sysfs("/sys/kernel/sched_ext/nr_rejected").unwrap_or(0);
    let gpid = read_guard_pid();
    let gstat = read_sysfs(CHAOS_GUARD_STATUS).unwrap_or_default();
    if state == "enabled" && nr_rej == 0 && gpid.is_some() {
        report("PASS", "sched_ext+guard", &format!("state={state} nr_rejected={nr_rej} {gstat}"));
    } else {
        report(
            "FAIL",
            "sched_ext+guard",
            &format!("state={state} nr_rejected={nr_rej} guard_pid={gpid:?}"),
        );
    }

    // 2. BPF stats: MPC coverage, T0 share, T0 wakeup latency tail
    if let Some(totals) = sensors::read_stats_totals_pinned() {
        let hit = totals[STAT_MPC_LUT_HIT];
        let fb = totals[STAT_MPC_FALLBACK];
        let mpc_tot = hit + fb;
        if mpc_tot > 0 {
            let cov = (hit as f64 * 100.0) / mpc_tot as f64;
            let lvl = if cov >= 99.5 { "PASS" } else if cov >= 98.0 { "WARN" } else { "FAIL" };
            report(lvl, "mpc_lut_coverage", &format!("{cov:.2}% (hit={hit} fallback={fb})"));
        } else {
            report("WARN", "mpc_lut_coverage", "no samples yet");
        }

        let t0 = totals[STAT_TIER0];
        let tier_tot = t0 + totals[STAT_TIER1] + totals[STAT_TIER2] + totals[STAT_TIER3];
        if tier_tot > 0 {
            let t0_pct = (t0 as f64 * 100.0) / tier_tot as f64;
            let lvl = if t0_pct <= 38.0 { "PASS" } else if t0_pct <= 48.0 { "WARN" } else { "FAIL" };
            report(lvl, "t0_tier_share", &format!("T0={t0_pct:.1}% (target <=38%, n={tier_tot})"));
        }

        let lt50 = totals[STAT_LAT_LT50];
        let lt200 = totals[STAT_LAT_LT200];
        let lt500 = totals[STAT_LAT_LT500];
        let lt2m = totals[STAT_LAT_LT2M];
        let lt8m = totals[STAT_LAT_LT8M];
        let ge8m = totals[STAT_LAT_GE8M];
        let lat_n = lt50 + lt200 + lt500 + lt2m + lt8m + ge8m;
        if lat_n > 0 {
            let tail2m_pct = ((lt8m + ge8m) as f64 * 100.0) / lat_n as f64;
            let p99_ok = ((lt50 + lt200 + lt500) * 100) >= lat_n * 99;
            let lvl = if p99_ok && tail2m_pct < 0.25 {
                "PASS"
            } else if tail2m_pct < 1.0 {
                "WARN"
            } else {
                "FAIL"
            };
            report(
                lvl,
                "t0_wakeup_latency",
                &format!("p99_lt500us={p99_ok} tail_ge2ms={tail2m_pct:.3}% (ge8ms={ge8m} n={lat_n})"),
            );
        }
    } else {
        report("FAIL", "bpf_stats", "pinned stats map unreadable");
    }

    // 3. MPC LUT contracts & cool-class c0_cap == 0 invariant
    if let Some(lut) = read_mpc_lut_pinned() {
        let now = monotonic_ns();
        let active = (lut.flags & CHAOS_MPC_F_ACTIVE) != 0 && now < lut.lease_expire_ns;
        let therm_g = (lut.flags & CHAOS_MPC_F_THERM_GUARD) != 0;
        let bad_cool_cap = !therm_g
            && (lut.c0_perf_cap[0] != 0 || lut.c0_perf_cap[1] != 0 || lut.c0_perf_cap[3] != 0);
        if active && !bad_cool_cap {
            report(
                "PASS",
                "mpc_lut_contract",
                &format!(
                    "regime={} lease_rem={}ms c0_cap=[{},{},{},{}] hr=[{},{},{},{}]",
                    regime_name(lut.regime_id),
                    lut.lease_expire_ns.saturating_sub(now) / 1_000_000,
                    lut.c0_perf_cap[0], lut.c0_perf_cap[1], lut.c0_perf_cap[2], lut.c0_perf_cap[3],
                    lut.headroom_pct[0], lut.headroom_pct[1], lut.headroom_pct[2], lut.headroom_pct[3],
                ),
            );
        } else {
            report(
                "FAIL",
                "mpc_lut_contract",
                &format!(
                    "active={active} therm_guard={therm_g} c0_cap=[{},{},{},{}]",
                    lut.c0_perf_cap[0], lut.c0_perf_cap[1], lut.c0_perf_cap[2], lut.c0_perf_cap[3],
                ),
            );
        }

        // 4. RLS boundary pinning check (derived directly from THETA_MIN/THETA_MAX bounds)
        let em = EnergyModel::load_or_default();
        let (pinned_c0, pinned_gpu, pinned_leak) = rls_pinned_flags(&em.theta);
        let lvl = if em.rls_updates < 30 {
            "PASS"
        } else if !pinned_c0 && !pinned_gpu && !pinned_leak && em.ema_err_mw <= 450.0 {
            "PASS"
        } else if !pinned_gpu && em.ema_err_mw <= 700.0 {
            "WARN"
        } else {
            "FAIL"
        };
        report(
            lvl,
            "rls_energy_model",
            &format!(
                "updates={} ema_err={:.1}mW theta=[c0={:.2} c1={:.2} gpu={:.0} leak={:.1} base={:.0}] pinned=(c0:{pinned_c0},gpu:{pinned_gpu},leak:{pinned_leak})",
                em.rls_updates, em.ema_err_mw,
                em.theta[0], em.theta[1], em.theta[2], em.theta[3], em.theta[4]
            ),
        );
    } else {
        report("FAIL", "mpc_lut_contract", "mpc_lut map unavailable");
    }

    // 5. GPU devfreq/max_freq cool-unclamp & M21/M22 Shadow GPU UV
    let guard_probe = GpuMaxFreqGuard::discover();
    let top_hz = guard_probe.top_freq_hz();
    if let Some(cur_max) = GpuMaxFreqGuard::read_devfreq_max_hz() {
        let lvl = if top_hz == 0 || cur_max >= top_hz { "PASS" } else { "WARN" };
        report(
            lvl,
            "gpu_devfreq_max",
            &format!("cur={}MHz top={}MHz", cur_max / 1_000_000, top_hz / 1_000_000),
        );
    }
    if let Ok(uv_txt) = fs::read_to_string(CHAOS_GPU_UV_PATH) {
        let snap = parse_gpu_uv_snapshot(&uv_txt);
        let lvl = if snap.hfi_rejects > 0 {
            "FAIL"
        } else if snap.active && (!snap.shadow_enabled || snap.surf_uv) {
            "PASS"
        } else {
            "WARN"
        };
        report(
            lvl,
            "gpu_shadow_uv",
            &format!(
                "active={} shadow={} surf={} slots={} rb={} hfi_rejects={} sw={}",
                snap.active as u8,
                snap.shadow_enabled as u8,
                snap.surf_uv as u8,
                snap.gmu_slots,
                snap.rollbacks,
                snap.hfi_rejects,
                snap.switches
            ),
        );
    }

    // 6. M13 cache_extd autonomy & M15 wakeup governor health
    if let Ok(ce_proc) = fs::read_to_string("/proc/cache_ext") {
        let attached = ce_proc.contains("state=attached");
        let mm_line = read_sysfs("/data/adb/chaos/m13_mm.status").unwrap_or_default();
        let false_stressed = mm_line.contains("state=STRESSED")
            && mm_line.contains("demote=0")
            && mm_line.contains("d_cfail=0")
            && mm_line.contains("d_cscan=0")
            && mm_line.contains("d_astall=0");
        let lvl = if !attached {
            "FAIL"
        } else if false_stressed {
            "WARN"
        } else {
            "PASS"
        };
        report(
            lvl,
            "m13_cache_ext",
            &format!(
                "attached={attached} {}",
                if mm_line.is_empty() { "status=missing" } else { &mm_line }
            ),
        );
    }
    if let Ok(w_line) = read_sysfs(CHAOS_M15_STATUS_FILE) {
        let ok = w_line.contains("m15=true");
        report(if ok { "PASS" } else { "WARN" }, "m15_wakeup_gov", &w_line);
    }
    if let Ok(m_line) = read_sysfs(CHAOS_M27_STATUS_FILE) {
        let ok = m_line.contains("m27=true") && m_line.contains("paused=false");
        report(if ok { "PASS" } else { "WARN" }, "m27_hw_mpam", &m_line);
    }
    if let Ok(h_line) = read_sysfs(CHAOS_M35_STATUS_FILE) {
        let ok = h_line.contains("thp_fs=true");
        report(if ok { "PASS" } else { "WARN" }, "m35_hugetext_pmd", &h_line);
    }
    if let Ok(bf_txt) = fs::read_to_string("/proc/chaos_bpf_fault") {
        let flat = bf_txt.lines().collect::<Vec<_>>().join(" | ");
        let ok = bf_txt.contains("uffd_skip_alloc=1") && bf_txt.contains("uffd_sigbus_wake=1");
        report(if ok { "PASS" } else { "WARN" }, "m36_bpf_fault", &flat);
    }
    if let Ok(sy_txt) = fs::read_to_string("/proc/chaos_synth") {
        let mut lines = sy_txt.lines();
        let hdr = lines.next().unwrap_or("");
        let ready = hdr.contains("ready=1") && hdr.contains("w_xor_x=strict");
        let mut pass_slots = 0u32;
        let mut total_slots = 0u32;
        let mut total_hits = 0u64;
        let mut total_vfails = 0u64;
        for ln in lines {
            if !ln.starts_with("slot[") {
                continue;
            }
            total_slots += 1;
            if ln.contains("self_test=PASS") {
                pass_slots += 1;
            }
            for tok in ln.split_whitespace() {
                if let Some(v) = tok.strip_prefix("hits=") {
                    total_hits = total_hits.saturating_add(v.parse().unwrap_or(0));
                } else if let Some(v) = tok.strip_prefix("vfails=") {
                    total_vfails = total_vfails.saturating_add(v.parse().unwrap_or(0));
                }
            }
        }
        let lvl = if !ready || total_vfails > 0 {
            "FAIL"
        } else if pass_slots > 0 {
            "PASS"
        } else {
            "WARN"
        };
        report(
            lvl,
            "m19_synth_jit",
            &format!("ready={ready} slots={pass_slots}/{total_slots} hits={total_hits} vfails={total_vfails}"),
        );
    }

    // 7. M28 ARMv8.7-A native 1ms AMU telemetry & Anti-MemWall DVFS health
    if let Ok(amu_txt) = fs::read_to_string("/proc/chaos_amu") {
        let mut lines = amu_txt.lines();
        let hdr = lines.next().unwrap_or("");
        let ready = hdr.contains("amu_ready=1");
        let enabled = hdr.contains("enable=1");
        let dvfs = hdr.contains("dvfs_clamp=1");
        let mut samples = 0u64;
        let mut clamps = 0u64;
        for ln in lines {
            for tok in ln.split_whitespace() {
                if let Some(v) = tok.strip_prefix("samples=") {
                    samples = samples.saturating_add(v.parse().unwrap_or(0));
                } else if let Some(v) = tok.strip_prefix("clamps=") {
                    clamps = clamps.saturating_add(v.parse().unwrap_or(0));
                }
            }
        }
        let lvl = if ready && enabled && samples > 0 {
            "PASS"
        } else {
            "WARN"
        };
        report(
            lvl,
            "m28_native_amu",
            &format!("mode=native_amu ready={ready} en={enabled} dvfs={dvfs} samples={samples} clamps={clamps}"),
        );
    } else {
        report("PASS", "m28_native_amu", "mode=pmuv3_fallback (pre-0056 kernel)");
    }

    // 8. M29/M30 Hardware Direct Passthrough & In-Place Execution health
    if let Ok(dir_txt) = fs::read_to_string("/proc/chaos_direct") {
        let hdr = dir_txt.lines().next().unwrap_or("");
        let scmi_on = hdr.contains("scmi_direct=1");
        let blk_on = hdr.contains("blk_inplace=1");
        let ipi5_on = hdr.contains("ipi5_dedup=1");
        let handoff_on = hdr.contains("sync_handoff=1");
        let m30_present = hdr.contains("net_inplace=");
        let m30_ok = !m30_present || (hdr.contains("net_inplace=1") && hdr.contains("blk_prime=1"));
        let lvl = if scmi_on && blk_on && ipi5_on && handoff_on && m30_ok {
            "PASS"
        } else {
            "WARN"
        };
        report(lvl, "m29_hw_direct", hdr);
    } else {
        report("PASS", "m29_hw_direct", "absent (pre-0057 kernel)");
    }

    // 9. M30 Adreno 830 HWSCHED lock-free inline GMU submit health
    if let Ok(hw_txt) = fs::read_to_string("/sys/class/kgsl/kgsl-3d0/chaos_hwsched") {
        let hdr = hw_txt.lines().next().unwrap_or("");
        let en = hdr.contains("enable=1");
        let lvl = if en { "PASS" } else { "WARN" };
        report(lvl, "m30_gpu_hwsched", hdr);
    } else {
        report("PASS", "m30_gpu_hwsched", "absent (pre-M30 kgsl module)");
    }

    // 10. M34 Chaos Superblock Trace-JIT v4.0 health
    if let Ok(sb_txt) = fs::read_to_string("/proc/chaos_superblock") {
        let sum = parse_superblock_summary(&sb_txt);
        let lvl = if !sum.ready || !sum.wx_strict || !sum.bti || sum.total_vfails > 0 {
            "FAIL"
        } else if sum.enabled && sum.total_slots > 0 {
            "PASS"
        } else {
            "WARN"
        };
        report(
            lvl,
            "m34_superblock_jit",
            &format!(
                "ready={} en={} wx={} bti={} slots={}/{} traces={} hits={} deopts={} vfails={}",
                sum.ready, sum.enabled, sum.wx_strict, sum.bti,
                sum.pass_slots, sum.total_slots, sum.total_traces,
                sum.total_hits, sum.total_deopts, sum.total_vfails
            ),
        );
    } else {
        report("PASS", "m34_superblock_jit", "absent (pre-0060 kernel)");
    }

    println!("chaos audit: summary fails={fails} warns={warns}");
    if fails == 0 { 0 } else { 1 }
}

fn rls_pinned_flags(theta: &[f64; energy::RLS_DIM]) -> (bool, bool, bool) {
    let pinned_c0 =
        theta[0] <= energy::THETA_MIN[0] + 0.05 || theta[0] >= energy::THETA_MAX[0] - 0.05;
    let pinned_gpu =
        theta[2] <= energy::THETA_MIN[2] + 50.0 || theta[2] >= energy::THETA_MAX[2] - 100.0;
    let pinned_leak =
        theta[3] <= energy::THETA_MIN[3] + 2.0 || theta[3] >= energy::THETA_MAX[3] - 5.0;
    (pinned_c0, pinned_gpu, pinned_leak)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SuperblockSummary {
    header: String,
    enabled: bool,
    ready: bool,
    wx_strict: bool,
    bti: bool,
    pass_slots: u32,
    total_slots: u32,
    total_traces: u32,
    total_hits: u64,
    total_deopts: u64,
    total_fallbacks: u64,
    total_vfails: u64,
}

fn parse_superblock_summary(txt: &str) -> SuperblockSummary {
    let mut lines = txt.lines();
    let hdr = lines.next().unwrap_or("").trim().to_string();
    let mut sum = SuperblockSummary {
        enabled: hdr.contains("enable=1"),
        ready: hdr.contains("ready=1"),
        wx_strict: hdr.contains("w_xor_x=strict"),
        bti: hdr.contains("bti=yes"),
        header: hdr,
        ..Default::default()
    };
    for ln in lines {
        if !ln.starts_with("sb[") {
            continue;
        }
        sum.total_slots += 1;
        if ln.contains("self_test=PASS") {
            sum.pass_slots += 1;
        }
        for tok in ln.split_whitespace() {
            if let Some(v) = tok.strip_prefix("traces=") {
                sum.total_traces = sum.total_traces.saturating_add(v.parse().unwrap_or(0));
            } else if let Some(v) = tok.strip_prefix("hits=") {
                sum.total_hits = sum.total_hits.saturating_add(v.parse().unwrap_or(0));
            } else if let Some(v) = tok.strip_prefix("deopts=") {
                sum.total_deopts = sum.total_deopts.saturating_add(v.parse().unwrap_or(0));
            } else if let Some(v) = tok.strip_prefix("fallbacks=") {
                sum.total_fallbacks = sum.total_fallbacks.saturating_add(v.parse().unwrap_or(0));
            } else if let Some(v) = tok.strip_prefix("vfails=") {
                sum.total_vfails = sum.total_vfails.saturating_add(v.parse().unwrap_or(0));
            }
        }
    }
    sum
}

fn cmd_superblock(args: &[String]) -> i32 {
    const SB_PROC: &str = "/proc/chaos_superblock";
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "status" => match fs::read_to_string(SB_PROC) {
            Ok(txt) => {
                print!("{txt}");
                0
            }
            Err(e) => {
                eprintln!("chaos superblock: {SB_PROC} unavailable ({e})");
                1
            }
        },
        "on" => match fs::write(SB_PROC, "1\n") {
            Ok(_) => {
                println!("chaos superblock: enabled");
                0
            }
            Err(e) => {
                eprintln!("chaos superblock: enable failed ({e})");
                1
            }
        },
        "off" => match fs::write(SB_PROC, "0\n") {
            Ok(_) => {
                println!("chaos superblock: disabled");
                0
            }
            Err(e) => {
                eprintln!("chaos superblock: disable failed ({e})");
                1
            }
        },
        "bench" | "rebalance" | "reset_stats" => match fs::write(SB_PROC, format!("{sub}\n")) {
            Ok(_) => {
                if let Ok(txt) = fs::read_to_string(SB_PROC) {
                    print!("{txt}");
                }
                0
            }
            Err(e) => {
                eprintln!("chaos superblock: {sub} failed ({e})");
                1
            }
        },
        "disable" | "enable" => {
            let Some(name) = args.get(1) else {
                eprintln!("usage: chaos superblock {sub} <name>");
                return 1;
            };
            match fs::write(SB_PROC, format!("{sub} {name}\n")) {
                Ok(_) => {
                    println!("chaos superblock: {sub} {name} ok");
                    0
                }
                Err(e) => {
                    eprintln!("chaos superblock: {sub} {name} failed ({e})");
                    1
                }
            }
        }
        _ => {
            eprintln!("usage: chaos superblock <status|on|off|bench|rebalance|reset_stats|disable <name>|enable <name>>");
            1
        }
    }
}

fn usage() {
    let _ = writeln!(
        io::stderr(),
        "usage:\n\
         \x20 chaos start [auto|balanced|performance|powersave] [--legacy]\n\
         \x20 chaos guard [--daemon] [--no-mpc] [auto|balanced|performance|powersave]\n\
         \x20 chaos stop\n\
         \x20 chaos verify\n\
         \x20 chaos audit\n\
         \x20 chaos status | stats\n\
         \x20 chaos config\n\
         \x20 chaos profile <auto|balanced|performance|powersave>\n\
         \x20 chaos tune <key=val> [key2=val2 ...]\n\
         \x20 chaos mpc <status|on|off|reset-rls>\n\
         \x20 chaos frame <status|watch [secs]|on|off|audit [secs]>\n\
         \x20 chaos vrs <status|auto|1x1|2x1|2x2|off|app <pkg>|clear>\n\
         \x20 chaos wakeup <status|on|off>\n\
         \x20 chaos mpam <status|on|off>\n\
         \x20 chaos hugetext <status|on|off|apply <pid>>\n\
         \x20 chaos bpf-fault <status|on|off|reset>\n\
         \x20 chaos energy\n\
         \x20 chaos superblock <status|on|off|bench|rebalance|reset_stats|disable <name>|enable <name>>\n\
         \x20 chaos gpu-uv <status|shadow <1..6>|strict <1..6>|surf <0|1>|step <0..8>|apply-learned|reset|learn-reset>\n\
         \x20 chaos bench abba [--secs N]"
    );
}

#[no_mangle]
pub extern "C" fn chaos_rust_main(argc: i32, argv: *const *const u8) -> i32 {
    let mut args = Vec::with_capacity(argc.max(0) as usize);
    for i in 0..argc.max(0) as usize {
        let ptr = unsafe { *argv.add(i) };
        if ptr.is_null() {
            continue;
        }
        let s = unsafe { CStr::from_ptr(ptr as *const std::ffi::c_char) };
        args.push(s.to_string_lossy().into_owned());
    }

    if args.len() < 2 {
        usage();
        return 1;
    }
    match args[1].as_str() {
        "start" => {
            let mut prof: Option<&str> = None;
            let mut legacy = false;
            for a in &args[2..] {
                if a == "--legacy" {
                    legacy = true;
                } else if prof.is_none() {
                    prof = Some(a.as_str());
                }
            }
            cmd_start(prof, legacy)
        }
        "guard" => cmd_guard(&args[2..]),
        "stop" => cmd_stop(),
        "verify" => cmd_verify(),
        "audit" => cmd_audit(),
        "status" | "stats" => cmd_status(),
        "config" => cmd_config(),
        "profile" => {
            if args.len() < 3 {
                eprintln!("usage: chaos profile <auto|balanced|performance|powersave>");
                return 1;
            }
            cmd_profile(&args[2])
        }
        "tune" => cmd_tune(&args[2..]),
        "mpc" => cmd_mpc(&args[2..]),
        "frame" => cmd_frame(&args[2..]),
        "vrs" => cmd_vrs(&args[2..]),
        "wakeup" => cmd_wakeup(&args[2..]),
        "mpam" => cmd_mpam(&args[2..]),
        "hugetext" => cmd_hugetext(&args[2..]),
        "bpf-fault" => cmd_bpf_fault(&args[2..]),
        "energy" => cmd_energy(),
        "superblock" => cmd_superblock(&args[2..]),
        "gpu-uv" => cmd_gpu_uv(&args[2..]),
        "bench" => {
            if args.get(2).map(|s| s.as_str()) == Some("abba") {
                cmd_bench_abba(&args[3..])
            } else {
                eprintln!("usage: chaos bench abba [--secs N]");
                1
            }
        }
        other => {
            eprintln!("chaos: unknown command '{other}'");
            usage();
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_presets_and_tune_validation() {
        let mut cfg = get_profile_preset("auto").unwrap();
        assert_eq!(cfg.t3_uclamp_max, 384);
        assert_eq!(cfg.headroom_pct, 112);

        apply_tune_pairs(&mut cfg, &["headroom_pct=116".into(), "t3_uclamp_max=320".into()]).unwrap();
        assert_eq!(cfg.profile_id, PROFILE_CUSTOM);
        assert_eq!(cfg.headroom_pct, 116);
        assert_eq!(cfg.t3_uclamp_max, 320);

        assert!(apply_tune_pairs(&mut cfg, &["headroom_pct=999".into()]).is_err());
        assert!(apply_tune_pairs(&mut cfg, &["nonexistent=1".into()]).is_err());
    }

    #[test]
    fn test_normalize_and_cpulist() {
        assert_eq!(sysfs::normalize_knob_val("enabled=3\n"), "3");
        assert_eq!(sysfs::normalize_knob_val("0\t0  0\n"), "0 0 0");
        assert!(topo::cpulist_contains("0-5", 3));
        assert!(!topo::cpulist_contains("0-5", 6));
        assert!(topo::cpulist_contains("6,7", 7));
    }

    #[test]
    fn test_parse_superblock_summary() {
        let sample = "\
enable=1 ready=1 rx_arena=ok bti=yes w_xor_x=strict ver=4.0 slots=3/8 arena_kb=64
sb[0] vma_range_sb       dispatch=rcu_bloom   state=on traces=12 ir_ops=156 insns=340 gen=5 bank=1 swap_us=182 self_test=PASS hits=84210 deopts=310 fallbacks=12 hit_pct=99.6% vfails=0 hex=d503245f
sb[1] dcache_rcu_sb      dispatch=rcu_bloom   state=on traces=16 ir_ops=210 insns=488 gen=8 bank=0 swap_us=215 self_test=PASS hits=120500 deopts=420 fallbacks=5 hit_pct=99.6% vfails=0 hex=d503245f
sb[2] selinux_inode_sb   dispatch=static_call state=on traces=10 ir_ops=66 insns=164 gen=2 bank=1 swap_us=94 self_test=PASS hits=55300 deopts=90 fallbacks=0 hit_pct=99.8% vfails=0 hex=d503245f
";
        let sum = parse_superblock_summary(sample);
        assert!(sum.enabled && sum.ready && sum.wx_strict && sum.bti);
        assert_eq!(sum.total_slots, 3);
        assert_eq!(sum.pass_slots, 3);
        assert_eq!(sum.total_traces, 38);
        assert_eq!(sum.total_hits, 260010);
        assert_eq!(sum.total_deopts, 820);
        assert_eq!(sum.total_fallbacks, 17);
        assert_eq!(sum.total_vfails, 0);
    }

    #[test]
    fn test_rls_pinned_flags_match_energy_model_bounds() {
        assert_eq!(rls_pinned_flags(&energy::THETA_PRIOR), (false, false, false));
        let mut valid_low_c0 = energy::THETA_PRIOR;
        valid_low_c0[0] = 2.50;
        assert!(!rls_pinned_flags(&valid_low_c0).0);

        let mut lo = energy::THETA_PRIOR;
        lo[0] = energy::THETA_MIN[0];
        assert!(rls_pinned_flags(&lo).0);

        let mut hi = energy::THETA_PRIOR;
        hi[0] = energy::THETA_MAX[0];
        assert!(rls_pinned_flags(&hi).0);
    }
}
