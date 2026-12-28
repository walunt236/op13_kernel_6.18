#!/usr/bin/env python3
"""GKI 源码微调（BBML2、热路径 -O3、SLUB sheaves、bootloader 参数中和、2MB TEXT_HOT、binder_debug 短路）。"""
import os
import sys

C = os.path.abspath(sys.argv[1])
changed = []


def _rw(rel, text=None):
    p = os.path.join(C, rel)
    if text is None:
        with open(p, encoding="utf-8", errors="surrogateescape", newline="") as f:
            return f.read()
    with open(p, "w", encoding="utf-8", errors="surrogateescape", newline="") as f:
        f.write(text)


def edit(rel, old, new, done=None):
    t = _rw(rel)
    if (done or new) in t:
        return
    if t.count(old) != 1:
        sys.exit(f"common_fix: {rel}: anchor found {t.count(old)} times: {old.strip()[:70]!r}")
    _rw(rel, t.replace(old, new, 1))
    changed.append(rel)


def append_block(rel, mark, lines, req=None, optional=False):
    if optional and not os.path.exists(os.path.join(C, rel)):
        return
    t = _rw(rel)
    if (req and req not in t) or mark in t:
        return
    if not t.endswith("\n"):
        t += "\n"
    _rw(rel, t + "\n" + mark + "\n" + "\n".join(lines) + "\n")
    changed.append(rel)


# Oryon BBML2 no-abort linear huge mappings
_BBM_TAIL = "\t\t{}\n\t};\n\n\t/* Does our cpu guarantee to never raise TLB conflict aborts? */\n"
edit("arch/arm64/kernel/cpufeature.c", "\t\tMIDR_ALL_VERSIONS(MIDR_AMPERE1A),\n" + _BBM_TAIL,
     "\t\tMIDR_ALL_VERSIONS(MIDR_AMPERE1A),\n"
     "\t\tMIDR_ALL_VERSIONS(MIDR_QCOM_ORYON_X1),\t/* op13 fork: BBM=2 on all cores, no abort attestation (opt/common_fix.py) */\n"
     + _BBM_TAIL)

# Hot-path -O3 Makefiles (requires perf_tune.py marker)
_PERF_MARK = "# op13 perf: -O3 (tools/perf_tune.py)"
_mm_objs = ["zsmalloc"] + (["memcomp"] if os.path.exists(os.path.join(C, "mm/memcomp.c")) else []) + ["vma", "mmap", "huge_memory", "madvise"]
append_block("mm/Makefile", "# op13 fork: memcomp/zsmalloc -O3 (opt/common_fix.py)",
             [f"CFLAGS_{o}.o += -O3 -mno-global-merge" for o in _mm_objs], req=_PERF_MARK)
append_block("arch/arm64/mm/Makefile", "# op13 fork: contpte -O3 (opt/common_fix.py)",
             ["CFLAGS_contpte.o += -O3 -mno-global-merge"], req=_PERF_MARK)

# SLUB per-CPU sheaves
_FILP_MID = (
    "\t};\n\n"
    '\tfilp_cachep = kmem_cache_create("filp", sizeof(struct file), &args,\n'
    "\t\t\t\tSLAB_HWCACHE_ALIGN | SLAB_PANIC |\n\t\t\t\tSLAB_ACCOUNT | SLAB_TYPESAFE_BY_RCU);\n\n"
    "\targs.freeptr_offset = offsetof(struct backing_file, bf_freeptr);\n"
)
edit("fs/file_table.c", "\t\t.freeptr_offset = offsetof(struct file, f_freeptr),\n" + _FILP_MID,
     "\t\t.freeptr_offset = offsetof(struct file, f_freeptr),\n"
     "\t\t.sheaf_capacity = 32,\t/* op13 fork: sheaves for filp (opt/common_fix.py) */\n"
     + _FILP_MID + "\targs.sheaf_capacity = 0;\t/* op13 fork: bfilp stays default (opt/common_fix.py) */\n")

