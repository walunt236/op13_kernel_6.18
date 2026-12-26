# walunt236/op13_kernel_6.18：本 fork 的说明

本仓库是 [palazik/op13_kernel_6.18](https://github.com/palazik/op13_kernel_6.18) 的 fork。[README](README.md) 是上游的项目说明；这里只写 fork 自己加的东西。交接时的状态和没做完的事见 [HANDOFF.md](HANDOFF.md)。

## 规则

- 上游的 `scripts/`、`tools/` 不改：fork 的改动都在 `opt/` 里，由 `opt/apply.sh` 在构建时注入，构建结束后还原。
- 只在自托管编译机上构建（`.github/workflows/build-local.yml`，runner 标签 `k618`）。

## 和上游的区别

| 项目 | 内容 | 位置 |
|:--|:--|:--|
| KernelSU | 官方 tiann/KernelSU 编进内核，不是可加载模块；HMBird 管理器在 init.rc 片段里永久关闭 | `opt/apply_inject.py`、`opt/ksu_rc.py` |
| ThinLTO | 保留（上游已去掉）；`MODVERSIONS` 随之关闭，gki_only 由 ABI 指纹护栏把关 | `opt/thinlto.py`、`opt/gki.conf` |
| GKI 小改动 | Oryon 按 BBML2 no-abort 处理（实验）。page fault 等 I/O 后仍在 per-VMA 锁下重试（Barry Song v2 的 1、2、4、5）已合入上游，由上游 `tools/perf_tune.py` 施加（`OP13_PERF=1`） | `opt/common_fix.py` |
| 热路径 `-O3` | 上游 `tools/perf_tune.py` 的 `-O3` 名单之外的补充：`mm/{vma,mmap,huge_memory,madvise}.o`、`arch/arm64/mm/contpte.o`，以及打开 memcomp 时的 `zsmalloc.o`、`memcomp.o`。同样只在 `OP13_PERF=1`（名单标记存在）时追加 | `opt/common_fix.py` |
| SLUB sheaves | 6.18 只给 vma、maple_node 开了每 CPU sheaf（容量 32）；这里给 `dentry`、`filp`、`skbuff_head_cache` 也开容量 32，减少热 cache 的 slab freelist 争用。`bfilp` 保持默认；`slub_debug` 打开时内核忽略该参数 | `opt/common_fix.py` |
| `opt/patches/` | `0001`–`0047`（共 46 个补丁），含 `folio_zero_user`、vmalloc/vmap CONT_PTE、SLUB Sheaves、Per-VMA madvise、`sched_ext`/`cpufreq_chaos` 传感器桥接、Rust Binder VIP 与锁拆分、Markov 预页表（`0041`）、`ufs_bbr` 调度器（`0042`）、LLCC/L2 隔离、Zero-IPI Sync Binder、dm-verity/EROFS T0 iopoll 退避等；由构建期按需注入 | `opt/patches/`、`opt/apply_inject.py` |
| 驱动修复 | Rust ashmem 兼容、`chaos` 原生门控与传感器桥接、Adreno 830 Zero-TZ Race-to-Pace governor、M16 零重启 GPU ARC 欠压 sysfs 与故障回滚、WLAN/GSI/ADSP/smcinvoke 修复 | `opt/vendor_fix.py`、`opt/soc_fix.py`、`opt/walt_chaos_gate.py` |
| 网络 | TTL/HL 改写、IPv6 NAT、ipset 等 netfilter 开关已进上游 `tools/config_gki.sh`，由上游打开并核对 | 无（上游 `tools/config_gki.sh`） |
| 模块裁剪 | 用不到的模块不编、不进镜像 | `opt/mods-drop.txt` |
| 刷机包（AK3） | 仅产出纯 ARM64 AnyKernel3 卡刷包（`op13-6.18-ak3.zip`），保留手机当前 OTA 的 AVB/安全补丁属性，彻底移除静态 full 镜像防止安全补丁降级导致 `/data` 拒绝解密 | `opt/pack_ak3.sh`、`opt/ak3/anykernel.sh` |
| memcomp（实验，默认关） | 匿名页和 shmem 压缩后存内存、不经过 swap，代替 zram | `opt/memcomp/` |

## 构建（workflow 输入）

| 输入 | 说明 |
|:--|:--|
| `mode` | `full` 完整编译；`gki_only` 只重编 GKI（约 3 分钟，模块复用上一次 full）；`repack_only` 只重新打包 |
| `pins` | `follow`（默认）：按 `opt/pins.conf` 跟随各外部仓库的最新提交；`upstream`：用上游 `scripts/fetch.sh` 的锁定值，新版本编不过时用它退回 |
| `memcomp` | 打开 memcomp（见下文）；切换后必须跑 `full` |
| `upload_image` | 把 AK3 卡刷包（`op13-6.18-ak3.zip`）也传进 artifact。编译机到 GitHub 的上行只有约 85 KB/s，默认不传 |
| `daily_mode`、`clean_build`、`jobs`、`kernel_suffix` | 同上游 |

### 取镜像

每次全绿的 run，镜像存在编译机的 `/home/lily/k618/out-runs/<run 号>-<提交>/`（`/home/dev` 为 `/home/lily` 的软链接），同目录里有 SHA256、`gki.config` 和 `pins.lock`（这次实际用到的外部源码提交），保留最近 10 个。Windows 上可直接访问 UNC 路径 `\\wsl.localhost\Ubuntu-k618\home\lily\k618\out-runs\`。run 摘要里也会给出路径。

### 外部源码跟随（`opt/pins.conf`）

上游把每个外部仓库锁在固定提交上，只有上游改锁定值才会更新。`opt/pins.py` 在 full 构建拉源码之前解析各仓库的最新提交，并在构建期改写 `scripts/fetch.sh` 的锁定值：

- 跟最新：KernelSU（main）、NoMount（master）、ACK（android17-6.18-lts）、一加 13 的源码（sm8750 分支）、参考移植 ref_8550（main）、touch-drivers（最新的 SM8750 发布 tag）、mkbootimg。
- 跟参考移植：一加 15 的 SoC 和模块源码取 ref_8550 provenance 里记录的提交，因为参考移植的 6.18 修复是对着这两棵树写的。
- 不跟：clang 工具链（换编译器会改变代码生成，AutoFDO 采样也是对着它做的）、AnyKernel3（在 `opt/pack_ak3.sh` 按提交锁定）。
- 只报告：打成补丁移植进来的 memcomp，以及上游 fork 本身。它们有新提交时，run 摘要里会标出来，需要手工合并或重新移植。

解析失败（网络不通）时沿用上游锁定值并给出警告，不会让构建失败。

### memcomp（`opt/memcomp/`）

[memcomp](https://github.com/nakixii/linux/tree/memcomp/series-v1) 把回收的匿名页和 shmem 页压缩进 zsmalloc，通过一个专用的 swap entry 类型映射回去，中间没有块设备。移植到 6.18 后，不含写回 swap 的部分。

- 14 个补丁：series 的 10 个提交、6.18 API 适配、Android 的 vendor hook、代替一加 zram_opt 的回收策略、把 PMD 大页拆成 64K 再交给 memcomp。
- 第 15 个补丁（本 fork）：压缩算法是 lz4 时直接调用内核内置的 `LZ4_compress_default` / `LZ4_decompress_safe`，不再经过 crypto 的 acomp、scomp 两层封装，解压也不再等每 CPU 的解压锁；其他压缩算法仍走原来的路径。内核日志里出现 `using lz4 (direct)` 表示快速路径已生效。异步压缩的那一批前台页仍经 crypto 压缩，不走这条路径。
- `zsmalloc.o` 和 `memcomp.o` 用 `-O3` 编译（`opt/common_fix.py`，只在性能调整打开时追加）。
- 开关打开时的配置：`CONFIG_MEMCOMP=y`、`ZRAM=n`、`ZSWAP=n`，压缩算法 lz4（`opt/memcomp/gki.conf`）。同时去掉一加的 hybridswap_zram 和依赖它的 3 个模块（`opt/memcomp/mods-drop.txt`）。没有 zram0 时，ColorOS 不会 swapon。
- 回收策略的参数在 `/sys/module/memcomp/parameters/`：`kswapd_swappiness`（默认 160）、`direct_swappiness`（默认 60）、`max_stored_pct`（默认 75，压缩池里的数据按压缩前大小计，超过内存的这个比例就停止回收匿名页）。压缩池状态看 `/sys/kernel/mm/memcomp/stat`，三个数分别是压缩前字节、压缩后字节、池占用字节。
- 测试（`opt/memcomp/test/`，构建和运行方法写在各文件开头）：`mctest.c` 在 QEMU 里作为 init 运行；`mc64k.c` 在真机上检查 64K 大页能否整块压缩、整块读回；`uffd64k.c` 复现 6.6 记录的 64K UFFDIO_MOVE 边界现象；`uffddbg.c` 查看 UFFDIO_MOVE 停在哪里。

## 真机检查

刷机或 `fastboot boot` 之后，在手机上以 root 跑 `opt/device_check.sh`。它的输出可以和 `device/op13/checks/` 里的基线（当前是 run #60，memcomp 打开）直接 diff。
