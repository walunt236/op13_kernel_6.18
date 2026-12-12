#!/usr/bin/env python3
"""opt/common_fix.py <src/common> —— fork 自己对 GKI 内核源码的小修改（tools/prep_common.sh 调用；幂等）。

每条锚点必须正好一处，否则中止。src/common 每次构建前都还原成干净的工作树，所以每次都重新打。
"""
import os
import sys

C = os.path.abspath(sys.argv[1])
changed = []


def edit(rel, old, new, done=None):
    """old -> new in rel, once; skipped when `done` (default: new) is already there"""
    p = os.path.join(C, rel)
    with open(p, encoding="utf-8", errors="surrogateescape", newline="") as f:
        t = f.read()
    if (done or new) in t:
        return
    if t.count(old) != 1:
        sys.exit(f"common_fix: {rel}: anchor found {t.count(old)} times: {old.strip()[:70]!r}")
    with open(p, "w", encoding="utf-8", errors="surrogateescape", newline="") as f:
        f.write(t.replace(old, new, 1))
    changed.append(rel)


# arm64：Android 默认 rodata=full，线性映射（整个物理内存在内核里的映射）只能用 4 KB 页，内核访问页缓存、slab、
# 网络缓冲区时 TLB 压力大。6.18 在 CPU 支持 BBML2、且不会产生 TLB 冲突异常时，线性映射改用大块映射，需要改权限时
# 再就地拆分。名单只收厂商担保过不产生冲突异常的实现，Oryon 不在其中。一加 13 的 8 颗 Oryon 核（MIDR 0x514f0014、
# 0x513f0014）都报告 ID_AA64MMFR2_EL1.BBM = 2（run #53 上的只读探测模块）。Qualcomm 没有担保"无冲突异常"：
# 加入名单是 fork 的实验。开机加载约 600 个模块时会大量拆分线性映射，冲突异常若存在，开机阶段就会暴露
edit("arch/arm64/kernel/cpufeature.c",
     "\t\tMIDR_ALL_VERSIONS(MIDR_AMPERE1A),\n\t\t{}\n\t};\n\n\t/* Does our cpu guarantee to never raise TLB conflict aborts? */\n",
     "\t\tMIDR_ALL_VERSIONS(MIDR_AMPERE1A),\n"
     "\t\tMIDR_ALL_VERSIONS(MIDR_QCOM_ORYON_X1),\t/* op13 fork: BBM=2 on all cores, no abort attestation (opt/common_fix.py) */\n"
     "\t\t{}\n\t};\n\n\t/* Does our cpu guarantee to never raise TLB conflict aborts? */\n")

# 缺页重试（Barry Song v2 的 1、2、4、5）已进上游：tools/perf_tune.py 的 fault_retry()（上游 53b58f4，
# OP13_PERF=1 时施加），这里不再重复

# memcomp / zsmalloc / 6.18 内存热路径 -O3：上游 tools/perf_tune.py 的 -O3 名单里没有这些文件。名单的标记不在
# （OP13_PERF=0）就跳过，不报错；memcomp.c 只在 memcomp 打开时存在
_MK = "mm/Makefile"
_MK_MARK = "# op13 fork: memcomp/zsmalloc -O3 (opt/common_fix.py)"
_mk_path = os.path.join(C, _MK)
with open(_mk_path, encoding="utf-8", errors="surrogateescape", newline="") as f:
    _mk = f.read()
if "# op13 perf: -O3 (tools/perf_tune.py)" in _mk and _MK_MARK not in _mk:
    if not _mk.endswith("\n"):
        _mk += "\n"
    _objs = ["zsmalloc"]
    if os.path.exists(os.path.join(C, "mm/memcomp.c")):
        _objs.append("memcomp")
    # 6.18 缺页/映射热路径：vma、mmap 在缺页与 mmap 主路径上，huge_memory 在 THP 上，madvise 在
    # MADV_* 与 khugepaged 协作路径上
    _objs += ["vma", "mmap", "huge_memory", "madvise"]
    _mk += "\n" + _MK_MARK + "\n" + "".join(
        f"CFLAGS_{o}.o += -O3 -mno-global-merge\n" for o in _objs)
    with open(_mk_path, "w", encoding="utf-8", errors="surrogateescape", newline="") as f:
        f.write(_mk)
    changed.append(_MK)

# contpte.o：arch/arm64/mm/Makefile，上游 -O3 名单只收了 fault.o。pte 连续映射的拆分/合并是 fork 的
# 大块映射路径上最热的一段，标记不在时同样静默跳过
_MK_A64 = "arch/arm64/mm/Makefile"
_MK_A64_MARK = "# op13 fork: contpte -O3 (opt/common_fix.py)"
_a64_path = os.path.join(C, _MK_A64)
with open(_a64_path, encoding="utf-8", errors="surrogateescape", newline="") as f:
    _a64 = f.read()