edit("fs/dcache.c",
     "\tdentry_cache = KMEM_CACHE_USERCOPY(dentry,\n\t\tSLAB_RECLAIM_ACCOUNT|SLAB_PANIC|SLAB_ACCOUNT,\n\t\td_shortname.string);\n",
     "\t/* op13 fork: sheaves for dentry (opt/common_fix.py) */\n"
     "\tstruct kmem_cache_args args = {\n"
     "\t\t.align = __alignof__(struct dentry),\n"
     "\t\t.useroffset = offsetof(struct dentry, d_shortname.string),\n"
     "\t\t.usersize = sizeof_field(struct dentry, d_shortname.string),\n"
     "\t\t.sheaf_capacity = 32,\n\t};\n\n"
     '\tdentry_cache = kmem_cache_create("dentry", sizeof(struct dentry), &args,\n'
     "\t\tSLAB_RECLAIM_ACCOUNT|SLAB_PANIC|SLAB_ACCOUNT);\n")

edit("net/core/skbuff.c",
     '\tnet_hotdata.skbuff_cache = kmem_cache_create_usercopy("skbuff_head_cache",\n'
     "\t\t\t\t\t      sizeof(struct sk_buff),\n\t\t\t\t\t      0,\n"
     "\t\t\t\t\t      SLAB_HWCACHE_ALIGN|SLAB_PANIC|\n\t\t\t\t\t\tFLAG_SKB_NO_MERGE,\n"
     "\t\t\t\t\t      offsetof(struct sk_buff, cb),\n\t\t\t\t\t      sizeof_field(struct sk_buff, cb),\n"
     "\t\t\t\t\t      NULL);\n",
     "\t/* op13 fork: sheaves for skbuff_head_cache (opt/common_fix.py) */\n"
     "\tstruct kmem_cache_args args = {\n"
     "\t\t.useroffset = offsetof(struct sk_buff, cb),\n"
     "\t\t.usersize = sizeof_field(struct sk_buff, cb),\n"
     "\t\t.sheaf_capacity = 32,\n\t};\n\n"
     '\tnet_hotdata.skbuff_cache = kmem_cache_create("skbuff_head_cache",\n'
     "\t\t\t\t\t      sizeof(struct sk_buff),\n\t\t\t\t\t      &args,\n"
     "\t\t\t\t\t      SLAB_HWCACHE_ALIGN|SLAB_PANIC|\n\t\t\t\t\t\tFLAG_SKB_NO_MERGE);\n")

edit("mm/rmap.c",
     '\tanon_vma_cachep = kmem_cache_create("anon_vma", sizeof(struct anon_vma),\n'
     "\t\t\t0, SLAB_TYPESAFE_BY_RCU|SLAB_PANIC|SLAB_ACCOUNT,\n\t\t\tanon_vma_ctor);\n"
     "\tanon_vma_chain_cachep = KMEM_CACHE(anon_vma_chain,\n\t\t\tSLAB_PANIC|SLAB_ACCOUNT);\n",
     "\t/* op13 fork: sheaves for anon_vma / anon_vma_chain (opt/common_fix.py) */\n"
     "\tstruct kmem_cache_args anon_vma_args = {\n\t\t.ctor = anon_vma_ctor,\n\t\t.sheaf_capacity = 32,\n\t};\n"
     "\tstruct kmem_cache_args anon_vma_chain_args = {\n\t\t.align = __alignof__(struct anon_vma_chain),\n\t\t.sheaf_capacity = 32,\n\t};\n\n"
     '\tanon_vma_cachep = kmem_cache_create("anon_vma", sizeof(struct anon_vma),\n'
     "\t\t\t&anon_vma_args, SLAB_TYPESAFE_BY_RCU|SLAB_PANIC|SLAB_ACCOUNT);\n"
     '\tanon_vma_chain_cachep = kmem_cache_create("anon_vma_chain",\n'
     "\t\t\tsizeof(struct anon_vma_chain), &anon_vma_chain_args,\n\t\t\tSLAB_PANIC|SLAB_ACCOUNT);\n")

