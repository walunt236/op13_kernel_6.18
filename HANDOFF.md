# 交接说明（2026-12-27）

fork 的长期说明见 [FORK.md](FORK.md)，五大底层质变工程总览见 [docs/MOONSHOT_ROADMAP.md](docs/MOONSHOT_ROADMAP.md)。这里记录当前状态、实测红线、环境与下一步。

## 当前现状

- **仓库**：`main` 是唯一工作分支，已与 `origin/main` 同步（代码最新 **`f39100c`（M17）**）；工作区已清理完毕（清除 `opt/scx_oryon/*` CRLF 脏 diff、误建 `Microsoft/`、731.7 MiB NTFS Cargo `target/` 与 `__pycache__/`；`_wsl_chaos_backup/` 已通过 `.git/info/exclude` 本地忽略保留），`tests/test_opt_scripts.py` **10/10 全绿**。
  - `opt/patches/` 共 46 个补丁、`opt/memcomp/` 共 23 个补丁。
  - `opt/{chaos,chaos_xray,io_prefetch}/build.sh` 已默认将 `CARGO_TARGET_DIR` 重定向至 WSL ext4（`$OUT` / `$BUILD_OUT`），避免再次在 `D:\` 生成巨量 Cargo 缓存。
- **上游同步状态**：`upstream/main` 位于 `fd1e171`（`test-100`，主要是 cherry-pick 本 fork 的 `78b3596`/`9ee9425`/`a4e2a43` 并合入我们不采用的 HMBird II）；`upstream/dev` 另有 3 个待评估电源/coresight 修复（`219eae2`、`e554cce`、`30eb916`），均未自动合并。
- **真机实况**（`adb-ba46281e-bxXGKX._adb-tls-connect._tcp`，CPH2653）：
  - 内核：`6.18.70-oneplus13-4k-aosp17 #1 SMP PREEMPT Sat Dec 26 13:03:15 UTC 2026`（**仍为 M17 之前的内核**：`walt=loaded`、`nohz_full=off`、`core_ctl=1/1`）。
  - `chaos` 运行态：`state=enabled ops=chaos mode=native-gated sensor_bridge=yes profile=auto nr_rejected=0 pinned=1 gov=chaos/chaos`；`mpc_lut_coverage=98.4%`（`hit=28213479 fallback=459991`）、`pred=1164mW meas=1320mW`、`dvfs_saved=70.2%`（`deadband=64.0% ratelimit=6.2%`）、`nohz_prime_inf=0`、`t0_wakeup_lat P50=<50us P95=<200us P99=<2ms`（`n=16605089`）。
  - 已装 KSU 模块：`chaos`（三合一：`bin/chaos` + `bin/chaos-xray` + `chaos_runtime`）、`chaos_userland`、`io_prefetch`、`nomount` 等。
- **CI 最新产物（WSL）**：`/home/lily/k618/out-latest/op13-6.18-ak3.zip`（Dec 26 21:14，对应 `out-runs/165-0ae0af1/`），`out-runs/` 共保留最近 10 次构建。

## M1–M17 演进总览

- **M1–M5**：`chaos` v9.0 闭环能耗模型 + 约束 MPC（`opt/chaos/`）；`rust_memcomp` 纯 Rust 分层压缩 + 64 分片去重 + 自适应 ZSTD（`0022`）；`markov_prefault` 64KB `CONTPTE` 推测预读（`0041`）；`ufs_bbr` UFS 4.0 MCQ 块调度器（`0042`）；`chaos_userland` 核心库 Oryon-1 + IR-PGO + Full-LTO 重铸（`libz`/`liblz4` 及核心库已部署）。
- **M6–M10（`ff4490d`、`3701d34`、`0ae0af1`）**：双 12MiB L2 PMU 隔离 + LLCC SCID32 SCMI（`0045` + QCOM SCMI `rx_size=0` 修复解锁 `-ERANGE`）；Zero-TZ Adreno 830 GPU governor；Zero-IPI Sync Binder + 锁持有者直传（`0046`）；ARM64 NEON SIMD `memcomp` v2（`0023`）；Zero-kworker dm-verity/EROFS T0 iopoll + 3 级混合轮询退避防 `kverityd` 饥饿（`0047`）。
- **M11–M12（`f64db5d`、`a7bca2f`、`6e2b55c`、`f7c87d9`、`80219c9`）**：Adreno 830 Race-to-Pace GPU governor 与 GPU-bound CPU 裁剪；Frame-Time 闭环全 SoC Pareto 引擎 + 通用 SDE CRTC 观测器 + 低帧率环境 GIF/视频防误 boost 过滤 + `CLOCK_BOOTTIME` 休眠与背光阶跃 RLS 卫生控制。
- **M13–M16（`432485e`、`0ed777f`）**：`cache_ext` 回缺页锁风暴修复与碎片治理（M13）；`chaos_vrs` 按应用 opt-in 的 Vulkan VRS 层（M14）；`qcom_lpm` + 后台 `timerslack_ns` 唤醒合并（M15）；零重启 KonaBess GPU ARC 欠压 sysfs `/sys/class/kgsl/kgsl-3d0/chaos_gpu_uv` + GMU 故障自动回滚原厂电压（M16）。
- **M17（`f39100c`，待编包刷机）**：摘除 `sched-walt` 及 12 个调度寄生模块（共 13 个 KO，`opt/mods-drop.txt`），启用 `CONFIG_NO_HZ_FULL=y` + `CONFIG_RCU_NOCB_CPU=y` + `nohz_full=6-7` 并关闭 `CONFIG_SCHEDSTATS`（保留 `CONFIG_SCHED_INFO=y` via `TASK_DELAY_ACCT`）；`opt/chaos/*` 兼容无 WALT 回退并新增 Prime 核（CPU 6–7）Dekker 有序 `SCX_SLICE_INF` 无 tick 路径（`STAT_NOHZ_INF`）。