if "# op13 perf: -O3 (tools/perf_tune.py)" in _a64 and _MK_A64_MARK not in _a64:
    if not _a64.endswith("\n"):
        _a64 += "\n"
    _a64 += "\n" + _MK_A64_MARK + "\n" + "CFLAGS_contpte.o += -O3 -mno-global-merge\n"
    with open(_a64_path, "w", encoding="utf-8", errors="surrogateescape", newline="") as f:
        f.write(_a64)
    changed.append(_MK_A64)

# SLUB per-CPU sheaves：6.18 只给 mm/vma_init.c（vma）与 lib/maple_tree.c（maple_node）开了容量 32，其余走
# 普通 freelist。dentry / filp / skbuff_head_cache 是全系统分配量最大的几个 cache（run #63 上 dentry 15.3 万
# 活跃对象），批量搬移能少走 slab freelist。sheaf 的 cache 不参与合并，slub_debug 打开时内核自动忽略该参数
edit("fs/file_table.c",
     "\t\t.freeptr_offset = offsetof(struct file, f_freeptr),\n"
     "\t};\n"
     "\n"
     '\tfilp_cachep = kmem_cache_create("filp", sizeof(struct file), &args,\n'
     "\t\t\t\tSLAB_HWCACHE_ALIGN | SLAB_PANIC |\n"
     "\t\t\t\tSLAB_ACCOUNT | SLAB_TYPESAFE_BY_RCU);\n"
     "\n"
     "\targs.freeptr_offset = offsetof(struct backing_file, bf_freeptr);\n",
     "\t\t.freeptr_offset = offsetof(struct file, f_freeptr),\n"
     "\t\t.sheaf_capacity = 32,\t/* op13 fork: sheaves for filp (opt/common_fix.py) */\n"
     "\t};\n"
     "\n"
     '\tfilp_cachep = kmem_cache_create("filp", sizeof(struct file), &args,\n'
     "\t\t\t\tSLAB_HWCACHE_ALIGN | SLAB_PANIC |\n"
     "\t\t\t\tSLAB_ACCOUNT | SLAB_TYPESAFE_BY_RCU);\n"
     "\n"
     "\targs.freeptr_offset = offsetof(struct backing_file, bf_freeptr);\n"
     "\targs.sheaf_capacity = 0;\t/* op13 fork: bfilp stays default (opt/common_fix.py) */\n")

edit("fs/dcache.c",
     "\tdentry_cache = KMEM_CACHE_USERCOPY(dentry,\n"
     "\t\tSLAB_RECLAIM_ACCOUNT|SLAB_PANIC|SLAB_ACCOUNT,\n"
     "\t\td_shortname.string);\n",
     "\t/* op13 fork: sheaves for dentry (opt/common_fix.py) */\n"
     "\tstruct kmem_cache_args args = {\n"
     "\t\t.align = __alignof__(struct dentry),\n"
     "\t\t.useroffset = offsetof(struct dentry, d_shortname.string),\n"
     "\t\t.usersize = sizeof_field(struct dentry, d_shortname.string),\n"
     "\t\t.sheaf_capacity = 32,\n"
     "\t};\n"
     "\n"
     '\tdentry_cache = kmem_cache_create("dentry", sizeof(struct dentry), &args,\n'
     "\t\tSLAB_RECLAIM_ACCOUNT|SLAB_PANIC|SLAB_ACCOUNT);\n")

edit("net/core/skbuff.c",
     '\tnet_hotdata.skbuff_cache = kmem_cache_create_usercopy("skbuff_head_cache",\n'
     "\t\t\t\t\t      sizeof(struct sk_buff),\n"
     "\t\t\t\t\t      0,\n"
     "\t\t\t\t\t      SLAB_HWCACHE_ALIGN|SLAB_PANIC|\n"
     "\t\t\t\t\t\tFLAG_SKB_NO_MERGE,\n"
     "\t\t\t\t\t      offsetof(struct sk_buff, cb),\n"
     "\t\t\t\t\t      sizeof_field(struct sk_buff, cb),\n"
     "\t\t\t\t\t      NULL);\n",
     "\t/* op13 fork: sheaves for skbuff_head_cache (opt/common_fix.py) */\n"
     "\tstruct kmem_cache_args args = {\n"
     "\t\t.useroffset = offsetof(struct sk_buff, cb),\n"
     "\t\t.usersize = sizeof_field(struct sk_buff, cb),\n"
     "\t\t.sheaf_capacity = 32,\n"
     "\t};\n"
     "\n"
     '\tnet_hotdata.skbuff_cache = kmem_cache_create("skbuff_head_cache",\n'
     "\t\t\t\t\t      sizeof(struct sk_buff),\n"
     "\t\t\t\t\t      &args,\n"
     "\t\t\t\t\t      SLAB_HWCACHE_ALIGN|SLAB_PANIC|\n"
     "\t\t\t\t\t\tFLAG_SKB_NO_MERGE);\n")

print(f"common_fix: {len(changed)} changes" + (f" ({', '.join(changed)})" if changed else ""))