_ZS_MID = '\tchar *name;\n\n\tname = kasprintf(GFP_KERNEL, "zs_handle-%s", pool->name);\n\tif (!name)\n\t\treturn -ENOMEM;\n\tpool->handle_cachep = kmem_cache_create(name, ZS_HANDLE_SIZE,\n'
edit("mm/zsmalloc.c", "static int create_cache(struct zs_pool *pool)\n{\n" + _ZS_MID + "\t\t\t\t\t\t0, 0, NULL);\n",
     "static int create_cache(struct zs_pool *pool)\n{\n\tstruct kmem_cache_args zs_handle_args = {\n\t\t.sheaf_capacity = 32,\n\t};\n"
     + _ZS_MID + "\t\t\t\t\t\t&zs_handle_args, 0);\n")

_SEC_HDR = "\t/*\n\t * Create any kmem_caches needed for blobs\n\t */\n"
edit("security/security.c",
     _SEC_HDR + '\tif (blob_sizes.lbs_file)\n\t\tlsm_file_cache = kmem_cache_create("lsm_file_cache",\n\t\t\t\t\t\t   blob_sizes.lbs_file, 0,\n\t\t\t\t\t\t   SLAB_PANIC, NULL);\n',
     _SEC_HDR + "\tif (blob_sizes.lbs_file) {\n\t\tstruct kmem_cache_args lsm_file_args = {\n\t\t\t.sheaf_capacity = 32,\n\t\t};\n\n"
     '\t\tlsm_file_cache = kmem_cache_create("lsm_file_cache",\n\t\t\t\t\t\t   blob_sizes.lbs_file,\n\t\t\t\t\t\t   &lsm_file_args,\n\t\t\t\t\t\t   SLAB_PANIC);\n\t}\n')

_VM_HEAD = "void __init vmalloc_init(void)\n{\n\tstruct shrinker *vmap_node_shrinker;\n\tstruct vmap_area *va;\n\tstruct vmap_node *vn;\n\tstruct vm_struct *tmp;\n\tint i;\n"
_VM_CMT = "\n\t/*\n\t * Create the cache for vmap_area objects.\n\t */\n"
edit("mm/vmalloc.c", _VM_HEAD + _VM_CMT + "\tvmap_area_cachep = KMEM_CACHE(vmap_area, SLAB_PANIC);\n",
     _VM_HEAD + "\tstruct kmem_cache_args vmap_area_args = {\n\t\t.align = __alignof__(struct vmap_area),\n\t\t.sheaf_capacity = 32,\n\t};\n"
     + _VM_CMT + '\tvmap_area_cachep = kmem_cache_create("vmap_area",\n\t\t\t\t\t     sizeof(struct vmap_area),\n\t\t\t\t\t     &vmap_area_args, SLAB_PANIC);\n')

_PID_BODY = (
    "\t/* Verify no one has done anything silly: */\n\tBUILD_BUG_ON(PID_MAX_LIMIT >= PIDNS_ADDING);\n\n"
    "\t/* bump default and minimum pid_max based on number of cpus */\n"
    "\tinit_pid_ns.pid_max = min(pid_max_max, max_t(int, init_pid_ns.pid_max,\n"
    "\t\t\t\t  PIDS_PER_CPU_DEFAULT * num_possible_cpus()));\n"
    "\tpid_max_min = max_t(int, pid_max_min,\n\t\t\t\tPIDS_PER_CPU_MIN * num_possible_cpus());\n"
    '\tpr_info("pid_max: default: %u minimum: %u\\n", init_pid_ns.pid_max, pid_max_min);\n\n'
    '\tidr_init(&init_pid_ns.idr);\n\n\tinit_pid_ns.pid_cachep = kmem_cache_create("pid",\n\t\t\tstruct_size_t(struct pid, numbers, 1),\n'
)
edit("kernel/pid.c", "void __init pid_idr_init(void)\n{\n" + _PID_BODY + "\t\t\t__alignof__(struct pid),\n\t\t\tSLAB_HWCACHE_ALIGN | SLAB_PANIC | SLAB_ACCOUNT,\n\t\t\tNULL);\n",
     "void __init pid_idr_init(void)\n{\n\tstruct kmem_cache_args pid_args = {\n\t\t.align = __alignof__(struct pid),\n\t\t.sheaf_capacity = 32,\n\t};\n\n"
     + _PID_BODY + "\t\t\t&pid_args,\n\t\t\tSLAB_HWCACHE_ALIGN | SLAB_PANIC | SLAB_ACCOUNT);\n")