### 其他关键基线

- **核心 GKI 配置**：Full LTO + B1 VP + CS-PGO + ExtTSP + 2MB `TEXT_HOT`、`CONFIG_CFI=n`、`SHADOW_CALL_STACK=n`、`HARDENED_USERCOPY=n`、`SLAB_FREELIST_HARDENED=n`、`SLAB_FREELIST_RANDOM=n`、`KASAN=n`、`KFENCE=n`、`MEM_ALLOC_PROFILING=n`、`SLUB_DEBUG=n`、`SCHED_CLASS_EXT=y`。永久黑名单：`INIT_STACK_ALL_ZERO=y` 不可关、禁用 `IOMMU_DEFAULT_DMA_LAZY`。
- **打包策略**：仅产出纯 ARM64 AnyKernel3 卡刷包（`op13-6.18-ak3.zip`，约 47 MiB），原样保留手机当前 OTA 的 AVB/安全补丁属性，防止降级导致 `/data` 拒绝解密。
- **CS-PGO 资产**：`/home/dev/k618/pgo/vmlinux.profdata`（B1+CS 合并版，25.7 MB）；纯 B1 备份 `vmlinux-61868-b1-only.profdata`。待 M17 上机跑稳后统一重采。
- **零常驻用户态套件**（均无需重编内核）：
  - `chaos` 三合一 KSU 包（`opt/chaos/ksu/build_ksu_zip.sh` -> `chaos-ksu.zip`）：含 `bin/chaos`（Rust + CO-RE eBPF）、`bin/chaos-xray`（16 tp + `libgui` uprobe 掉帧黑匣子）、`opt/chaos_runtime/` 运行态调优。
  - `io_prefetch`（`opt/io_prefetch/`，零依赖 Rust musl 静态二进制）。
  - `chaos_userland`（`opt/chaos_userland/`，Oryon-1 + IR-PGO + Full-LTO 核心 `/system/lib64/` 库）。

## SM8750 实机 Energy Model 参考

- **Cluster 0（`cpu0..5`，Perf，cap=836，`EM_PERF_DOMAIN_SKIP_INEFFICIENCIES`）**：
  - `384 MHz`（cost 1136）与 `748 MHz`（cost 1289）均标 `inefficient=1`，劣于 `556 MHz`（1131）与 `960 MHz`（1288）。
  - 黄金甜点区间：`556(1131) -> 960(1288) -> 1152(1290) -> 1363(1404) -> 1555(1521) -> 1785(1647) -> 1996(1776) -> 2400(2074)`；`2745(2417)` 之上进入陡升区，顶频 `3532(3702)`。
- **Cluster 1（`cpu6..7`，Prime，cap=1024）**：
  - 最低档 `1017 MHz`（cost 1800）已贵过 C0 `1996 MHz`（1776）；`3513 MHz`（4287）贵过 C0 满频 `3532 MHz`（3702）。
  - 晋升原则：仅在单核需求逼近/超过 C0 能效拐点或 C0 6 核全满且有关键任务溢出时唤醒 C1。

## 已证伪实验（勿重复踩坑）

- **12-18**：全局 `64kB=always` mTHP（68% fallback；现机 `16kB=always` 已 99.0% 命中）、F2FS `IS_VERITY` Large Folios（覆盖率 0%）、`MADV_COLLAPSE`（order-9=0 ENOMEM）、`memcomp` 0016–0018 唤醒（60s 仅省 64 KiB）、`oplus_locking_strategy` 位掩码裁剪（无净收益，保持 `32879`）、HMBird II（不接入）。
- **12-21**：(1) 勿收紧 `/dev/cpuctl/background`（ColorOS 17 将 `system_server` 工作线程与启动过渡 App 置于此，会触发优先级反转导致冷启暴慢）；(2) 勿把 UFS 4.0 `read_ahead_kb` 从 `512` 降到 `128`（16GB RAM + EROFS 下冷启反慢 `+738ms`）；(3) 勿在已有 `memcomp` 上硬开 ZRAM 或乱改 F2FS GC；(4) 勿用上游 `zlib-ng` 强换 `/system/lib64/libz.so`（原厂已含 Chromium SIMD 且导出 AOSP 私有 `_z` 符号）；(5) 用户态 `boot.oat`/`services.jar` 因 ELF 偏移非 2MB 对齐且 `order-9=0` 无法 2MB 合并。

