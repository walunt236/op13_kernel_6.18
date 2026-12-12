#!/usr/bin/env python3
"""opt/vendor_fix.py [--if-present] [--only <text>] <tree> —— fork 自己的 vendor 驱动源码修复（幂等），只放上游
scripts/vendor_fix.py 没有的。

上游的 scripts/vendor_fix.py（来自本 fork，2026-12-11 合入上游）先在 op13 树上跑（build_vendor.sh，prepare 之后）；
本文件在它之后、存入 vendor-prep-cache 之前调用（opt/apply_inject.py），scripts/build_display.sh 从这棵树拷显示
驱动，所以显示驱动的修复也在这里生效。每条修复在每个匹配文件里锚点必须正好一处，否则中止；不带 --if-present 时
一个匹配文件都没有也中止。落地另由 build_vendor 的 opt 修复检查核对。

面板命令跟踪两条日志（ADFR_INFO、OPLUS_DSI_INFO 的 dsi_cmd）的限频已合入上游 scripts/vendor_fix.py 的 RL_WRAP
（上游 53b58f4，标记 "op13: rate-limited"），在 op13 树上由它施加；本文件的 RL_WRAP 现为空，框架留着放本 fork
以后独有的驱动修复。往 RL_WRAP 加条目时，标记是 "op13 fork: rate-limited"，和上游的不同。
"""
import os
import pathlib
import sys

args = sys.argv[1:]
IF_PRESENT = False
ONLY = None	# --only <text>: just the fixes whose file pattern contains it (the op15 tree: its Wi-Fi only)
while args and args[0].startswith("--"):
    if args[0] == "--if-present":
        IF_PRESENT = True
        args = args[1:]
    elif args[0] == "--only":
        ONLY = args[1]
        args = args[2:]
    else:
        sys.exit(f"vendor_fix: unknown option {args[0]}")
T = os.path.abspath(args[0])

# 每条：(树内文件名，旧文本，新文本，已修标记)。文件名匹配树里所有同名文件：prepare 把目录链接换成了拷贝
# （charger/bazel/v2 -> ../v2 成了真目录），Bazel 定义编的是拷贝里那份，每一份都要修，且每一份锚点都必须正好一处
# 每条：(文件 glob，旧文本，新文本，已修标记)。文件名匹配树里所有同名文件（prepare 把目录链接换成了拷贝），
# 每一份都修、每一份锚点都必须正好一处。上游已有的修复不在这里重复
FIXES = []

# ---- 按调用点限频：把一条日志调用语句包成 { if (每分钟最多 3 次) 原语句; }。只用 printk.h 自带的
# ratelimit_types.h（RATELIMIT_STATE_INIT_FLAGS、__ratelimit），不需要新 include；包上花括号，原来是
# if/else 的单语句分支也不变。每条：(文件 glob，调用开头的原文，说明)。glob 以 **/ 开头，op13 树和
# build_extra 的单目录拷贝都能匹配
RL_MARK = "/* op13 fork: rate-limited (opt/vendor_fix.py) */"
RL_COND = ("({ static struct ratelimit_state op13_rs = RATELIMIT_STATE_INIT_FLAGS(op13_rs, 60 * HZ, 3, "
           "RATELIMIT_MSG_ON_RELEASE); __ratelimit(&op13_rs); })")
RL_WRAP = []


def stmt_end(t, i):
    """index just past the ';' that ends the call statement starting at t[i] (parentheses and literals aware)"""
    j = t.index("(", i)
    depth, k = 0, j
    while k < len(t):
        c = t[k]
        if c in "\"'":
            q, k = c, k + 1
            while t[k] != q:
                k += 2 if t[k] == "\\" else 1
        elif c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
            if depth == 0:
                break
        k += 1
    k += 1
    while t[k] in " \t":
        k += 1
    if t[k] != ";":
        sys.exit(f"vendor_fix: call at offset {i} is not a statement")
    return k + 1


def files(pattern):
    if pattern.startswith("**/"):
        # by the end of the full path, the tree's own directory included: build_extra's copy of
        # touchpanel/synaptics_hbp is <W>/synaptics_hbp, whose files sit right in the tree passed
        tail = "/" + pattern[3:]
        paths = sorted(pathlib.Path(dp, fn) for dp, _dn, fns in os.walk(T) for fn in fns
                       if os.path.join(dp, fn).endswith(tail))
        paths = [p for p in paths if p.is_file() and not p.is_symlink()]
    else:
        paths = sorted(p for p in pathlib.Path(T).glob(pattern) if p.is_file() and not p.is_symlink())
    if not paths and not IF_PRESENT:
        sys.exit(f"vendor_fix: no {pattern} in {T}")
    return paths


n = 0
for pattern, call in RL_WRAP:
    if ONLY and ONLY not in pattern:
        continue
    for p in files(pattern):
        rel = p.relative_to(T)
        t = p.read_text(encoding="utf-8", errors="surrogateescape")
        if f"{RL_MARK} {call}" in t:
            continue
        if t.count(call) != 1:
            sys.exit(f"vendor_fix: {rel}: call found {t.count(call)} times: {call[:70]!r}")
        i = t.index(call)
        e = stmt_end(t, i)
        # the marker sits right before the call: "<RL_MARK> <call>" is how a patched file is recognised
        t = t[:i] + f"{{ if ({RL_COND}) {RL_MARK} " + t[i:e] + " }" + t[e:]
        with open(p, "w", encoding="utf-8", errors="surrogateescape", newline="") as f:
            f.write(t)
        print(f"vendor_fix: {rel}: rate-limited {call[:40]}")
        n += 1

for pattern, old, new, done in FIXES:
    if ONLY and ONLY not in pattern:
        continue
    paths = files(pattern)
    if not paths:
        continue
    for p in paths:
        rel = p.relative_to(T)
        t = p.read_text(encoding="utf-8", errors="surrogateescape")
        if done in t:
            continue
        if t.count(old) != 1:
            sys.exit(f"vendor_fix: {rel}: anchor found {t.count(old)} times: {old.strip()[:70]!r}")
        with open(p, "w", encoding="utf-8", errors="surrogateescape", newline="") as f:
            f.write(t.replace(old, new, 1))
        print(f"vendor_fix: {rel}")
        n += 1
print(f"vendor_fix: {n} fixes applied to {T}")