_RT_BODY = (
    "\n\tBUILD_BUG_ON(RADIX_TREE_MAX_TAGS + __GFP_BITS_SHIFT > 32);\n"
    "\tBUILD_BUG_ON(ROOT_IS_IDR & ~GFP_ZONEMASK);\n\tBUILD_BUG_ON(XA_CHUNK_SIZE > 255);\n"
    '\tradix_tree_node_cachep = kmem_cache_create("radix_tree_node",\n'
)
edit("lib/radix-tree.c", "\tint ret;\n" + _RT_BODY + "\t\t\tsizeof(struct radix_tree_node), 0,\n\t\t\tSLAB_PANIC | SLAB_RECLAIM_ACCOUNT,\n\t\t\tradix_tree_node_ctor);\n",
     "\tint ret;\n\tstruct kmem_cache_args radix_tree_node_args = {\n\t\t.ctor = radix_tree_node_ctor,\n\t\t.sheaf_capacity = 16,\n\t};\n"
     + _RT_BODY + "\t\t\tsizeof(struct radix_tree_node),\n\t\t\t&radix_tree_node_args,\n\t\t\tSLAB_PANIC | SLAB_RECLAIM_ACCOUNT);\n")

# Bootloader param neutralization, 2MB TEXT_HOT, binder_debug short-circuit
edit("mm/vmalloc.c",
     'static int __init set_nohugevmalloc(char *str)\n{\n\tvmap_allow_huge = false;\n\treturn 0;\n}\nearly_param("nohugevmalloc", set_nohugevmalloc);\n',
     'static int __init set_nohugevmalloc(char *str)\n{\n\t/* op13 fork: ignore bootloader nohugevmalloc (opt/common_fix.py) */\n'
     '\tpr_info("vmalloc: ignoring bootloader nohugevmalloc (vmap_allow_huge=%d)\\n", vmap_allow_huge);\n\treturn 0;\n}\nearly_param("nohugevmalloc", set_nohugevmalloc);\n')

edit("lib/stackdepot.c",
     'static int __init disable_stack_depot(char *str)\n{\n\treturn kstrtobool(str, &stack_depot_disabled);\n}\nearly_param("stack_depot_disable", disable_stack_depot);\n',
     'static int __init disable_stack_depot(char *str)\n{\n'
     "\t/* op13 fork: keep stack_depot_disable=on; ignore later bootloader =off (opt/common_fix.py) */\n"
     "\tbool val;\n\tint ret = kstrtobool(str, &val);\n\n\tif (!ret && val)\n\t\tstack_depot_disabled = true;\n\treturn ret;\n}\n"
     'early_param("stack_depot_disable", disable_stack_depot);\n')

edit("include/asm-generic/vmlinux.lds.h",
     "\t\tTEXT_UNLIKELY\t\t\t\t\t\t\\\n\t\t. = ALIGN(PAGE_SIZE);\t\t\t\t\t\\\n\t\tTEXT_HOT\t\t\t\t\t\t\\\n",
     "\t\tTEXT_UNLIKELY\t\t\t\t\t\t\\\n\t\t. = ALIGN(SZ_2M);\t/* op13 fork: 2MB PMD align (opt/common_fix.py) */\t\\\n\t\tTEXT_HOT\t\t\t\t\t\t\\\n")

_BDBG_BODY = (
    "(int mask, const char *format, ...)\n{\n\tstruct va_format vaf;\n\tva_list args;\n\n"
    "\tif (binder_debug_mask & mask) {\n\t\tva_start(args, format);\n\t\tvaf.va = &args;\n"
    '\t\tvaf.fmt = format;\n\t\tpr_info_ratelimited("%pV", &vaf);\n\t\tva_end(args);\n\t}\n}\n'
)
edit("drivers/android/binder.c", "static __printf(2, 3) void binder_debug" + _BDBG_BODY,
     "static noinline __printf(2, 3) void __binder_debug" + _BDBG_BODY +
     "\n/* op13 fork: short-circuit the out-of-line varargs call at the call sites (opt/common_fix.py) */\n"
     "#define binder_debug(mask, x...) \\\n\tdo { \\\n\t\tif (unlikely(binder_debug_mask & (mask))) \\\n\t\t\t__binder_debug(mask, x); \\\n\t} while (0)\n")

