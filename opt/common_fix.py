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

# memcomp / zsmalloc -O3：上游 tools/perf_tune.py 的 -O3 名单里没有这两个文件。名单的标记不在（OP13_PERF=0）就
# 跳过，不报错；memcomp.c 只在 memcomp 打开时存在
_MK = "mm/Makefile"
_MK_MARK = "# op13 fork: memcomp/zsmalloc -O3 (opt/common_fix.py)"
_mk_path = os.path.join(C, _MK)
with open(_mk_path, encoding="utf-8", errors="surrogateescape", newline="") as f:
    _mk = f.read()
if "# op13 perf: -O3 (tools/perf_tune.py)" in _mk and _MK_MARK not in _mk:
    if not _mk.endswith("\n"):
        _mk += "\n"
    _mk += "\n" + _MK_MARK + "\n" + "CFLAGS_zsmalloc.o += -O3 -mno-global-merge\n"
    if os.path.exists(os.path.join(C, "mm/memcomp.c")):
        _mk += "CFLAGS_memcomp.o += -O3 -mno-global-merge\n"
    with open(_mk_path, "w", encoding="utf-8", errors="surrogateescape", newline="") as f:
        f.write(_mk)
    changed.append(_MK)

print(f"common_fix: {len(changed)} changes" + (f" ({', '.join(changed)})" if changed else ""))
