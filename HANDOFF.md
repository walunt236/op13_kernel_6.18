# 交接说明（2026-12-27）

fork 的长期说明在 [FORK.md](FORK.md)。这里写交接时的状态、环境迁移、约定和没做完的事。

## 现状

- `main` 是唯一的工作分支（`origin/main` 最新代码提交 **`f39100c`（M17）**）；手机 `adb-ba46281e` 当前运行 **`6.18.70-oneplus13-4k-aosp17`**（构建时间 `Sat Dec 26 13:03:15 UTC`，仍为 M17 之前的内核：`walt=loaded`、`nohz_full=off`），用户态已部署兼容 M17 的 `chaos` KSU 套件（`state=enabled`、`ops=chaos`、`mode=native-gated`、`nr_rejected=0`、`mpc_lut_coverage=98.3%`、`pred=1069mW / meas=1021mW`、`dvfs_saved=69.8%`、`nohz_prime_inf=0`）。
  - **M1–M17 仓库演进总览（详见 [docs/MOONSHOT_ROADMAP.md](docs/MOONSHOT_ROADMAP.md) 与 `git log`）**：
    - **M1–M5**：`chaos` v9.0 闭环能耗模型 + 约束 MPC（`opt/chaos/`）；`rust_memcomp` 纯 Rust 分层压缩 + 64 分片去重 + 自适应 ZSTD（`0022`）；`markov_prefault` 64KB `CONTPTE` 推测预读（`0041`）；`ufs_bbr` UFS 4.0 MCQ 块调度器（`0042`）；`chaos_userland` 核心库 Oryon-1 + IR-PGO + Full-LTO 重铸（`libz`/`liblz4` 及 5 核心库已实机验收）。
    - **M6–M10（`ff4490d`、`3701d34`、`0ae0af1`）**：双 12MiB L2 PMU 隔离 + LLCC SCID32 SCMI（`0045` + QCOM SCMI `rx_size=0` 修复解锁 `-ERANGE`）；Zero-TZ Adreno 830 GPU governor；Zero-IPI Sync Binder + 锁持有者直传（`0046`）；ARM64 NEON SIMD `memcomp` v2（`0023`）；Zero-kworker dm-verity/EROFS T0 iopoll + 3 级混合轮询退避防 `kverityd` 饥饿（`0047`）。
    - **M11–M12（`f64db5d`、`a7bca2f`、`6e2b55c`、`f7c87d9`、`80219c9`）**：Adreno 830 Race-to-Pace GPU governor 与 GPU-bound CPU 裁剪；Frame-Time 闭环全 SoC Pareto 引擎 + 通用 SDE CRTC 观测器 + 低帧率环境 GIF/视频防误 boost 过滤 + `CLOCK_BOOTTIME` 休眠与背光阶跃 RLS 卫生控制。
    - **M13–M16（`432485e`、`0ed777f`）**：`cache_ext` 回缺页锁风暴修复与碎片治理（M13）；`chaos_vrs` 按应用 opt-in 的 Vulkan VRS 层（M14）；`qcom_lpm` + 后台 `timerslack_ns` 唤醒合并（M15）；零重启 KonaBess GPU ARC 欠压 sysfs `/sys/class/kgsl/kgsl-3d0/chaos_gpu_uv` + GMU 故障自动回滚原厂电压（M16）。
    - **M17（`f39100c`，待编包刷机）**：摘除 `sched-walt` 及 12 个调度寄生模块（共 13 个 KO，`opt/mods-drop.txt`），启用 `CONFIG_NO_HZ_FULL=y` + `CONFIG_RCU_NOCB_CPU=y` + `nohz_full=6-7` 并关闭 `CONFIG_SCHEDSTATS`（保留 `CONFIG_SCHED_INFO=y` via `TASK_DELAY_ACCT`）；`opt/chaos/*` 兼容无 WALT 回退并新增 Prime 核（CPU 6–7）Dekker 有序 `SCX_SLICE_INF` 无 tick 路径（`STAT_NOHZ_INF`）。
  - **以下保留 Run #119–#131 历史基线档案**：
  - Linux **6.18.68**，Full LTO（补齐 `load-pre`/`constraint-elimination`）+ B1 VP + CS-PGO + 2MB `TEXT_HOT` + `CONFIG_CFI=n` + `SHADOW_CALL_STACK=n`（释放 `x18`，硬件 PAC 在位）+ `HARDENED_USERCOPY=n` + `memcomp` 64B 展开 + `binder_debug` 宏短路 + 68s `fast_relink` + `HDR_SCHEME=3`。
  - **Tier 1（Run #119 起）**：`SLAB_FREELIST_HARDENED=n`、`SLAB_FREELIST_RANDOM=n`、`KASAN=n`、`KFENCE=n`、`SCHED_CLASS_EXT=y`。6.18 黑名单：`INIT_STACK_ALL_ZERO=y` 不可关；另永久禁用 `IOMMU_DEFAULT_DMA_LAZY`。（*注：`CONFIG_SCHEDSTATS` 原列为不可关；M17 `f39100c` 已改为关闭 `CONFIG_SCHEDSTATS=n` 并通过 `TASK_DELAY_ACCT` 保留 `CONFIG_SCHED_INFO=y`，待 M17 内核上机启动验证。*）
  - **工程 #1 SLUB Sheaves Everywhere（Run #120 已闭环，`13a5a27`）**、**工程 #2 原生 Rust Binder + Oplus Hans 桥接（Run #123 已闭环，`ad565f9`）**、**工程 #4 Per-VMA 无锁扩展（补丁已就位并本地 `clang-22` 零警告验毕，待用户手动触发 `gki_only` 编包）**：
    - `SCHED_MM_CID` 核实：`CONFIG_SCHED_MM_CID` 依赖 `CONFIG_RSEQ`，本机 GKI 已关 `CONFIG_RSEQ=n`（Android Bionic 不用 `rseq`），上下文切换本就零 `mm_cid` 开销，不引入死代码。
    - `opt/memcomp/0020-mm-memcomp-handle-fault-under-vma-lock.patch`：打通 `do_swap_page()` → `memcomp_load()` 直接在 `FAULT_FLAG_VMA_LOCK` 下执行（补齐 `mc16_load()` 入口 `vmf_anon_prepare()` 护栏），消灭全机 6.24 GB `memcomp` 压缩匿名页重缺页时退回全局 `mmap_read_lock` 重试的双重缺页惩罚。
    - `opt/patches/0027-mm-madvise-per-vma-lock-cold-pageout-willneed.patch`：将 `MADVISE_VMA_READ_LOCK` 扩展至 `MADV_COLD`、`MADV_PAGEOUT`、`MADV_WILLNEED`（文件/swap/shmem 全覆盖，文件预读 `vfs_fadvise()` 释放 VMA 读锁免重拿 `mmap_read_lock`），并在 `mm/madvise.c` `get_untagged_addr()` 内直接对 `IS_ENABLED(CONFIG_ARM64)` 走 `untagged_addr()` 让 `lmkd`/`athena` 跨进程 `process_madvise()` 单 VMA 免拿 `mmap_read_lock`（零头文件改动，`MODVERSIONS=n` 下 `HDR_HASH` 零变化）。
    - **纯 AnyKernel3 跨 OTA 卡刷线路（`opt/pack_ak3.sh` + `opt/ak3/anykernel.sh` + `.github/workflows/build-local.yml`）**：
      - 因静态镜像的固定安全补丁日期在跨 OTA 降级时会导致 KeyMint/FBE 拒绝解密 `/data`，已**彻底移除 `boot-full-flash-avb.img` / `opt/pack_avb.sh` / `opt/avb-props.conf` / `device/op13/stock/avb-stock.txt`**，CI 仅产出并归档 `op13-6.18-ak3.zip`（~47 MiB，含 `.sha256`，归档进 `out-latest/` 与 `out-runs/<run>-<sha>/`）。
      - 锁定 `osm0sis/AnyKernel3` `master@41f04bd` 脚本 + 官方纯 64 位 `arm64-tools@cc7d2ce` 二进制（SM8750 Oryon 不支持 32 位 EL0，硬校验全部 7 个工具为 `AArch64 ELF`）；`magiskboot` v31.1 实机对原厂 `boot` 实测确认不误拆 75.5 MiB 内核、精确平移 96 MiB `AVBf` footer 至 `75546624` 并以 `PATCH_VBMETA_FLAG=0` 原样保留当次 ColorOS OTA 的 `com.android.build.boot.{os_version,security_patch,fingerprint}`（`Flags: 0`）。
    - 零头文件/结构体/KMI ABI 变动，可直接跑 `mode=gki_only` + `memcomp=true` + `lto=full`（~3 分钟快编，仅产出 `op13-6.18-ak3.zip`）。
  - **工程 #3 自研通用多场景 `sched_ext` 调度器 `chaos`（Run #130 内核原生门控 + 语义桥接 + v5.3 `auto` 重型日用与 PMU 双反超原厂闭环）**：
    - **内核地基补丁**：
      - `opt/patches/0024-sched-fair-skip-vendor-newidle-balance-when-scx-enabled.patch`（`ecf3834`，防 WALT newidle 活锁）。
      - `opt/patches/0025-sched-cpufreq-add-chaos-governor-for-scx.patch`（`5c9acee`，内置 1:1 `cpufreq_chaos` + EM 跳低效频点 + sysfs 防死锁）。
      - `opt/patches/0026-sched-ext-chaos-sensor-bridge.patch`（`352972a`，无锁只读语义桥：`chaos_vendor_{task,frame}_hint_fn` + `scx_bpf_chaos_{task,frame}_hint` kfunc，零 `task_struct` 改动、零 BTF 膨胀）。
      - `opt/vendor_fix.py`（20 条锚点，`op13` 树 `scx_switched_all()` 门控 + `android_vh_scx_enabled` 异步解锁 + 传感器注册）+ `opt/walt_chaos_gate.py`（`sched-walt` 含 `core_ctl` `PAUSE_SBT` 门控 + `sched-penalty` 门控）+ `opt/apply_inject.py`（20 条 `OP13FIX` 硬核对）。
    - **`chaos` v5.8（`opt/chaos/`，Stage 3A 热节流动态算力 + Stage 4 自动拓扑/EM 推导 + `cpu0` 静置合并，零内核重编、`TEXT_SIZE=00000000`、零 `scx_bpf_cpu_rq` 弃用告警）**：
      - **v5.8 三项核心升级**：
        1. **Stage 4 硬件无关自动拓扑 / EM 推导（`chaos.c` + `.rodata`）**：启动期读取 `sysfs` `cpu_capacity` 与 `policy*/cpuinfo_{min,max}_freq`（优先读 `debugfs/energy_model` 跳低效 OPP，未挂载时保留 SM8750 C0 `384→556.8 MHz` 回退），动态填充 `skel->rodata->topo_*`（JIT 零开销立即数）；实机自动识别 `topo=c0:0x3f(836,fmin=161) c1:0xc0(1024,fmin=254)`。
        2. **Stage 3A 热节流动态算力感知（`chaos.bpf.c`）**：每 `16ms` 通过 `bpf_per_cpu_ptr` + `bpf_probe_read_kernel` 融合读取 `cpufreq_cpu_data->max/cpuinfo.max_freq`（覆盖 ColorOS `horae`/`thermal-engine`/`scaling_max_freq` 软限频）与 `hw_pressure`（覆盖高通硬件 LMh）；当 `e1 <= e0 + 40` 时主动抑制 C1 晋升（`STAT_THERM_C1_AVOID`），当 C0 亦被热限频时提前按 `e0 * 90%` 动态计算 `dyn_promo`；终版移除已弃用的 `scx_bpf_cpu_rq()` 调用实现零 dmesg 弃用提示。**实机 3s 确定性压测**：将 `policy6/scaling_max_freq` 临时压至 `2246400` 时 **`therm_c1_avoid` 从 `0 → 1,823`（`DELTA_AVOID=1823`）**，`nr_rejected=0`、`DMESG_ERR=0`。
        3. **`cpu0` 静置合并 & 保持最优 `1000/3000us` C0 + `1500/0us` C1**：`do_pack` 使用 `claim_idle_mask(pm)` 优先将轻量/后台合并至 `cpu0`；经实测 `dn0=2000us` 会使 `xscroll` `C0_trans` 从 `299→400.5/s` 且 `C0 Cliff` 从 `2.0→4.2%`，终版已回调并热生效为 `dn0=3000us`；配对实测（`power_ab_v58_vs_walt.txt`，31°C 热态下 `dn0=2000us` 采样）：`idle` 中位功耗 **`1,123.2 mW` 反超 `walt`（`1,137.6 mW`）** 且 4 颗监控核 `PC` 深睡全胜 `walt`（`cpu0/1 85.9/87.2%` vs `83.0/85.7%`、`cpu6/7 89.5/89.3%` vs `86.6/86.6%`），`xscroll` 仍省 **`-90.6 mW`**（`3,345.9` vs `3,436.5 mW`）。
      - **KSU 模块 `chaos_sched` v5.8（终版已无风险热同步，未触发 `chaos stop`）**：`chaos-ksu.zip`（`1,310,045` B，SHA256 `51bde500af6c5a1aaff447d783e3824e5a6cd77f3c74e6e2e822794cb2d432df`）、`bin/chaos`（`3,088,400` B，SHA256 `e62c07f6c8be8b6fcb44d0912cb65f4191fcff1265d8d6b87a20288327f2b88d`）已同步手机 `/data/adb/modules/chaos_sched/`（`version=v5.8`、`versionCode=580`）与 D 盘 `_wsl_chaos_backup/chaos_build/`，现机运行态已通过 `sysfs` 热切 `policy0/chaos/down_rate_limit_us=3000`。
    - **`chaos` v5.7（历史基线，`opt/chaos/`）**：
      - **v5.7 四项精准能效重构（零内核重编，`TEXT_SIZE=00000000`）**：
        1. **非对称簇级 SCMI 调频合并（`chaos.c` + `chaos.bpf.c`）**：`policy0`（C0）设为 `up=1000us / down=3000us`（根治 2,040 Hz 微空闲锯齿抖频），`policy6`（C1）设为 `up=1500us / down=0us`（保留 100–250ms Prime 空闲零 NOHZ 锁频瞬降）；`DVFS_MIN_INTERVAL_NS` 升至 `1ms`、`dvfs_deadband` 升至 `52`；`umin < 800` 时禁止绕过限流直冲 `1024`。
        2. **防 `Fmax` 电压悬崖失控**：`eval_task()` 新建 `lat_sens` 线程种子从 `384` 降至 `260`；`cctx_rollover_slow()`/`chaos_stopping()` 饱和门槛 `raw >= 780 → 850`、增幅 `cap>>2+80 → cap>>3+48`；`chaos_tick()` `heavy_sat` 门槛 `400 → 580`、`cpu_hot` `4ms/75% → 6ms/85%`、`sustained` `2.5ms → 3.5ms` 并软化 EWMA 跃升；非游戏 `frame_boost` 上限 `headroom=110%`、`f_floor` 甜点收敛 `[280, 450]`（`960–1555 MHz`）。
        3. **收紧 C1 Prime 过度唤醒**：`c1_promote=760 / c1_demote=540 / c1_promote_uclamp=640 / c1_stay_ms=20`；`vendor_heavy` 降门限仅对 `GAME`（`>=120`）或高负载 `SF`（`>=420`）生效；收紧 `chaos_select_cpu()` C1 溢出及 `chaos_dispatch()` C1 窃取条件（`steal_min=2`，`PROFILE_AUTO` 仅高 `fputil>=420` 降至 `1`）。
        4. **早期 `SCX_WAKE_SYNC` 共址**：在 `!want_c1` 分支检查 `do_pack`/`c0_idle` 前将轻量同步唤醒（`T3/T1` 或 `util<280` 且唤醒者 `util<450`）共址至唤醒者热 L1d C0 核（受 `sync_streak < 3` 保护），避免吵醒深睡 `cpu1`。
      - **KSU 模块 `chaos_sched` v5.7**：`chaos-ksu.zip`（`1,297,037` B，SHA256 `a30b5423081d83e13242a3be4fb21c793406bec9ff05ea67c3851008b58c39e0`）、`bin/chaos`（`3,022,864` B，SHA256 `ae0a6b35e3d63fdcdece7cf5205277a152bc8d03990ebfffc32e05c13957909a`）已同步手机 `/data/adb/modules/chaos_sched/` 与 D 盘 `_wsl_chaos_backup/chaos_build/`（`version=v5.7`、`versionCode=570`、`profile=auto`、`DMESG_ERR=0`）。
      - **无线 ADB 受控双电芯真机功耗 A/B 实测（`brightness=450` 手动，`2*I*V`，`power_ab_v57_vs_walt.txt`，配对同场 `walt` + 对比 `v5.6` 前代）**：
        - **`idle`（桌面静置）**：`chaos v5.7` **`1,080.9 mW`（中位 `1,051.3 mW` / `300.0 mA` 双电芯）** vs 配对 `walt` `1,017.7 mW`（中位 `1,013.0 mW` / `282.3 mA`）vs `v5.6` `1,161.3 mW`；`C0_trans` **`167.3 → 21.1/s`（`-87.4%`）**，`C1_trans` `11.5 → 0.0/s`，`C0 Cliff(>=2745M)` `1.5% → 0.3%`，差距从 `+127.2 mW (+12.3%)` 缩窄至 `+63.2 mW (+6.2%，中位 +38.3 mW / +3.8%)`。
        - **`xscroll`（X 120Hz 20 次滑动，配对高负载信息流 GPU P99=8–9ms）**：`chaos v5.7` **`3,077.8 mW`（`864.1 mA`）** vs 配对 `walt` **`3,491.1 mW`（`982.4 mA`）** = **省 `-413.3 mW`（`-11.8%`）**（`v5.6` 基线 `3,545.0 mW`）；`C0_trans` **`2,040.1 → 299.1/s`（`-85.3%`）**，`C1_trans` **`86.4 → 10.4/s`（`-88.0%`）**，`C0 Cliff` **`12.2% → 2.0%`**（优于 `walt` `3.6%`），`C1 Cliff` `5.2% → 2.3%`（优于 `walt` `2.9%`），`cpu0/1 PC` `24.9%/25.8% → 29.2%/34.1%`（优于 `walt` `20.4%/26.8%`），`cpu6` 活跃 `9.5% → 5.9%`；流畅度对等（`Jank 1.03%` vs `0.98%`，`P90/P95 10/11ms` 优于 `walt` `11/12ms`，`GPU P99 8ms` 优于 `walt` `9ms`）。
        - **`xread`（X 静置阅读）**：`chaos v5.7` `1,152.1 mW`（中位 `1,045.2 mW`），`C0_trans` `109.0 → 26.3/s`，`C1_trans` `2.0 → 0.1/s`，**`C1 4089M` `3.3% → 0.0%`**（`C1 Fmin=100.0%`）。
    - **`chaos` v5.6（历史基线，`opt/chaos/`）**：
      - **v5.6 五项精准微架构与能效升级**：
        1. **实机 SM8750 EM 精确 Fmin 阈值**：`CHAOS_C0_FMIN_PERF = 160U`（对应 `556.8 MHz perf=131/836*1024`）、`CHAOS_C1_FMIN_PERF = 241U`（对应 `1017.6 MHz perf=241`），彻底消除落入 Fmin 档的无效 `scx_bpf_cpuperf_set()` 往返调用。
        2. **多核 SCMI 升频毛刺合并（`up0=up6=200us, dn0=dn6=0us`）**：保持 `down=0us` 零 NOHZ 锁频风险，用 0.2 ms 簇级升频合并不留体感延迟，将冷启调频狂飙砍掉 `-48%`、静置调频砍 `-32%`、冷启/UI 硬件 EM 等效功耗直降 `-9.3% ~ -11.2%`。
        3. **静置非交互微脉冲防抖 + 饱和阈值对齐（`raw >= 780`）+ 高频死区自适应（`prev >= 640` 时死区 `+20`）**：交互/帧敏感/高目标任务保持 0 µs 瞬升，仅拦 `prev==0` 后 500 µs 内的非交互微小脉冲；对齐 `chaos_tick`（75%）与 `cctx_rollover_slow`/`chaos_stopping`（76%）消除重载锯齿。
        4. **`chaos_select_cpu()` 单核绑定快路径**：对 `p->nr_cpus_allowed == 1`（`kworker/N`、`ksoftirqd/N`、`erofs_worker/N`）直接跳过 `scx_bpf_get_idle_cpumask()` + `put_cpumask()` 探测。
        5. **升级 [bench_realworld.sh](opt/chaos/bench_realworld.sh) 硬件功耗口径**：内置从实机 `debugfs/energy_model/cpu{0,6}` 提取的 16+16 档精确 EM 功耗表 + `cpuidle state0 (WFI) / state1 (PC)` 逐核深睡与唤醒率统计，有线 USB 充电下 100% 免疫充电电流干扰。
      - **继承 v5.4/v5.5 全部核心基石**：0 个 `.text` 子程序（`TEXT_SIZE=00000000`，根治 ARM64 `Oops - FPAC`）、零 `bpf_timer`（根治 ABBA 死锁）、`dsq_enq_ts[8]` 500 µs 宽限窗、`c1_last_down_ts` 4ms 双簇降频门控、C0 EM 拐点 `700/480`、活动帧 `fputil` C0 地板（`1152–1996 MHz`）、零 kfunc 既闲核快返。
      - **最新 `chaos` v6.1（`chaos-GPU + PMU` 异构联合 + 微架构 IPC/内存墙感知，Mega-Project #5 & #6，已同步 `/data/adb/modules/chaos_sched/`、`TEXT_SIZE=00000000`）**：
        - **#6 硬件 PMU 微架构感知（v6.1）**：通过 `armv8_pmuv3`（`type=10`）在全 8 核挂载零子程序 `BPF_F_PRESERVE_ELEMS` `perf_event_array`（`cpu_cycles=0x0011`、`inst_retired=0x0008`、`stall_backend_mem=0x4005`）+ `SEC("tp/sched/sched_switch")` 采样（≥0.5ms 窗口、≥200k 周期、2ms 节流、零常驻）；热调开关 `pmu_synergy`（`0/1`）。**内存墙任务**（`mem_stall>=45% && ipc<=90`）抑制盲冲 C1 并将 C0 封顶 `740`/`headroom=104%` 省电；**高 IPC 算力任务**（`ipc>=220 && mem_stall<=20%`）下调 C1 晋升阈值 `80` 提前吃 Prime。
        - **#5 `chaos-GPU`（v6.0）**：新增 6 个 `SEC("tp/kgsl/*")` 零子程序跟踪点（`kgsl_gpubusy` / `kgsl_pwrlevel` / `kgsl_issueibcmds` / `kgsl_waittimestamp_{entry,exit}` / `kgsl_thermal_constraint`）+ `gpu_state` map + 热调开关 `gpu_synergy`（`0/1`）；GPU 围栏唤醒（8ms）与提交（32ms）升为 `TIER_INTERACTIVE`，GPU-bound 场景（`util_ewma>=780`、`freq>=525MHz`、`wait_ewma>=2.5ms`）抑制盲冲 C1 并将 C0 封顶 `720`/`headroom=104%` 省电。
        - **实机 `chaos verify` 验收**：修复 `SCX_OPS_ATTACH()` 重复 attach bug（显式 `bpf_program__set_autoattach(..., false)`）及 ARM64 PMU `exclude_idle=1` 限制；实机验证 **`chaos verify: OK (bpf_load=0 kgsl_tp=6/6 pmu_cpus=8/8 pmu_samples=656 avg_ipc=1.18 avg_mem=1% gpu_busy=18% gpu_samples=1)`**，`dmesg` 零报错。
        - 产物：`chaos`（`3,153,936` B，SHA256 `7755250be0963bd19771ef7bcb235e55a1174ebadaa103942f610b0d6f7b9440`）、`chaos-ksu.zip`（`1,324,753` B，SHA256 `cfc451c3e7003dde2342012f5489d9927964595589f29c689eb6546fbf7d1e55`）。
      - **运行态伴生零常驻 KSU 模块 `chaos_runtime` v2.1（`opt/chaos_runtime/`，SHA256 `67cbe7998f8715e7bb34d606e8a275bef20e5e2934071f5d2ad81a95a27d0b1d`，`9,124` B，已合入原 `qcom_opt` v2.4.2 并在手机卸载 `qcom_opt`，同步 `/data/adb/modules/chaos_runtime/` 与 D 盘备份）**：
        - **全分区 S+A 级实证收敛（v2.1）**：解锁 Adreno 830 `160 MHz` 轻载地板（`min_pwrlevel/default_pwrlevel=13`、`kgsl-busmon/min_freq=160000000`、`idle_timer=64ms`，实测静置实时驻留 `clk=160 MHz`，零 GPU 报错）；关闭 `oplus_irq_hook_on=0`、`oplus_alarmtimer_hook_on=0`、`sd[a-f]/queue/iostats=0`、`ostats_tpd`（`stopped`）、蓝牙 HCI/btsnoop 后台落盘（`cache_hcilog_mode=0`、`cache_hcilog_allow_all_devices=0`、`switch_log.enable=false`、`btsnooplogmode=disabled`）、`textureview.monitor.enabled=false`、`need_log=0`；通过 NoMount `post-fs-data.sh` 热重定向 `/my_product/etc/DexConfig/android_dexopt_config.xml`（`abort temp=42/loading=85`，补入微信/QQ/X/B站/Play/Google/SystemUI/Launcher 的 `vdex-layout`）与 `/odm/etc/ThermalServiceConfig/sys_thermal_config.xml`（保留全部硬件温控阈值，仅关 DCS/log/errlog 上传并将 `preheat_dex_oat_threshold` 调至 `420`）。
        - *已证伪/刻意剔除*：`aflags` 实证 `system_performance` 下滑动/GC 埋点 flag 全为 `read-only`；`vendor.diag-router`（打开 `/dev/ffs-diag` + 90+ socket）、`ipacm-diag`、`horae`/`hans`/`oiface`/`statsd` 均不强停；`sched_assist`/`core_ctl`/`frame_boost`/`input_boost` 保持由 `chaos` `native-gated` 接管。
        - **合并 `qcom_opt` v2.4.2（零常驻，开机 `+30/60/120/300s` 补写后退出）**：`mTHP`（`enabled=madvise`, `defrag=defer`, `16kB=always`, `64kB/2M=madvise`, 其余 `never`）、`MGLRU`（`0x0003`, `min_ttl_ms=1000`）、`memcomp`（`dedup=1`, `recomp=0`, `max_stored_pct=50`）、VM 参数（`min_free_kbytes=32768`, `wm=80`, `dirty=10/3`, `page-cluster=0`, `compaction=10`, `stat_interval=5`, `max_map_count=262144`, `dirty_expire=1000`）、`sched_schedstats=0` + `sd[a-f] rq_affinity=2`、`uclamp latency_sensitive=1`（`top-app/display/touch/camera-daemon`）、网络 `fq` + `tcp_slow_start_after_idle=0` + `ecn/tfo=3` + `wlan0 rps_cpus=3c / rps_flow_cnt=4096` + `rmnet_*` 流控、GMS 解限（`gservicesRestricted=0`, `dns_proxyd=0`）、`debug.renderengine.backend=skiavkthreaded` 及 `system_ext/etc/permissions/oplus-feature-hans.xml`（`system/system_ext -> ../system_ext`）。
        - **平面 #5（`boot.oat` / `services.jar` / `oplus-services.jar` + 主力 App 全量 Oryon ISA 实证）**：`dalvik.vm.isa.arm64.features=lse,crc,fp16,dotprod` + `pm.dexopt.downgrade_after_inactive_days=60`；查明 `boot.oat`/`services.jar`/`oplus-services.jar` 原先仍为 `-a53,-crc,-lse,-fp16,-dotprod,-sve`（`odrefresh --check=79`），已跑 `odrefresh --force-compile`（exit `80`, `--check=0`）全量翻成 **`-a53,crc,lse,fp16,dotprod,-sve`**（`18,982,928` / `11,769,760` / `8,439,352` B，`speed-profile`）；主力 App 亦全数 `speed`/`speed-profile` + Oryon ISA。
        - **平面 #1（`libc.so` 分配器）与平面 #2（PerfHAL/QAPE）体检结论**：反汇编 `oplus_malloc_init_once_func`（`0xb3f64`）并查 `/proc/pid/maps`（`scudo=0, gwp_asan=0, 17 [anon:libc_malloc]`）实证 ColorOS 17 已全机默认 **`jemalloc`**（零 Scudo 税）；`/vendor/etc/perf/perfboostsconfig.xml` 中全部 `Target="sun"` 条目均 `Enable="false"`、`kgsl-3d0` 干净（`160..1100 MHz`, `msm-adreno-tz`），无需改 XML。
        - **平面 #3/#4（观测税、触控统计、`system_server` / LMKD / HWUI）**：`device_config` 开启 `usap_pool_enabled=true`（`min=1, max=3, refill=1`）、`bg_current_drain_auto_restrict_abusive_apps_enabled=true`，关闭 `metrics.write-to-statsd=false`、`disable_lock_profiling=true`、`interaction_jank_monitor/enabled=false`；关闭 `persist.sys.input.statistics.enable=0`、`persist.sys.input.tracker.enable=0`、`persist.sys.lmk.reportkills=false`、`settings_enable_monitor_phantom_procs=false`、`bt.diagnose_tool_on=false`、`midasd=0`、`hsuart tracing=0`；静音 23 个 `log.tag.*=W`（10s `main+system` 日志 **`2,454 → 593` 条 = `-75.8%`**，`events` 完好）；放宽 16GB 2K120 HWUI 缓存（`128/64/48/12/8`）及安全 `cpuctl`（`l-bg/r-bg=35%/256`, `log=30%/256`, `dex2oat=60%/512`）。
        - *（注：新版 `boot.oat`/`services.jar`/`oplus-services.jar`、HWUI 大缓存、USAP `zygote64` 池与 `disable_lock_profiling` 在下次正常重启后全进程完全生效。）*
      - **KSU 模块 `chaos_sched`（用户明确保留以便迭代）**：`opt/chaos/ksu/`、`chaos-ksu.zip`（`1,296,339` B，SHA256 `add08697cb8b2609c5b3f766e73c0a33fdbbf2904e0dd57c31c0c44661fbc331`）与手机 `/data/adb/modules/chaos_sched/`（`version=v5.6`、`versionCode=560`，`bin/chaos` `3,022,864` B、SHA256 `9c5d603d8a874b3bfd9c8931d60fb9d9b2e1470294a33f463e1f94ccfdac3271`）已全部同步并开启 `profile=auto`。
    - **Run #130 有线 USB 同口径硬件 EM + `cpuidle` + PMU 背靠背实测（`chaos` v5.6 `auto` vs 原厂 `walt`，全部亮屏满血）**：
      - **15s 亮屏静置硬件 EM & 深睡**：v5.6 **`TOTAL_EM=70.9`（C0 `63.3` / C1 `7.6`，C1 `PC=89.6%`）** vs 原厂 `walt` `TOTAL_EM=72.0`（C0 `61.3` / C1 `10.7`，C1 `PC=88.3%`）——**静置 CPU 等效功耗更低、C1 深睡更深（C1 静置功耗低 `-29%`）**。
      - **8 款重型日用冷启动（同温同脚本）**：v5.6 **`4,565–5,035ms`（均 `570–629ms`）** vs 原厂 `walt` `5,602ms`（均 `700ms`）= **快 `-10% ~ -18.5%`**；且 `C0` 唤醒率 **`6,855–7,641/s`（比 `walt` `9,132/s` 少 `-16% ~ -25%`）**，总冷启 EM 能量 **`184.7k`（低于 `walt` `185.5k`，更快且更省电）**。
      - **6 应用 12 次快速热切（历史新纪录）**：v5.6 **`855ms`（均 `71ms`）** vs `walt` `1,009ms`（均 `84ms`）= **快 `-15.3%`**；120Hz 滑动 + 热切总 EM 功耗 `3,268.8`（较 v5.5 降 `-11.2%`，与 `walt` `3,156.6` 基本持平且 C0 活跃占比更低 `45.1%` vs `48.5%`）。
      - **6T 后台重压（`nice -n 15`）+ 120Hz 桌面滑动**：v5.6 **`534 帧 Janky=0 (0.00%) P50=P90=P95=P99=5ms, GPU P99=3ms`**（尾延迟优于 `walt` `P99=6ms, GPU P99=4ms`）。
      - **10s 8T `sha256sum` + 20 路 `grep`**：v5.6 **`2,438 MiB/s`（+30.0% vs `walt` `1,875`）**，C0/C1 唤醒仅 `193/s` & `47/s`（比 `walt` `1,840/s` & `876/s` 少 **9.5× / 18.6×**），C1 调频 `170` 次（比 `walt` `741` 少 **4.4×**），**测后温度 `33.9°C`（比 `walt` `35.1°C` 低 `1.2°C`）**；8s `dd|sha256sum` PMU `101.66B cycles:k`（较 v5.4 再降 `-4.7%`，C1 调频 `168` 次 vs `walt` `2,266` 次 = **少 13.5×**）；全套测毕 `state=enabled nr_rejected=0 online=0-7`，`dmesg` 零报错。
  - **Run #130 镜像与产物路径**：
    - `boot-full-flash-avb.img`：精确 96 MiB（`100,663,296` B），SHA256 `3965716c2c16611e4f10878e45ab5b7ad94757714ebd880f102981bea9b85ecf`。
    - WSL2：`/home/lily/k618/out-runs/130-352972a/` | Windows UNC：`\\wsl.localhost\Ubuntu-k618\home\lily\k618\out-runs\130-352972a\`（前代 `128-5c9acee/`、`127-3e363e8/` 仍在）。
    - **`chaos` v5.6 产物**：`/home/lily/k618/chaos_build/{chaos,chaos-ksu.zip,*.txt}`（含 `rw_v56_up200.txt`、`rw_walt_em.txt`、`extra_v56_pmu.txt`、`extra_walt_pmu.txt` 与 KSU 包，已双向同步）| UNC：`\\wsl.localhost\Ubuntu-k618\home\lily\k618\chaos_build\` | D 盘镜像备份：`D:\Kernelbuild\_wsl_chaos_backup\`（未追踪，勿 `git add`）。
    - **日常主力无需重编内核**：仅跑 `bash /mnt/d/Kernelbuild/opt/chaos/build.sh`（秒级）。
  - 本地仍有未提交的 `opt/scx_oryon/*` 与未追踪目录 `_wsl_chaos_backup/`、`Microsoft/`（均勿误提交）。

### SM8750 实机 Energy Model 与 v1 升频偏激根因（Layer 1 实测档案）

- **Cluster 0（`cpu0..5`，Perf，cap=836，`EM_PERF_DOMAIN_SKIP_INEFFICIENCIES`）**：
  - `384 MHz`（cost 1136）与 `748 MHz`（cost 1289）均标 `inefficient=1`，能效劣于 `556 MHz`（1131）与 `960 MHz`（1288）。
  - 黄金甜点区间：`556(1131) → 960(1288) → 1152(1290) → 1363(1404) → 1555(1521) → 1785(1647) → 1996(1776) → 2400(2074)`；`2745(2417)` 之上进入陡升区，顶频 `3532(3702)`。
- **Cluster 1（`cpu6..7`，Prime，cap=1024）**：
  - 最低档 `1017 MHz`（cost 1800）已贵过 C0 `1996 MHz`（1776）；`3513 MHz`（4287）贵过 C0 满频 `3532 MHz`（3702）。
  - **晋升原则**：仅在单核需求逼近/超过 C0 能效拐点（v5.5 `c1_promote=700 / c1_demote=480` 或 `uclamp >= 560`）或 C0 6 核全满且有关键任务溢出时才唤醒 C1。
- **v1 升频偏激的四层叠加根因**：
  1. BPF 1.25× 余量 + `schedutil` 二次 1.25× 余量 + `schedutil` C0 `1024/836=1.225×` 畸变 = **1.91× 放大**（已由 `cpufreq_chaos` 根治为精确 1:1）。
  2. v1 `eval_task()` 将 `run_avg <= 1.8ms` 全部标 `is_crit` 且允许唤醒链病毒式传染，导致 10h 内 **99.7% C0 入队被标为 `crit`**（349.6 万 vs 1.1 万），反复触发 `C0_CRIT_PERF_FLOOR=420` 直接跳过 `1152–1785 MHz` 甜点区并饿死 `light_pack_hit`（10h 仅 1,624 次）。v2 将通过**四级分类 + per-CPU 聚合 `cctx->util_ewma` + BPF `cfg` 热调表**根治。

### 五代同口径 PMU（Run #111–#123 档案）

固定命令（root，18s，全核 `:k` 事件 + 20s 轻量活动 loop）：

```sh
simpleperf stat -a --duration 18 -e cpu-cycles:k,instructions:k,raw-l1i-cache-refill:k,raw-l1i-tlb-refill:k,branch-misses:k
```

| 代际 | 均值 CPI | L1-icache MPKI | iTLB MPKI | branch-miss MPKI | 备注 |
|---|---:|---:|---:|---:|---|
| Run #111 | 0.6919 | 0.7154 | 0.0580 | 2.8461 | 历史基线 |
| Run #112 | 0.6830 | 0.7506 | 0.0404 | 2.8563 | — |
| Run #115 | 0.6559 | 0.7302 | 0.0588 | 2.7911 | Full LTO + CS-PGO + memcomp/binder_debug |
| Run #120 | 0.6406 | 0.6296 | 0.0454 | 2.7248 | Tier 1 + SLUB Sheaves Everywhere |
| Run #123 | 0.7198 | 1.5757 | 0.1266 | 3.3733 | Rust Binder + Hans（启动微信/X后紧接测量，非同前置条件） |

### CS-PGO 资产

- `/home/dev/k618/pgo/vmlinux.profdata`（B1+CS 合并版，25,689,704 B，SHA256 `7b9c970d...078`）；纯 B1 备份 `vmlinux-61868-b1-only.profdata`；`csgen` 备份 `boot-csgen-7d9ee27.img`（100.65 MiB，仅 `fastboot boot` 不可直刷）。待四大工程全部收官后统一重采。

## 2026-12-18 / 12-21 实验结论（已证伪 / 暂不推）

- **12-18**：全局 `64kB=always` mTHP（68% fallback；现机 `16kB=always` 已 99.0% 命中）、F2FS `IS_VERITY` Large Folios（覆盖率 0%）、`MADV_COLLAPSE`（order-9=0 ENOMEM）、`memcomp` 0016–0018 唤醒（60s 仅省 64 KiB）、`oplus_locking_strategy` 位掩码裁剪（无净收益，保持 `32879`）、HMBird II（不接入）。
- **12-21（运行态实机 A/B 证伪）**：(1) **勿收紧 `/dev/cpuctl/background`**：ColorOS 17 将 `system_server` 工作线程与刚启动/热切过渡中 App 置于 `background`，限顶 `45%` 会直接触发 `chaos` Tier 3 优先级反转导致冷启暴慢 `+82%`；(2) **勿把 UFS 4.0 `read_ahead_kb` 从 `512` 降到 `128`**：16 GB RAM + EROFS + 大型 `.odex` 顺序缺页下，`128 KB` 背靠背实测冷启反慢 `+738ms`、C0 唤醒多 `+16%`、4 款应用滑动均更差；(3) 勿在已有 `memcomp`（3.26× LZ4+dedup）上硬开 ZRAM 或乱改 F2FS GC；(4) **勿用上游 `zlib-ng` 强换 `/system/lib64/libz.so`**：反汇编实证 Android 17 原厂 `libz.so` 已含 Chromium ARMv8 `crc32x`（51 条）+ `pmull`（23 条）且导出 8 个 AOSP 私有 `_z` 符号（`uncompress_z`/`compress_z` 等），强换必断 ABI；(5) **用户态 2MB 代码大页**：`libhwui.so`（6MB）与 `libart.so`（2MB）已由 `linker64` 自动映射 `FilePmdMapped`，而 `boot.oat`/`services.jar` 因 ELF 偏移非 2MB 对齐（`(vma - pgoff) % 2MB != 0`）且 `buddyinfo order-9=0` 无法被 `MADV_COLLAPSE` 合并。

## 约定

- 直接提交、推送到 fork 的 `main`，不开分支，不开 PR；**不触碰**上游 `scripts/`/`tools/`，改动放 `opt/` 由构建期注入。
- 提交身份：`whats_up <123578293+walunt236@users.noreply.github.com>`（作者和提交者均为它）。
- **每次编译完成必须同时发送 Windows UNC（`\\wsl.localhost\Ubuntu-k618\home\lily\k618\out-runs\...`）与 WSL（`/home/lily/k618/out-runs/...`）两个绝对路径**。
- **CI 编译均由用户手动触发**，不自动触发 workflow。
- 分工偏好：重型多文件编码/脚手架/批量构建可开清晰任务单交给执行模型，主代理负责架构设计、提交逐行审计（必跑 `git show <sha>`）与真机根因排查。

## 未完成 / 下一步（按顺序）

**当前最高优先级：M16 + M17 内核上机验收**
- **待用户手动触发 CI 编译**（建议 `mode=full`、`memcomp=true`、`lto=full`）：将已入库的 **M16（`0ed777f`）** 零重启 KonaBess GPU ARC 欠压 sysfs `/sys/class/kgsl/kgsl-3d0/chaos_gpu_uv` + GMU 故障自动回滚、以及 **M17（`f39100c`）** WALT + 12 调度寄生模块摘除、`CONFIG_NO_HZ_FULL=y` / `nohz_full=6-7`、`CONFIG_SCHEDSTATS=n` 编入并刷机（**切勿由 Agent 自行触发 CI workflow**）。
- **刷入 M17 后实机验收项**：核实 `cat /sys/devices/system/cpu/nohz_full` 为 `6-7`、`chaos status` 显示 `walt=absent` 与 `nohz_full` 生效且 `nohz_prime_inf > 0`、`CONFIG_SCHEDSTATS=n` 下 `dmesg` 无异常与关键模块缺失报错；随后验通 M16 `chaos_gpu_uv` 读写与回滚保护，并视需要重采终局 B1 + CS-PGO。

**前序工程路线归档（#1–#10 & M1–M17 代码均已合入 `main`）**：✅ #1 SLUB Sheaves（Run #120）→ ✅ #2 Rust Binder + Hans（Run #123）→ ✅ #3 `chaos` v5.8 + `chaos_runtime` v2.1 → ✅ #4 Per-VMA 无锁（Run #131）→ ✅ **#5 `chaos-GPU` v6.0** → ✅ **#6 PMU IPC/内存墙感知 v6.1** → ✅ **#7 LLVM 22 `ExtTSP`** → ✅ **#8 `memcomp` 16KB mTHP** → ✅ **#9 内核根因门控与去税补丁** → ✅ **#10 Rust Binder × `chaos` v6.2** → ✅ **M1–M17 代码与用户态组件**。

1. **`chaos` 后续收尾（无需重编内核）**：
   - 多日日常长跑验证（信息流/视频/相机/游戏/`s2idle`），核查 `msm_performance`/`game_opt`/`oplus_omrg`/用户态 `scaling_governor` 有无旁路写入；后续迭代 `chaos` 后同步重打 `BUILD_OUT=/home/lily/k618/chaos_build bash opt/chaos/ksu/build_ksu_zip.sh` 并更新手机 `/data/adb/modules/chaos_sched/`，另可评估清理旧轮询 `guard` 代码。
2. **#7 / #9 / #10 + 新四路实测内核矿脉就绪（待用户手动触发一次 `mode=full`、`memcomp=true`、`lto=full` 编包）**：
   - **矿脉 1（`opt/gki.conf` 去隐形税）**：关闭 `CONFIG_MEM_ALLOC_PROFILING`（连带摘掉 `CODE_TAGGING` 与全内核 `alloc_tag` 包装）与 `CONFIG_SLUB_DEBUG`（隔离实编零警告：`mm/page_alloc.o` 体积 `-36.6%`、`mm/slub.o` `-24.0%`、`mm/memcomp.o` `-8.1%`；因变动 `kmem_cache`/ABI 需随 `mode=full` 编包）。
   - **矿脉 2（`opt/vendor_fix.py` + `opt/apply_inject.py` `OP13FIX`）**：在 `oplus_locking_strategy` 的 `sched_assist_locking.c` `update_locking_time()` 入口加入 `static_branch_unlikely(&__scx_enabled)` 短路（干跑 + 幂等通过），`chaos` 接管时零代价摘掉 `simpleperf` 实测 5 秒吃掉 `1,688 万` 周期的全机 `mutex/rwsem` 锁耗时记录税，WALT 下保持单条 NOP 原样。
   - **矿脉 3（`opt/memcomp/0021-mm-memcomp-lz4-fast-acceleration.patch`）**：将 `mm/memcomp.c` 直通 LZ4 压缩从固定 `LZ4_compress_default` 切至 `LZ4_compress_fast` + 运行时可调 `lz4_acceleration`（默认 `2`，范围 `1..16`），实编零警告通过。
   - **矿脉 5（`opt/patches/0029-rust-binder-split-threads-lock-and-silence-eagain.patch`）**：将 `rust_binder` 实测第一热点 `Process::get_current_thread`（`1,364 万` 周期/5s）所争抢的 `threads: RBTree` 从 `ProcessInner` 拆出至独立 `Process::threads` 自旋锁（镜像 `node_refs`，锁序严格 `inner -> threads` 零死锁风险），并屏蔽 `Thread::write_read()` 良性非阻塞 `Err(EAGAIN)` `dmesg` 刷屏（叠加 `0028` VIP 同步队列与 `RUST_INLINE_HELPERS=y` 隔离实编零警告、`rust_helper_*` 外部调用 `0`）。
   - **前序已并入同批就绪项**：`opt/walt_chaos_gate.py` & `opt/vendor_fix.py` 全量 `scx_enabled()` 门控、`0025` `cpufreq_chaos` 全兄弟核 `cpu_bw_dl()` 检查、`0028` Rust Binder VIP 同步队列、`rustc 1.95.0`（LLVM `22.1.2`）+ `CONFIG_RUST_INLINE_HELPERS=y` + Oryon `KBUILD_RUSTFLAGS` + `-Copt-level=3`、`opt/pgo.py` ExtTSP。本次 `mode=full` 刷入跑稳后，再重采一轮终局 B1 + CS-PGO 根治旧 profile 导致的 `__arm64_sys_ioctl.cold` 热点错配。
3. **统一零常驻 KSU 套件 `chaos` v6.4（`sched_ext` + `chaos-xray` + `runtime` 三合一）+ 独立 `io_prefetch` v2.1 + 独立 `chaos_userland` v1.1（零内核重编，已同步手机）**：
   - **三合一 KSU 模块 `chaos`（`id=chaos`、`version=v6.4`、`versionCode=640`，由 `opt/chaos/ksu/build_ksu_zip.sh` 统一打 `chaos-ksu.zip`）**：已替代并清理手机旧 `chaos_sched`/`chaos_runtime`/`chaos_xray` 三个分散模块（刷包 `customize.sh` 也会自动标记清理旧模块）；模块内含 `bin/chaos`（v6.4 Rust 用户态，Adreno 830 Vulkan GPU-bound `250ms` + Oryon PMU 内存墙 `32%/1.15` 精调，`.text=00000000`）、`bin/chaos-xray`（v2.0 Rust + CO-RE eBPF 16 tracepoint + `/system/lib64/libgui.so` `BufferQueueProducer::queueBuffer` `uprobe` 真·逐帧掉帧触发黑匣子，支持 LTPO 60/120Hz + 24/30fps 视频自适配与 `--jank-only` 55ms 前置环/15ms 后置窗零噪音录帧，`verify` `tp=16/16 uprobe=1/1` 全绿、`rb_drops=0`、零 tombstone）及原 `chaos_runtime` v2.3 全套运行态调优（`system.prop`、`post-fs-data.sh` NoMount `/my_product`+`/odm` XML、`runtime.sh`、`reopt_apps.sh`、`oplus-feature-hans.xml`、`fails=0`），并移除 `action.sh` 的危险 `chaos stop` 循环。
   - **`io_prefetch` v2.1（零第三方依赖 Rust）**：将原 3,135 行 `io_prefetch.c` 重写为 `opt/io_prefetch/src/{sys,ebpf,uring,profile,daemon,main}.rs`（`aarch64-unknown-linux-musl`、`oryon-1` 静态链接，`607,776` B 较旧 C 版缩减 `34.4%`，SHA256 `399700040085719a8ac3391afa4dfd449873b555dc816663f5218b54773cc830`），70 条 eBPF 字节码与原 C 版 100% 比特对齐，已实机部署运行（`confirm` 全项 `ok`）。
   - **`chaos_runtime` 配置源（`opt/chaos_runtime/`，已并入 `chaos-ksu.zip` 统一打包）**：在 v2.2（关 `oplus_freqreq_monitor`）基础上补齐游戏无损 ART/HWUI 全局调优：保持原厂 `max_cached_processes=1024`、`heapstartsize=24m`、`heaptargetutilization=0.5` 不变（防游戏回收卡顿），温和放宽 `heapgrowthlimit=384m` / `heapminfree=12m` / `heapmaxfree=64m`（同步 `vendor.oplus.dalvik.vm.*`），补齐 `madvise.artfile.size=67108864`、关 `minidebuginfo`/`dex2oat-minidebuginfo`、彻底停用 `metrics.reporting-mods{,-server}=0`、开 `debug.hwui.skip_empty_damage=true` 并清理与 `zygote_next` 冲突的无效 USAP 覆写。
4. **用户态“心脏”重编译 `chaos_userland` v1.1（`opt/chaos_userland/`，LLVM 22 + `-mcpu=oryon-1` + 两阶段真机 IR-PGO + Full LTO + ExtTSP + `BTI, PAC` + 16KB 对齐 + 100% 符号覆盖与跨库冲突硬校验）**：
   - 收录 5 个实机绑核 ABBA 双簇全胜且零静态副本冲突的 `/system/lib64/` 日常核心库（已永久剔除 `libpng.so`：实证 `libandroidfw.so` 静态内嵌另一份 AOSP `libpng` 导致跨库 `png_struct` 释放偏移不匹配；另剔除未稳赢的 `liblz4`/`libjpeg`/`libz`）：`libsqlite.so`（3.51.0 + AOSP `fdsan`/ICU/FTS3/4，`-292KB`，Prime **`+18.4%`** / Perf **`+11.5%`**）、`libharfbuzz_ng.so`（11.4.1，`-35KB`，Prime **`+34.0%`** / Perf **`+77.4%`**）、`libft2.so`（2.14.1，Prime **`+2.5%`** / Perf **`+54.8%`**）、`libexpat.so`（2.7.1，`-24KB`，Prime **`+15.3%`** / Perf **`+34.1%`**）、`libpcre2.so`（10.46，`-24KB`，Prime **`+9.8%`** / Perf **`+30.3%`**）。
   - `chaos-userland-ksu.zip`（`1,730,708` B，SHA256 `31eff04e37c55bf6bfba1bffeb969d1bf27f2912c0bb6ff8928fc881968fde42`）已安装并实机重启 21 秒干净开机验收（5 库全映射到 `system_server`，零新 tombstone），同步备份至 `/home/lily/k618/chaos_build/`、D 盘 `_wsl_chaos_backup/chaos_build/` 与手机 `/sdcard/Download/`。
4. **工程 #4 + 纯 AK3 编包验证 & 终局 PGO**：手动触发一次 `mode=gki_only`、`memcomp=true`、`lto=full` 编包并刷机验收（仅产出 `op13-6.18-ak3.zip`，含 `memcomp` Per-VMA 缺页 + `madvise` Per-VMA 读锁）；全线四大工程收官后统一重采 B1 VP + CS-PGO。

## 已知问题（已查明，无需修）

- KernelSU 跟随 main 提升 uapi 后首次开机需在管理器更新 ksud 并重启。
- 开机 3 个 init 服务 SIGABRT（ROM SELinux 策略缺失，与内核无关）；`dmesg` 偶发 `qdss already unprepared` / `clk_core_disable` WARN（高通 `s2idle` 非致命警告）；`memcomp` 压缩池计入 `dumpsys meminfo` 的 Lost RAM；`oplus_btuart_ux.ko` 已通过 `opt/pgo/mods-drop.txt` 剔除。
- **交接避坑**：
  - 勿在 `cpufreq_chaos` 与 `chaos.bpf.c` 两层同时开 `down_rate_limit_us`（会拦掉 `cpuperf_set(cpu, 0)`，NOHZ 休眠核不重试导致双簇锁死高频）。
  - **ARM64 `CONFIG_ARM64_PTR_AUTH_KERNEL=y` + `sched_ext` 永久红线**：(1) 严禁在 `rq->lock` 回调内调用 `bpf_timer_start()`（`rq->lock ↔ hrtimer` ABBA 死锁）；(2) 保持零 `__noinline` BPF-to-BPF 子程序（避免 ARM64 多遍 `prog->is_func` JIT 触发 `Oops - FPAC`）；(3) `ops.enqueue()` 内的 `scx_bpf_dsq_insert*()` 为 `direct_dispatch()` 延迟提交，任何空队列 hint 必须带 `dsq_enq_ts` 宽限窗保护，防止异核提前清零导致看门狗 `runnable task stall`；(4) 严禁无必要反复热卸载 `chaos stop`（`00:11` 与 `20:01` `SYSTEM_LAST_KMSG.txt` 证实系原厂 `sched_walt` `walt.c:2968` 在 `scx_sched_free_rcu_work` 回收窗口撞上 `!raw_spin_is_locked(&rq->__lock)` 触发无条件 `WALT_PANIC(1)`，不看 `panic_on_walt_bug=0`；日常单次开机挂载稳如磐石，升级 KSU 模块时直接覆盖文件 + 下次重启生效即可）。
  - 每次修改 `opt/chaos/` 后，务必同时重打 `BUILD_OUT=/home/lily/k618/chaos_build bash opt/chaos/ksu/build_ksu_zip.sh` 并同步手机 `/data/adb/modules/chaos_sched/`（保持 `0755`/`0644` 与 `u:object_r:system_file:s0`）及 D 盘 `_wsl_chaos_backup/chaos_build/`，避免重启回退旧版。
  - `bench_suite` 首轮冷启动易受冷缓存干扰（如 `settings=566ms`），对比冷启动请同温复测；`simpleperf` 仅在同负载（8s 8T `dd|sha256sum`）下横向比较。
  - 暂勿删 `opt/chaos/ksu/`（用户明确选择保留 KSU 模块）。
- 本地长期保留的脏文件/未追踪目录：`M opt/scx_oryon/*`、`?? _wsl_chaos_backup/`、`?? Microsoft/`（均勿误提交）。

## 环境（推荐：Windows 物理机本地窗口 + WSL2 工具链混合工作流）

- **为什么切到 Windows 本地窗口**：Antigravity 若走 Remote-WSL（即使工作区选了 `/mnt/d/Kernelbuild`），会话上下文仍存储在 WSL 虚拟盘里，WSL 假死/重启会导致对话断开且多吃一层 `9p` I/O 与 CRLF 开销。**推荐直接用纯 Windows 本地窗口打开 `D:\Kernelbuild`**（确认左下角无 `WSL:` 标识），会话状态落在 Windows 宿主 `C:\Users\Administrator\.gemini\antigravity\`，即使执行 `wsl --shutdown` 也不会丢上下文。
- **混合分工约定**：
  - **Windows 本地侧**：文件读写、`git`（仓内已设 `core.autocrlf=false`、`core.eol=lf`）、`adb`（无线连接 `adb-ba46281e`）、`gh` 直接在 Windows 跑；自定义规则已同步至 `C:\Users\Administrator\.gemini\config\rules\`（`kernel-build-policy.md`、`truthful-pragmatic-engineering.md`）。
  - **WSL2 工具链侧（`Ubuntu-k618`）**：需要 Linux 编译/检查工具链（`clang-22`、`rustc`、`bpftool`、单 TU 内核编译校验、GitHub Runner 热工作区 `/home/dev/k618/...`）时通过 `wsl -d Ubuntu-k618 -- bash -lc '...'` 调用；**重型构建输出继续留在 WSL `ext4`（`/home/lily/k618/...`）**，避免把大量 `.o`/`.a` 写到 `D:\`。
- **WSL2 编译宿主**：原生 **WSL `3.0.5.0` + `Ubuntu-k618`**（Ubuntu 26.04.1 LTS，独立 NVMe `G:\WSL\Ubuntu`），默认用户 `lily`（`/home/dev -> /home/lily`），32 GB RAM / 16 核 / `networkingMode=mirrored`。
- **Git 直推**：Windows 侧与 WSL 侧均已配 `whats_up` 身份、`core.autocrlf=false`、`http.version=HTTP/1.1` 与 `gh.exe auth git-credential`。
- **ADB**：Windows 侧直接调用 `adb -s <serial>`；若在 WSL 内调用 `/mnt/c/WINDOWS/system32/adb.exe`，务必带 `< /dev/null` 且传输二进制用 `adb.exe push`/`pull`（勿用文本管道）。若报 `cannot connect to daemon`，`taskkill /F /IM adb.exe && adb start-server` 即可恢复。
- **GitHub Self-Hosted Runner**：`kbuild-618`（`id=22`，systemd 常驻），工作目录 `/home/dev/k618/actions-runner-618/_work/op13_kernel_6.18/op13_kernel_6.18`（Run #127 `mode=full` 后热工作区与 `.ccache` / `vendor-prep-cache` 均完好）。
- **工具链**：`clang-22`/`lld-22` `22.1.2`、`pahole v1.31`、`rustc 1.95.0`（LLVM `22.1.2`，含 `rust-src`/`rustfmt` 与 arm64 musl/gnu 目标）、`bindgen 0.72.1`、`qemu-system-arm 10.2.1`、`ccache 4.12.3`；树内 `bpftool` 位于 `$WORK/src/mods8850/kernel_platform/oplus/tools/bpftool`；`arm64-sysroot` 位于 `/home/lily/k618/arm64-sysroot/lib`。