edit("drivers/android/binder_alloc.c",
     "#define binder_alloc_debug(mask, x...) \\\n\tdo { \\\n\t\tif (binder_alloc_debug_mask & mask) \\\n\t\t\tpr_info_ratelimited(x); \\\n\t} while (0)\n",
     "#define binder_alloc_debug(mask, x...) \\\n\tdo { \\\n\t\tif (unlikely(binder_alloc_debug_mask & (mask))) \\\n\t\t\tpr_info_ratelimited(x); \\\n\t} while (0)\n")

# Strip AOSP-only rustc flags unsupported by upstream rustc
_mt = _rw("Makefile")
_mt_new = _mt.replace("\t\t    -Zomit-crate-disambiguators=y \\\n", "").replace("\t\t    -Zomit-impl-disambiguators=y \\\n", "")
if _mt_new != _mt:
    _rw("Makefile", _mt_new)
    changed.append("Makefile")

# ARM64 Rust Oryon codegen + hot-path -Copt-level=3
_A64_RUST = (
    "ifeq ($(call rustc-min-version, 108500),y)\n"
    "KBUILD_RUSTFLAGS += --target=aarch64-unknown-none-softfloat\nelse\n"
    'KBUILD_RUSTFLAGS += --target=aarch64-unknown-none -Ctarget-feature="-neon"\nendif\n'
)
edit("arch/arm64/Makefile", _A64_RUST, _A64_RUST +
     "# op13 fork: Oryon Rust codegen (opt/common_fix.py)\n"
     "KBUILD_RUSTFLAGS += -Ctarget-cpu=oryon-1 "
     "-Cllvm-args=-enable-ext-tsp-block-placement=1 "
     "-Cllvm-args=-partial-unrolling-threshold=16 "
     "-Cllvm-args=-enable-load-pre -Cllvm-args=-enable-constraint-elimination "
     "-Cllvm-args=-enable-misched=true -Cllvm-args=-misched-postra=true "
     "-Cllvm-args=-enable-aarch64-lsr-cost-opt -Cllvm-args=-enable-aarch64-or-like-select "
     "-Cllvm-args=-enable-loop-distribute -Cllvm-args=-vectorizer-min-trip-count=2\n",
     done="# op13 fork: Oryon Rust codegen (opt/common_fix.py)")

append_block("drivers/android/binder/Makefile", "# op13 fork: rust_binder -O3 (opt/common_fix.py)",
             ["RUSTFLAGS_rust_binder_main.o += -Copt-level=3"] +
             [f"CFLAGS_rust_binder{s}.o += -O3 -mno-global-merge" for s in ("fs", "_events", "_hooks")],
             optional=True)
append_block("rust/Makefile", "# op13 fork: rust kernel/pin_init -O3 (opt/common_fix.py)",
             ["RUSTFLAGS_kernel.o += -Copt-level=3", "RUSTFLAGS_pin_init.o += -Copt-level=3"], optional=True)

edit("kernel/sched/cputime.c",
     "\t\tif (vtime->state == VTIME_GUEST)\n\t\t\tgtime += vtime->gtime + vtime_delta(vtime);\n\n\t} while (read_seqcount_retry(&vtime->seqcount, seq));\n\n\treturn gtime;\n}\n",
     "\t\tif (vtime->state == VTIME_GUEST)\n\t\t\tgtime += vtime->gtime + vtime_delta(vtime);\n\n\t} while (read_seqcount_retry(&vtime->seqcount, seq));\n\n\treturn gtime;\n}\nEXPORT_SYMBOL_GPL(task_gtime);\t/* op13 fork: NO_HZ_FULL vtime export (opt/common_fix.py) */\n",
     done="EXPORT_SYMBOL_GPL(task_gtime);")