## 永久红线与已知非致命问题

- **ARM64 `CONFIG_ARM64_PTR_AUTH_KERNEL=y` + `sched_ext` 永久红线**：
  1. 严禁在 `rq->lock` 回调内调用 `bpf_timer_start()`（`rq->lock <-> hrtimer` ABBA 死锁）。
  2. 保持零 `__noinline` BPF-to-BPF 子程序（`.text == 0`，避免 ARM64 多遍 `prog->is_func` JIT 触发 `Oops - FPAC`）。
  3. `ops.enqueue()` 内的 `scx_bpf_dsq_insert*()` 为延迟提交，空队列 hint 必须带 `dsq_enq_ts` 宽限窗保护，防止看门狗 `runnable task stall`。
  4. 勿在 `cpufreq_chaos` 与 `chaos.bpf.c` 两层同时开 `down_rate_limit_us`（NOHZ 休眠核不重试导致双簇锁频）。
  5. M17 之前的 WALT 内核严禁反复热卸载 `chaos stop`（`walt.c:2968` 窗口撞上 `!raw_spin_is_locked(&rq->__lock)` 触发无条件 `WALT_PANIC(1)`）。
- **已知无需修**：开机 3 个 init 服务 SIGABRT（ROM SELinux 策略缺失）；`dmesg` 偶发 `qdss already unprepared` / `clk_core_disable` WARN（`s2idle` 非致命警告，可关注 `upstream/dev` `219eae2`）；`memcomp` 压缩池计入 `dumpsys meminfo` 的 Lost RAM。

## 约定

- 直接提交、推送到 fork 的 `main`，不开分支、不开 PR；**不触碰**上游 `scripts/`、`tools/`，改动放 `opt/` 由构建期注入。
- 提交身份：`whats_up <123578293+walunt236@users.noreply.github.com>`（作者和提交者一致）。
- **每次编译完成必须同时提供 Windows UNC（`\\wsl.localhost\Ubuntu-k618\home\lily\k618\out-runs\...`）与 WSL（`/home/lily/k618/out-runs/...`）两个路径**。
- **内核 CI 编译均由用户手动触发**，Agent 不自行跑 release 内核编译或 `gh workflow run`。
- 本地 `_wsl_chaos_backup/` 已通过 `.git/info/exclude` 忽略，勿提交。

## 下一步（按优先级）

1. **M16 + M17 内核上机验收（待用户手动触发 CI 编译 `mode=full`、`memcomp=true`、`lto=full`）**：
   - 刷入后检查 `cat /sys/devices/system/cpu/nohz_full` 为 `6-7`、`chaos status` 显示 `walt=absent` 与 `nohz_prime_inf > 0`、`CONFIG_SCHEDSTATS=n` 下 `dmesg` 无异常与关键模块缺失报错。
   - 验通 M16 `/sys/class/kgsl/kgsl-3d0/chaos_gpu_uv` 读写与 GMU 故障自动回滚保护。
   - 验通 M2–M4（`rust_memcomp`、`markov_prefault`、`ufs_bbr`）与 M13–M15 组件协同。
2. **终局 B1 VP + CS-PGO 重采**：M17 稳定运行后重采一轮，消除旧 profile 热点错配。
3. **可选评估 `upstream/dev` 3 个电源/coresight 修复**：`219eae2`（coresight 双关时钟）、`e554cce`（nvmem rail boot votes）、`30eb916`（debug UART 绑定），确认适用性后按需摘取进 `opt/`。

## 环境与工具链（Windows 宿主 + WSL2 混合工作流）

- **Windows 本地侧**（`D:\Kernelbuild`）：文件读写、`git`（`core.autocrlf=false`、`core.eol=lf`）、`adb`（无线 `adb-ba46281e`）、`gh`。
- **WSL2 工具链侧（`Ubuntu-k618`，Ubuntu 26.04.1 LTS，`/home/dev -> /home/lily`）**：Linux 编译/校验/单测通过 `wsl -d Ubuntu-k618 -- bash -lc '...'` 调用；所有重型构建输出与 Cargo `target/` 均落在 WSL `ext4`（`/home/lily/k618/...`）。
- **GitHub Self-Hosted Runner**：`kbuild-618`（常驻运行中），工作目录 `/home/dev/k618/actions-runner-618/_work/op13_kernel_6.18/op13_kernel_6.18`。
- **工具链**：`clang-22`/`lld-22` `22.1.2`、`pahole v1.31`、`rustc 1.95.0`（LLVM `22.1.2`，含 arm64 musl/gnu 目标）、`bindgen 0.72.1`、`qemu-system-arm 10.2.1`、`ccache 4.12.3`；树内 `bpftool` 位于 `$WORK/src/mods8850/kernel_platform/oplus/tools/bpftool`；`arm64-sysroot` 位于 `/home/lily/k618/arm64-sysroot/lib`。
- **WSL `k618` 空间概览**：`actions-runner-618` 9.8G、`userland_build` 897M、`out-runs` 467M、`ndk` 332M、`pgo` 207M、`out-latest` 47M、`chaos_build` 35M（WSL `/` 剩余 922G，`D:\` 剩余 82G）。