edit("kernel/sched/cputime.c",
     "\t\tif (vtime->state == VTIME_SYS)\n\t\t\t*stime += vtime->stime + delta;\n\t\telse\n\t\t\t*utime += vtime->utime + delta;\n\t} while (read_seqcount_retry(&vtime->seqcount, seq));\n\n\treturn ret;\n}\n",
     "\t\tif (vtime->state == VTIME_SYS)\n\t\t\t*stime += vtime->stime + delta;\n\t\telse\n\t\t\t*utime += vtime->utime + delta;\n\t} while (read_seqcount_retry(&vtime->seqcount, seq));\n\n\treturn ret;\n}\nEXPORT_SYMBOL_GPL(task_cputime);\t/* op13 fork: NO_HZ_FULL msm_sysstats export (opt/common_fix.py) */\n",
     done="EXPORT_SYMBOL_GPL(task_cputime);")

# upstream/dev e554cce: accept nvmem cells whose bits widen past reg (SM8750 sm1510_present@5d)
# so sdam@7000 & qcom,regulator-ocp-notifier bind and PMIC rails release boot votes for deep sleep
edit("drivers/nvmem/core.c",
     "\t\t\tif (info.bit_offset >= BITS_PER_BYTE * info.bytes ||\n"
     "\t\t\t    info.nbits < 1 ||\n"
     "\t\t\t    info.bit_offset + info.nbits > BITS_PER_BYTE * info.bytes) {\n",
     "\t\t\t/* op13: bits past reg widen the cell, as on 6.6 (opt/common_fix.py) */\n"
     "\t\t\tif (info.bit_offset >= BITS_PER_BYTE * info.bytes ||\n"
     "\t\t\t    info.nbits < 1) {\n",
     done="op13: bits past reg")

# android17-6.18-lts 9a2b741e3 added nvmem_reg_{read,write} OOB checks against
# nvmem->size, but qcom-spmi-sdam leaves config.size == 0 (all 12 spmi_sdam0..11
# validate 0x40..0x40+size-1 and PBS triggers 0xE5/0xE6 in sdam_is_valid).
# Guard with nvmem->size != 0 so sized nvmem devices keep OOB protection while
# unsized providers like qcom-spmi-sdam do not fail every access with -ERANGE.
_nvmem_t = _rw("drivers/nvmem/core.c")
_nvmem_oob = "\tif (offset > nvmem->size || bytes > nvmem->size - offset)\n\t\treturn -ERANGE;\n"
_nvmem_guarded = (
    "\t/* op13: allow unsized providers (qcom-spmi-sdam, size=0) to validate in reg_read/write (opt/common_fix.py) */\n"
    "\tif (nvmem->size && (offset > nvmem->size || bytes > nvmem->size - offset))\n"
    "\t\treturn -ERANGE;\n"
)
if "op13: allow unsized providers" not in _nvmem_t and _nvmem_oob in _nvmem_t:
    if _nvmem_t.count(_nvmem_oob) != 2:
        sys.exit(f"common_fix: drivers/nvmem/core.c: expected 2 nvmem->size OOB checks, found {_nvmem_t.count(_nvmem_oob)}")
    _rw("drivers/nvmem/core.c", _nvmem_t.replace(_nvmem_oob, _nvmem_guarded))
    changed.append("drivers/nvmem/core.c")

# M23: make AUDITSYSCALL selectable so opt/gki.conf can disable syscall audit hooks while keeping AUDIT=y for Android logd/SELinux
edit("init/Kconfig",
     "config AUDITSYSCALL\n\tdef_bool y\n\tdepends on AUDIT && HAVE_ARCH_AUDITSYSCALL\n\tselect FSNOTIFY\n",
     "config AUDITSYSCALL\n\tbool \"Enable system-call auditing support\"\n\tdefault y\n\tdepends on AUDIT && HAVE_ARCH_AUDITSYSCALL\n\tselect FSNOTIFY\n",
     done="Enable system-call auditing support")

print(f"common_fix: {len(changed)} changes" + (f" ({', '.join(changed)})" if changed else ""))
