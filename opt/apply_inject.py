#!/usr/bin/env python3
"""Fork 构建期注入（opt/apply.sh 调用，幂等；--fetch-only 仅注入 fetch.sh）。"""
import os
import pathlib
import re
import subprocess
import sys

FETCH_ONLY = len(sys.argv) == 3 and sys.argv[1] == "--fetch-only"
root = pathlib.Path(sys.argv[2 if FETCH_ONLY else 1]).resolve()

PARALLEL_STRIP_BLOCK = r'''# op13: parallel strip+sign（xargs -P，任一失败整体非零）
{
	declare -A _op13_seen=()
	while IFS= read -r -d '' f; do
		_op13_seen["${f##*/}"]="$f"
	done < <(find "$S" -name '*.ko' -print0
		for f in "$ROOT"/out/tpmods/*.ko "$ROOT"/out/oplusmods/*.ko "$ROOT"/out/extramods/*.ko "$ROOT"/out/vendormods/*.ko "$ROOT"/out/waltmods/*.ko "$B"/helpers/*.ko; do
			[ -f "$f" ] && printf '%s\0' "$f"
		done)
	printf '%s\0' "${_op13_seen[@]}"
} | K="$K" O="$O" xargs -0 -r -n1 -P "${J:-$(nproc)}" bash -c '
	f=$1
	[ -f "$f" ] || exit 0
	llvm-strip --strip-debug -o "$K/$(basename "$f")" "$f" || exit 1
	"$O/scripts/sign-file" sha256 "$O/certs/signing_key.pem" "$O/certs/signing_key.x509" "$K/$(basename "$f")" || exit 1
' _

'''

KSU_BLOCK = r'''# ---- op13 fork: KernelSU 内置 ----
KSU_SRC=$ROOT/src/KernelSU-LKM/kernel
[ -f "$KSU_SRC/Kbuild" ] || { echo "KernelSU: $KSU_SRC missing (scripts/fetch.sh)"; exit 1; }
ln -sfn ../../KernelSU-LKM/kernel "$C/drivers/kernelsu"
[ -f "$C/drivers/kernelsu/Kbuild" ] || { echo "KernelSU: drivers/kernelsu link broken"; exit 1; }
grep -q 'kernelsu/' "$C/drivers/Makefile" || printf '\nobj-$(CONFIG_KSU) += kernelsu/\n' >> "$C/drivers/Makefile"
grep -q 'source "drivers/kernelsu/Kconfig"' "$C/drivers/Kconfig" \
	|| sed -i '/^endmenu/i source "drivers/kernelsu/Kconfig"' "$C/drivers/Kconfig"
[ "$(grep -c 'source "drivers/kernelsu/Kconfig"' "$C/drivers/Kconfig")" = 1 ] \
	|| { echo "KernelSU: Kconfig edit failed"; exit 1; }
git -C "$ROOT/src/KernelSU-LKM" checkout -q -- kernel/runtime/ksud_integration.c
python3 -I "$ROOT/opt/ksu_rc.py" "$ROOT/src/KernelSU-LKM"
echo "KernelSU: tiann $(git -C "$ROOT/src/KernelSU-LKM" rev-parse --short HEAD) built in as drivers/kernelsu"

'''

FGETPRIORITY_URL = "https://github.com/aerath-stuff/fgetpriority.git"
FGETPRIORITY_SHA = "a02e9b38495a9e6fddc6452e6ea7fc273e871c67"

FGETPRIORITY_BLOCK = r'''# ---- op13 fork: fgetpriority 内置 ----
FGP_URL=https://github.com/aerath-stuff/fgetpriority.git
FGP_SRC=$ROOT/src/fgetpriority/kernel
if [ ! -f "$FGP_SRC/Kconfig" ]; then
	if [ -d "$ROOT/src/fgetpriority/.git" ]; then
		git -C "$ROOT/src/fgetpriority" fetch -q --depth 1 --no-tags --negotiation-tip=HEAD origin master \
			|| git -C "$ROOT/src/fgetpriority" fetch -q --depth 1 --no-tags origin master
		git -C "$ROOT/src/fgetpriority" -c advice.detachedHead=false checkout -q FETCH_HEAD
	else
		mkdir -p "$ROOT/src"
		git clone -q --depth 1 --no-tags --branch master "$FGP_URL" "$ROOT/src/fgetpriority"
	fi
fi
[ -f "$FGP_SRC/Kconfig" ] || { echo "fgetpriority: $FGP_SRC missing (scripts/fetch.sh / fallback clone)"; exit 1; }
ln -sfn ../../fgetpriority/kernel "$C/drivers/fgetpriority"
[ -f "$C/drivers/fgetpriority/Kconfig" ] || { echo "fgetpriority: drivers/fgetpriority link broken"; exit 1; }
grep -q 'obj-$(CONFIG_FGETPRIORITY) += fgetpriority/' "$C/drivers/Makefile" \
	|| printf '\nobj-$(CONFIG_FGETPRIORITY) += fgetpriority/\n' >> "$C/drivers/Makefile"
if ! grep -q 'source "drivers/fgetpriority/Kconfig"' "$C/drivers/Kconfig"; then
	n=$(grep -n '^endmenu' "$C/drivers/Kconfig" | tail -1 | cut -d: -f1)
	[ -n "$n" ] || { echo "fgetpriority: drivers/Kconfig endmenu missing"; exit 1; }
	sed -i "${n}i source \"drivers/fgetpriority/Kconfig\"" "$C/drivers/Kconfig"
fi
[ "$(grep -c 'source "drivers/fgetpriority/Kconfig"' "$C/drivers/Kconfig")" = 1 ] || { echo "fgetpriority: Kconfig edit failed"; exit 1; }
echo "fgetpriority: $(git -C "$ROOT/src/fgetpriority" rev-parse --short HEAD) as drivers/fgetpriority"

'''

CONFIG_FORK = r'''# ---- op13 fork: opt/gki.conf 开关 ----
OP13_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
OP13_FORK_CONF=("$OP13_ROOT/opt/gki.conf")
if [ "${OP13_MEMCOMP:-0}" = 1 ]; then
	OP13_FORK_CONF+=("$OP13_ROOT/opt/memcomp/gki.conf")
else
	printf -- '-e BLK_DEV_RUST_ZRAM\n' > "$O/../rzram-gki.conf"; OP13_FORK_CONF+=("$O/../rzram-gki.conf")
fi
_OP13_FW=3072
[ "${OP13_PGO:-off}" = csgen ] && _OP13_FW=4096
case "${OP13_LTO:-thin}" in
thin) printf -- '-d LTO_NONE\n-d LTO_CLANG_FULL\n-e LTO_CLANG_THIN\n' > "$O/../lto-gki.conf"; OP13_FORK_CONF+=("$O/../lto-gki.conf") ;;
full) printf -- "-d LTO_NONE\n-d LTO_CLANG_THIN\n-e LTO_CLANG_FULL\n--set-val FRAME_WARN ${_OP13_FW}\n" > "$O/../lto-gki.conf"; OP13_FORK_CONF+=("$O/../lto-gki.conf") ;;
none) printf -- '-e LTO_NONE\n-d LTO_CLANG_THIN\n-d LTO_CLANG_FULL\n' > "$O/../lto-gki.conf"; OP13_FORK_CONF+=("$O/../lto-gki.conf") ;;
*) echo "config_gki: invalid OP13_LTO=${OP13_LTO}"; exit 1 ;;
esac
case "${OP13_PGO:-off}" in
gen|csgen) printf -- '-e PGO_CLANG\n-d AUTOFDO_CLANG\n' > "$O/../pgo-gki.conf"; OP13_FORK_CONF+=("$O/../pgo-gki.conf") ;;
use) printf -- '-d PGO_CLANG\n-d AUTOFDO_CLANG\n' > "$O/../pgo-gki.conf"; OP13_FORK_CONF+=("$O/../pgo-gki.conf") ;;
esac
OP13_FORK_SW=$(cat "${OP13_FORK_CONF[@]}" | grep -vE '^[[:space:]]*(#|$)' | tr '\n' ' ')
[ -n "$OP13_FORK_SW" ] && $C/scripts/config --file "$O/.config" $OP13_FORK_SW
'''

_PERF_FILTERS = (
    ('[ "${OP13_MEMCOMP:-0}" = 1 ]', "ZRAM_", "memcomp: perf/gki.conf without its zram switches"),
    ('[ "${OP13_PGO:-off}" != off ]', "AUTOFDO_CLANG([[:space:]]|$)", "PGO ($OP13_PGO): perf/gki.conf without AUTOFDO_CLANG"),
    ('[ "$OP13_DAMON_OFF" = 1 ]', "DAMON(_RECLAIM|_LRU_SORT)?([[:space:]]|$)", "DAMON off in opt/gki.conf: perf/gki.conf without its DAMON_* switches"),
    ('[ "$OP13_KFENCE_OFF" = 1 ]', "KFENCE_", "KFENCE off in opt/gki.conf: perf/gki.conf without its KFENCE_* switches"),
    ('[ "$OP13_STACKPROT_OFF" = 1 ]', "STACKPROTECTOR([[:space:]]|$)", "STACKPROTECTOR off in opt/gki.conf: perf/gki.conf without -e STACKPROTECTOR"),
    ('[ "$OP13_RUST_BINDER" = 1 ]', "ANDROID_BINDER_IPC_RUST([[:space:]]|$)", "Rust Binder on in opt/gki.conf: perf/gki.conf without -d ANDROID_BINDER_IPC_RUST"),
)
PERF_MEMCOMP = (
    "# ---- op13 fork: 过滤与 fork 互斥的 perf/gki.conf 开关 ----\n"
    "OP13_PERF_CONF=$ROOT/perf/gki.conf\nOP13_DAMON_OFF=0\nOP13_KFENCE_OFF=0\nOP13_STACKPROT_OFF=0\nOP13_RUST_BINDER=0\n"
    'grep -qx -- \'-d DAMON\' "$ROOT/opt/gki.conf" 2>/dev/null && OP13_DAMON_OFF=1\n'
    'grep -qx -- \'-d KFENCE\' "$ROOT/opt/gki.conf" 2>/dev/null && OP13_KFENCE_OFF=1\n'
    'grep -qx -- \'-d STACKPROTECTOR\' "$ROOT/opt/gki.conf" 2>/dev/null && OP13_STACKPROT_OFF=1\n'
    'grep -qx -- \'-e ANDROID_BINDER_IPC_RUST\' "$ROOT/opt/gki.conf" 2>/dev/null && OP13_RUST_BINDER=1\n'
    'if [ "${OP13_MEMCOMP:-0}" = 1 ] || [ "${OP13_PGO:-off}" != off ] || [ "$OP13_DAMON_OFF" = 1 ] || [ "$OP13_KFENCE_OFF" = 1 ] || [ "$OP13_STACKPROT_OFF" = 1 ] || [ "$OP13_RUST_BINDER" = 1 ]; then\n'
    "\tOP13_PERF_CONF=$O/../perf-gki.filtered.conf\n\tcp \"$ROOT/perf/gki.conf\" \"$OP13_PERF_CONF\"\n"
    + "".join(
        f'\tif {cond}; then\n'
        f'\t\tgrep -vE \'^[[:space:]]*-[-a-z]+[[:space:]]+{pat}\' "$OP13_PERF_CONF" > "$OP13_PERF_CONF.tmp"\n'
        f'\t\tmv "$OP13_PERF_CONF.tmp" "$OP13_PERF_CONF"\n'
        f'\t\techo "config_gki: {msg}"\n\tfi\n'
        for cond, pat, msg in _PERF_FILTERS
    ) + "fi\n"
)

CONFIG_FORK_CHECK = (
    "# ---- op13 fork: opt/gki.conf 关掉了 GENDWARFKSYMS（ThinLTO），上游的必开检查里去掉它（opt/apply.sh 注入）----\n"
    'grep -qx -- \'-d GENDWARFKSYMS\' "$OP13_ROOT/opt/gki.conf" && CHECK=$(echo " $CHECK " | sed -e \'s/ GENDWARFKSYMS / /\')\n'
)

THINLTO_BLOCK = r'''# ---- op13 fork: LTO 链接参数 ----
if [ "${OP13_LTO:-thin}" != none ]; then
	python3 -I "$ROOT/opt/thinlto.py" "$C"
fi
if [ "${OP13_MEMCOMP:-0}" = 1 ]; then
	for p in "$ROOT"/opt/memcomp/*.patch; do
		git -C "$C" apply "$p" || { echo "memcomp: $(basename "$p") does not apply"; exit 1; }
	done
	grep -q '^config MEMCOMP$' "$C/mm/Kconfig" || { echo "memcomp: mm/Kconfig has no MEMCOMP"; exit 1; }
	echo "memcomp: $(ls "$ROOT"/opt/memcomp/*.patch | wc -l) patches applied to src/common"
fi
if [ "${PERF:-1}" = 1 ] && ls "$ROOT"/opt/patches/*.patch >/dev/null 2>&1; then
	for p in "$ROOT"/opt/patches/*.patch; do
		git -C "$C" apply "$p" || { echo "patches: $(basename "$p") does not apply"; exit 1; }
	done
	echo "patches: $(ls "$ROOT"/opt/patches/*.patch | wc -l) patches applied to src/common"
fi
if [ "${OP13_PGO:-off}" = use ] || [ "${OP13_PGO:-off}" = csgen ]; then
	python3 -I "$ROOT/opt/pgo.py" "$C" || exit 1
fi
python3 -I "$ROOT/opt/common_fix.py" "$C"

'''

CONFIG_FORK_TAIL = r'''
# ---- op13 fork: opt/gki.conf 开关生效断言（opt/apply.sh 注入）----
while read -r _op _name _val; do
    [ -z "${_op:-}" ] && continue
    case "$_op" in
        -e) grep -q "^CONFIG_${_name}=y" "$O/.config" || { echo "config_gki: CONFIG_${_name} (opt/gki.conf) did not take"; exit 1; } ;;
        -m) grep -q "^CONFIG_${_name}=m" "$O/.config" || { echo "config_gki: CONFIG_${_name}=m (opt/gki.conf) did not take"; exit 1; } ;;
        -d) ! grep -qE "^CONFIG_${_name}=[ym]" "$O/.config" || { echo "config_gki: CONFIG_${_name} (opt/gki.conf) not disabled"; exit 1; } ;;
        --set-val) grep -q "^CONFIG_${_name}=${_val}$" "$O/.config" || { echo "config_gki: CONFIG_${_name}=${_val} (opt/gki.conf) did not take"; exit 1; } ;;
        --set-str) grep -q "^CONFIG_${_name}=\"${_val}\"$" "$O/.config" || { echo "config_gki: CONFIG_${_name}=\"${_val}\" (opt/gki.conf) did not take"; exit 1; } ;;
    esac
done < <(cat "${OP13_FORK_CONF[@]}" | grep -vE '^[[:space:]]*(#|$)')
echo "config_gki: ${OP13_FORK_CONF[*]##*/opt/}: $(cat "${OP13_FORK_CONF[@]}" | grep -cvE '^[[:space:]]*(#|$)') fork switches ok"
'''

VENDOR_BLOCK = (
    "# ---- Phase 0.5: 提前标记 opt/mods-drop.txt 死模块为已存在，避免白编（opt/apply.sh 注入）----\n"
    'OP13_VENDOR_DROP="__DROP__"\nfor d in $OP13_VENDOR_DROP; do\n'
    '    : > "$HAVE/$d.ko"\n    echo "build_vendor: opt 跳过死模块编译 $d.ko"\ndone\n\n'
)
SG_DROP_BLOCK = 'for d in $OP13_VENDOR_DROP; do\n\tsed -i "/^$d\\$/d" "$W/sg-held.txt"\ndone\n'

VENDOR_CACHE_HEAD = r'''# ---- op13: vendor-prep-cache ----
VPCACHE=/home/dev/k618/vendor-prep-cache
if [ "${OP13_NO_VENDOR_CACHE:-0}" = "1" ]; then
	echo "[opt] vendor-prep-cache 已禁用（OP13_NO_VENDOR_CACHE=1）"
else
	mkdir -p "$VPCACHE"
fi
vp_key() {
	local h="v3" r rev f
	for r in "$ROOT/src/mods8750" "$ROOT/src/mods8850" "$ROOT/src/touch-drivers" "$ROOT/src/msm8750" "$ROOT/src/soc"; do
		rev=$(git -C "$r" rev-parse HEAD 2>/dev/null) || return 1
		h="$h$rev"
	done
	for f in "$ROOT/scripts/build_vendor.sh" "$ROOT/scripts/bzl_eval.py" "$ROOT/scripts/vendor_fix618.py" \
		"$ROOT/scripts/par_fix618.py" "$ROOT/scripts/oplus_fix.py" "$ROOT/scripts/tp_fix.py" \
		"$ROOT/scripts/env.sh" "$REF/k618_fix618.py" "$REF/k618_tp_fix.py" \
		"$ROOT/device/op13/oplus-features.config" "$ROOT/out/soc-kconfig/.config" "$ROOT/opt/vendor_fix.py" \
		"$ROOT/scripts/vendor_fix.py"; do
		[ -f "$f" ] || continue
		h="$h$(sha256sum "$f" | cut -d' ' -f1)"
	done
	printf '%s' "$h$ROOT" | sha256sum | cut -c1-16
}
vp_restore() {
	local P=$1 name=$2 c="$VPCACHE/$2"
	[ "${OP13_NO_VENDOR_CACHE:-0}" = "1" ] && return 1
	[ -f "$c/.ready" ] || return 1
	rm -rf "$P"
	cp -al "$c" "$P" || return 1
	rm -f "$P/.ready"
	vp_unlink_kbuild "$P"
	echo "[opt] vendor-prep-cache HIT $name ($(du -sh "$c" 2>/dev/null | cut -f1))"
}
vp_unlink_kbuild() {
	find "$1/tree" -type f -name 'Kbuild' -links +1 -exec sh -c 'for kf; do cp -p "$kf" "$kf.op13tmp" && mv -f "$kf.op13tmp" "$kf"; done' _ {} +
}
vp_save() {
	local P=$1 name=$2 c="$VPCACHE/$2" old
	[ "${OP13_NO_VENDOR_CACHE:-0}" = "1" ] && return 0
	rm -rf "$c.tmp.$$"
	cp -al "$P" "$c.tmp.$$" || { rm -rf "$c.tmp.$$"; echo "[opt] vendor-prep-cache: 保存失败，忽略"; return 0; }
	touch "$c.tmp.$$/.ready"
	rm -rf "$c"
	mv "$c.tmp.$$" "$c"
	vp_unlink_kbuild "$P"
	for old in "$VPCACHE"/"${name%%-*}"-*; do
		if [ -d "$old" ] && [ "$old" != "$c" ]; then
			rm -rf "$old"
		fi
	done
	echo "[opt] vendor-prep-cache SAVE $name ($(du -sh "$c" | cut -f1))"
}
VK1=$(vp_key 2>/dev/null || true)
if [ -n "$VK1" ] && vp_restore "$P1" "op13-$VK1"; then
	:
else
	rm -rf "$P1"
'''

_VO, _VQ = "vendor/oplus/kernel/", "vendor/qcom/opensource/"
_OP13_FIX_CHECKS = "\n".join(
    f"{p}|{w}" for p, ws in (
        (_VQ + "dataipa/drivers/platform/msm/gsi/gsi.c", ("if (ch->props.err_cb)", "if (ev->props.err_cb)")),
        (_VQ + "display-drivers/oplus/SM8750/oplus_display_panel_cmd.c", ("op13: rate-limited",)),
        (_VQ + "display-drivers/msm/msm_drv.c", ("op13 M22: pin crtc_commit/crtc_event RT kthreads",)),
        (_VQ + "display-drivers/msm/sde/sde_crtc.c", ("op13 M22: zero-BPF-hop DPU frame-done clock",)),
        (_VQ + "display-drivers/msm/sde/sde_fence.c", ("op13 M22: hardware-fence retire/release zero-hop",)),
        (_VO + "mm/mm_osvelte/lowmem-dbg.c", ("op13 fork: 6.18 Rust ashmem private_data",)),
        (_VO + "mm/mm_osvelte/proc-memstat.c", ("op13 fork: 6.18 Rust ashmem private_data",)),
        (_VO + "cpu/cpufreq_bouncing/cpufreq_bouncing.c",
         tuple(f"chaos-gate: cpufreq_bouncing {k}" for k in ("header", "cb_update", "qos_work", "scx hook"))),
        (_VO + "cpu/sched/frame_boost/frame_group.c",
         tuple(f"chaos-gate: frame_group {k}" for k in ("policy_util", "def_update", "sf_update", "input_update", "ed_hook"))),
        (_VO + "cpu/sched/frame_boost/cfbt_boost.c", ("chaos-gate: cfbt notify_update_freq", "chaos-gate: cfbt select_task_rq")),
        (_VO + "cpu/sched/sched_assist/sa_balance.c", ("chaos-gate: sa_balance tick", "chaos-gate: sa_balance newidle")),
        (_VO + "cpu/sched/sched_assist/sa_fair.c",
         tuple(f"chaos-gate: sa_fair {k}" for k in ("replace_next", "check_preempt", "can_migrate"))),
        (_VO + "cpu/sched/sched_assist/sched_assist.c", ("chaos-sensor: sched_assist task hint", "chaos-sensor: sched_assist register")),
        (_VO + "cpu/sched/frame_boost/frame_group.c", ("chaos-sensor: frame_group hint", "chaos-sensor: frame_group register", "op13 M18: guard unlocked/remote rq")),
        (_VO + "synchronize/sched_assist_locking.c", (
            "chaos-gate: sched_assist_locking header",
            "chaos-gate: sched_assist_locking tick",
            "chaos-gate: sched_assist_locking time",
            "chaos-gate: sched_assist_locking scx dyn-unreg",
            "chaos-gate: sched_assist_locking scx init/exit",
        )),
        (_VO + "synchronize/futex.c", ("op13 M17: CONFIG_SCHEDSTATS=n", "op13 M17: skip sched_statistics sleep_start")),
        (_VQ + "wlan/qcacld-3.0/core/hdd/inc/wlan_hdd_main.h", ("wdev->wiphy fallback",)),
        (_VQ + "dataipa/drivers/platform/msm/gsi/gsi.c", ("error instead of BUG",)),
        (_VO + "charger/v2/charger_ic/oplus_hal_adsp.c", ("op13_fw_usb_type(resp_msg->value) : resp_msg->value;",)),
        (_VQ + "securemsm-kernel/smcinvoke/compat/smcinvoke.c", ('pr_debug("%s: invalid scenario\\n", __func__);',)),
    ) for w in ws
)

VENDOR_CACHE_TAIL = (
    '\tpython3 -I "$ROOT/opt/vendor_fix.py" --skip graphics-kernel --skip mm-drivers --skip synx-kernel "$P1/tree"\n'
    '\tif [ -n "$VK1" ]; then\n\t\tvp_save "$P1" "op13-$VK1"\n\tfi\nfi\nop13_fix_ok=1\n'
    "while IFS='|' read -r _rel _want; do\n"
    '\t[ -n "$_rel" ] || continue\n\t_f=$P1/tree/$_rel\n\tif [ ! -f "$_f" ]; then\n'
    '\t\techo "build_vendor: opt 修复检查：op13 树里没有 $_rel"; op13_fix_ok=; continue\n\tfi\n'
    '\tcase $_want in\n'
    '\t!*) ! grep -qF -- "${_want#!}" "$_f" || { echo "build_vendor: opt 修复未生效：$_rel 仍含 \'${_want#!}\'"; op13_fix_ok=; } ;;\n'
    '\t*) grep -qF -- "$_want" "$_f" || { echo "build_vendor: opt 修复未生效：$_rel 缺 \'$_want\'"; op13_fix_ok=; } ;;\n'
    "\tesac\ndone <<'OP13FIX'\n" + _OP13_FIX_CHECKS + "\nOP13FIX\n"
    '[ -n "$op13_fix_ok" ] || { echo "build_vendor: opt 修复检查失败（见上），中止"; exit 1; }\n'
    'echo "build_vendor: opt 修复检查通过（op13 树）"\n'
    'if ! grep -qx "qca_cld3_peach_v2" "$ROOT/opt/mods-drop.txt" 2>/dev/null; then\n'
    '\t: > "$HAVE/qca_cld3_peach_v2.ko"\n\tOP13_PEACH_SKIP=1\nfi\n__BUILD__\n'
    'if [ -n "${OP13_PEACH_SKIP:-}" ]; then\n\trm -f "$HAVE/qca_cld3_peach_v2.ko"\nfi'
)

VENDOR_CACHE_P2 = r'''VK2=$(vp_key 2>/dev/null || true)
if [ -n "$VK2" ] && vp_restore "$P2" "op15-$VK2"; then
	:
else
	rm -rf "$P2"
	prepare "$P2" "$ROOT/src/mods8850" 6.12
	python3 -I "$ROOT/scripts/vendor_fix.py" --only qcacld "$P2/tree"
	if [ -n "$VK2" ]; then
		vp_save "$P2" "op15-$VK2"
	fi
fi
'''

DROPPED_BLOCK = (
    "# ---- op13 fork: opt/mods-drop.txt 模块裁剪（opt/apply.sh 注入；并入上游的 DROP 列表）----\n"
    'OP13_MODS_DROP="__DROP__"\n_op13_saved=0\nfor d in $OP13_MODS_DROP; do\n'
    '    [ -e "$K/$d.ko" ] || continue\n    _op13_sz=$(stat -c %s "$K/$d.ko")\n'
    '    _op13_saved=$((_op13_saved + _op13_sz))\n    echo "build_bootimg: opt 裁剪 $d.ko ($_op13_sz B)"\ndone\n'
    'echo "build_bootimg: opt 裁剪合计 ${_op13_saved} B"\nDROP="$DROP $OP13_MODS_DROP"\n'
)

TS_ENV_BLOCK = r'''# op13 fork: freeze KBUILD_BUILD_TIMESTAMP
if [ -z "${KBUILD_BUILD_TIMESTAMP:-}" ]; then
	_OP13_TS_FILE="$O/../.build_timestamp"
	if [ -s "$_OP13_TS_FILE" ]; then
		KBUILD_BUILD_TIMESTAMP=$(cat "$_OP13_TS_FILE")
	else
		KBUILD_BUILD_TIMESTAMP=$(LC_ALL=C date -u)
		mkdir -p "$O/.."
		printf '%s\n' "$KBUILD_BUILD_TIMESTAMP" > "$_OP13_TS_FILE"
	fi
fi
export KBUILD_BUILD_TIMESTAMP
if [ -z "${OP13_SYM_ORDER:-}" ] && [ "${OP13_PGO:-off}" != "use" ] && [ -f "$ROOT/opt/pgo/hot_syms.order" ]; then
	export OP13_SYM_ORDER="$ROOT/opt/pgo/hot_syms.order"
fi'''

BUILD_GKI_TS_AFTER = r'''# op13 fork: refresh one KBUILD_BUILD_TIMESTAMP for this GKI build (opt/apply_inject.py)
if [ -n "$_OP13_TS_OVERRIDE" ]; then
	KBUILD_BUILD_TIMESTAMP=$_OP13_TS_OVERRIDE
else
	KBUILD_BUILD_TIMESTAMP=$(LC_ALL=C date -u)
fi
export KBUILD_BUILD_TIMESTAMP
mkdir -p "$O/.."
printf '%s\n' "$KBUILD_BUILD_TIMESTAMP" > "$O/../.build_timestamp"
'''

CONFIG_CMDLINE_FREEZE = r'''
# ---- op13 fork: final CMDLINE and RD_ZSTD frozen ----
_OP13_RAMOOPS="op13_ramoops=0x240000@0x880000000 ramoops.mem_address=0x880000000 ramoops.mem_size=0x240000 ramoops.console_size=0x40000 ramoops.pmsg_size=0x200000 ramoops.record_size=0 ramoops.ftrace_size=0 ramoops.mem_type=0 ramoops.ecc=0"
_OP13_RAMOOPS="$_OP13_RAMOOPS loglevel=7"
_OP13_RAMOOPS="$_OP13_RAMOOPS ramoops.console_pin=98304"
_OP13_CMDLINE_BASE="printk.devkmsg=on log_buf_len=16M sysctl.kernel.panic_on_oops=0 panic=5 android_arch_task_struct_size=1024 sched_proxy_exec=0 erofs.reserved_pages=64 restrict_cma_redirect=false sysctl.kernel.sched_util_clamp_min_rt_default=0 fw_devlink=on nohz_full=6-7 isolcpus=managed_irq,6-7 mitigations=off"
if [ "${OP13_PERF:-1}" = 1 ]; then _OP13_CMDLINE_BASE="$_OP13_CMDLINE_BASE kasan=off hardened_usercopy=off"; fi
if [ "${OP13_LOGGER:-0}" = 1 ]; then _OP13_CMDLINE_BASE="$_OP13_CMDLINE_BASE $_OP13_RAMOOPS"; fi
_OP13_CMDLINE_FULL="op13_modload_tolerate=1 driver_async_probe=synaptics_tcm_spi,synaptics_tcm_hbp oplus_bsp_synaptics_tcm2.async_probe=1 msm_drm.k618_bl_level=1433 $_OP13_CMDLINE_BASE"
if [ "${OP13_LOGGER:-0}" = 1 ]; then _OP13_CMDLINE_FULL="op13_deadline=60 op13_hold_reboot=1 $_OP13_CMDLINE_FULL panic=0"; fi
_OP13_CMDLINE_FULL=${CMDLINE:-$_OP13_CMDLINE_FULL}
_OP13_GKI_CMDLINE=$(sed -n 's/^CONFIG_CMDLINE="\(.*\)"$/\1/p' "$O/.config")
_OP13_CMDLINE_FINAL="$_OP13_GKI_CMDLINE $_OP13_CMDLINE_FULL"
$C/scripts/config --file "$O/.config" -e RD_ZSTD --set-str CMDLINE "$_OP13_CMDLINE_FINAL"
$M olddefconfig >> "$O/../gki-config.log" 2>&1
grep -qxF "CONFIG_CMDLINE=\"$_OP13_CMDLINE_FINAL\"" "$O/.config" \
    || { echo "config_gki: final CONFIG_CMDLINE did not take"; exit 1; }
grep -q '^CONFIG_RD_ZSTD=y' "$O/.config" \
    || { echo "config_gki: CONFIG_RD_ZSTD did not take"; exit 1; }
grep -q '^CONFIG_INITRAMFS_SOURCE=""$' "$O/.config" \
    || { echo "config_gki: CONFIG_INITRAMFS_SOURCE is not empty"; exit 1; }
echo "config_gki: final CMDLINE (OP13_LOGGER=${OP13_LOGGER:-0}) and RD_ZSTD frozen"
'''


def read(rel):
    with open(root / rel, "r", encoding="utf-8", newline="") as f:
        return f.read()


def write(rel, text):
    with open(root / rel, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)


def inject_once(rel, anchor, new, mark, err, msg):
    s = read(rel)
    if mark in s:
        return
    if s.count(anchor) != 1:
        raise SystemExit(err)
    write(rel, s.replace(anchor, new, 1))
    print(msg)


def mods_drop():
    files = [root / "opt/mods-drop.txt"]
    if os.environ.get("OP13_MEMCOMP", "0") == "1":
        files.append(root / "opt/memcomp/mods-drop.txt")
    if os.environ.get("OP13_PGO", "off") != "off":
        files.append(root / "opt/pgo/mods-drop.txt")
    return [ln.strip() for f in files for ln in f.read_text(encoding="utf-8").split("\n")
            if ln.strip() and not ln.strip().startswith("#")]


def patch_fetch_sh():
    anchor = ")\n\nfetch() {\n"
    block = (
        "\t# op13 fork: fgetpriority（aerath-stuff/fgetpriority，GPL-2.0）内置 drivers/fgetpriority；\n"
        "\t# opt/apply_inject.py 注入；opt/pins.conf 可跟 master，此处必须是 40 位 SHA 供 pins.py/check_pins 解析\n"
        f'\t"src/fgetpriority|{FGETPRIORITY_URL}|{FGETPRIORITY_SHA}"\n'
    )
    inject_once("scripts/fetch.sh", anchor, block + anchor, "# op13 fork: fgetpriority",
                "[opt] fetch.sh: INPUTS end anchor count != 1",
                "[opt] fetch.sh: 注入 src/fgetpriority（40 位 SHA / pins.py 可解析）")
    if read("scripts/fetch.sh").count("src/fgetpriority|") != 1:
        raise SystemExit("[opt] fetch.sh: fgetpriority input anchor count != 1")


def patch_env_sh():
    rel, s, changed = "scripts/env.sh", read("scripts/env.sh"), False
    old, prev = 'export KBUILD_BUILD_TIMESTAMP="Sat Nov 21 00:00:00 UTC 2026"', 'export KBUILD_BUILD_TIMESTAMP="$(LC_ALL=C date -u)"'
    if "op13 fork: freeze KBUILD_BUILD_TIMESTAMP" not in s:
        if old not in s and prev not in s:
            raise SystemExit("[opt] env.sh: 未找到 KBUILD_BUILD_TIMESTAMP")
        s, changed = s.replace(old if old in s else prev, TS_ENV_BLOCK, 1), True
        print("[opt] env.sh: KBUILD_BUILD_TIMESTAMP -> per-build frozen timestamp")
    old_id = "export KBUILD_BUILD_HOST=build-host KBUILD_BUILD_USER=build-user KBUILD_BUILD_VERSION=1"
    new_id = 'export KBUILD_BUILD_HOST="ubuntu-build" KBUILD_BUILD_USER="OnePlus" KBUILD_BUILD_VERSION=1'
    if old_id in s:
        s, changed = s.replace(old_id, new_id, 1), True
        print("[opt] env.sh: KBUILD_BUILD_HOST/USER -> ubuntu-build/OnePlus")
    elif new_id not in s:
        raise SystemExit("[opt] env.sh: 未找到 KBUILD_BUILD_HOST/USER 行")
    afdo = 'if [ "${OP13_PERF:-1}" = 1 ]; then AFDO=(CLANG_AUTOFDO_PROFILE="$ROOT/perf/kernel.afdo"); fi'
    if "op13 fork: 插桩 PGO" not in s:
        if afdo not in s:
            raise SystemExit("[opt] env.sh: 未找到 AFDO 行")
        pgo = ('# op13 fork: 插桩 PGO（workflow 的 pgo 输入）：gen/use 都不用 AutoFDO 的 kernel.afdo\n'
               'if [ "${OP13_PGO:-off}" != off ]; then AFDO=(); fi\n')
        s, changed = s.replace(afdo, afdo + "\n" + pgo, 1), True
        print("[opt] env.sh: PGO 模式清空 AutoFDO 的 AFDO")
    if changed:
        write(rel, s)


def patch_config_gki():
    rel, s = "tools/config_gki.sh", read("tools/config_gki.sh")
    old_kn, new_kn = "KNAME=-palaziks.ShiftPorts", 'KNAME="-${KERNEL_SUFFIX:-oneplus13-4k-aosp17}"'
    if old_kn in s:
        s = s.replace(old_kn, new_kn, 1)
        print("[opt] config_gki.sh: KNAME 动态化（kernel_suffix）")
    elif new_kn not in s:
        raise SystemExit("[opt] config_gki.sh: 未找到 KNAME 行")
    if "op13 fork: opt/gki.conf 开关" not in s:
        a = '$M olddefconfig >> "$O/../gki-config.log" 2>&1\n'
        if s.count(a) != 1:
            raise SystemExit("[opt] config_gki.sh: olddefconfig 锚点 count != 1")
        s = s.replace(a, CONFIG_FORK + a, 1).rstrip("\n") + "\n" + CONFIG_FORK_TAIL
        print("[opt] config_gki.sh: 注入 opt/gki.conf 开关与断言")
    if "OP13_PERF_CONF" not in s:
        a = "PERF=${OP13_PERF:-1}\n"
        if s.count(a) != 1 or s.count('"$ROOT/perf/gki.conf"') < 2:
            raise SystemExit("[opt] config_gki.sh: perf/gki.conf 锚点不符")
        s = s.replace('"$ROOT/perf/gki.conf"', '"$OP13_PERF_CONF"').replace(a, PERF_MEMCOMP + a, 1)
        print("[opt] config_gki.sh: memcomp 时 perf/gki.conf 去掉 zram 开关")
    if "opt/gki.conf 关掉了 GENDWARFKSYMS" not in s:
        a = "for c in $CHECK; do\n"
        if s.count(a) != 1:
            raise SystemExit("[opt] config_gki.sh: CHECK 循环锚点 count != 1")
        s = s.replace(a, CONFIG_FORK_CHECK + a, 1)
        print("[opt] config_gki.sh: 必开检查随 opt/gki.conf 去掉 GENDWARFKSYMS（ThinLTO）")
    if "op13 fork: final CMDLINE and RD_ZSTD frozen" not in s:
        s = s.rstrip("\n") + "\n" + CONFIG_CMDLINE_FREEZE
        print("[opt] config_gki.sh: 提前冻结最终 CONFIG_CMDLINE 与 CONFIG_RD_ZSTD")
    write(rel, s)


def patch_build_gki():
    rel, s = "scripts/build_gki.sh", read("scripts/build_gki.sh")
    if "op13 fork: refresh one KBUILD_BUILD_TIMESTAMP" not in s:
        a = '. "$(dirname "$0")/env.sh"\n'
        if s.count(a) != 1:
            raise SystemExit("[opt] build_gki.sh: env.sh source anchor count != 1")
        s = s.replace(a, '_OP13_TS_OVERRIDE=${KBUILD_BUILD_TIMESTAMP:-}\n' + a + BUILD_GKI_TS_AFTER, 1)
        print("[opt] build_gki.sh: 每次 GKI 构建刷新 out/.build_timestamp")
    if "_OP13_WANT_SFX" not in s:
        lines = s.split("\n")
        i = next((k for k, ln in enumerate(lines) if "ShiftPorts$" in ln and "grep -qE" in ln), None)
        if i is None:
            raise SystemExit("[opt] build_gki.sh: 未找到 kernel release 断言")
        if "build_gki: kernel release is" not in lines[i + 1]:
            raise SystemExit("[opt] build_gki.sh: 未找到 kernel release 断言续行")
        lines[i:i + 2] = [
            '_OP13_KREL=$(cat "$O/include/config/kernel.release")',
            '_OP13_WANT_SFX="${KERNEL_SUFFIX:-oneplus13-4k-aosp17}"',
            'case "$_OP13_KREL" in',
            '\t6.18.*-"$_OP13_WANT_SFX") ;;',
            '\t*) echo "build_gki: kernel release is $_OP13_KREL (want 6.18.*-$_OP13_WANT_SFX)"; exit 1 ;;',
            "esac",
        ]
        s = "\n".join(lines)
        print("[opt] build_gki.sh: kernel release 校验改为 kernel_suffix 动态匹配")
    write(rel, s)


def patch_prep_common():
    rel, s = "tools/prep_common.sh", read("tools/prep_common.sh")
    anchor = "# built-in initramfs (our module layer) unpacked after the bootloader's ramdisks, so it wins"
    if s.count(anchor) != 1:
        raise SystemExit("[opt] prep_common.sh: built-in initramfs 注释锚点 count != 1")
    ins = ""
    if "op13 fork: LTO 链接参数" not in s:
        if s.find('tools/perf_tune.py" "$C"') > s.find(anchor):
            raise SystemExit("[opt] prep_common.sh: perf_tune.py 调用不在 built-in initramfs 锚点之前")
        ins += THINLTO_BLOCK
        print("[opt] prep_common.sh: 注入 LTO 链接参数（opt/thinlto.py）")
    for mark, blk, msg in (
        ("op13 fork: KernelSU 内置", KSU_BLOCK, "[opt] prep_common.sh: 注入内置 KernelSU（src/KernelSU-LKM）"),
        ("op13 fork: fgetpriority 内置", FGETPRIORITY_BLOCK, "[opt] prep_common.sh: 注入内置 fgetpriority（drivers/fgetpriority + gki_only 自动拉源码）"),
    ):
        if mark not in s:
            ins += blk
            print(msg)
    if ins:
        write(rel, s.replace(anchor, ins + anchor, 1))


def patch_build_vendor():
    rel, s, drop = "scripts/build_vendor.sh", read("scripts/build_vendor.sh"), mods_drop()
    if "opt 跳过死模块编译" not in s and drop:
        a = 'SYMS="$S/Module.symvers'
        if a not in s:
            raise SystemExit("[opt] build_vendor.sh: 未找到 SYMS 锚点")
        drop_v = [d for d in drop if d != "oplus_lock_torture"]
        s = s.replace(a, VENDOR_BLOCK.replace("__DROP__", " ".join(drop_v)) + a, 1)
        print("[opt] build_vendor.sh: 注入死模块提前跳过 " + " ".join(drop_v))
        held = "# the scheduler group's members held out of pass 2 and still not built\n"
        if s.count(held) != 1:
            raise SystemExit("[opt] build_vendor.sh: 调度组 held 检查锚点 count != 1")
        s = s.replace(held, SG_DROP_BLOCK + held, 1)
    walt_def = '\t\tcase $dir in vendor/oplus/kernel/cpu/*) defs="$defs -DCONFIG_SCHED_WALT_MODULE=1" ;; esac\n'
    walt_def_new = (
        '\t\t# op13 M17: 去 WALT 构建时让 sched_assist/frame_boost 走原生 6.18 PELT 路径（opt/apply_inject.py）\n'
        '\t\tif ! grep -qx "sched-walt" "$ROOT/opt/mods-drop.txt" 2>/dev/null; then\n'
        '\t\t\tcase $dir in vendor/oplus/kernel/cpu/*) defs="$defs -DCONFIG_SCHED_WALT_MODULE=1" ;; esac\n'
        '\t\tfi\n'
    )
    if "op13 M17: 去 WALT 构建" not in s:
        if s.count(walt_def) != 1:
            raise SystemExit("[opt] build_vendor.sh: CONFIG_SCHED_WALT_MODULE 锚点 count != 1")
        s = s.replace(walt_def, walt_def_new, 1)
        print("[opt] build_vendor.sh: 注入去 WALT PELT 门控（sched_assist/frame_boost）")
    if "op13: vendor-prep-cache" not in s:
        a1 = "P1=$W/op13\n"
        if s.count(a1) != 1:
            raise SystemExit("[opt] build_vendor.sh: 未找到 P1 锚点")
        s = s.replace(a1, a1 + VENDOR_CACHE_HEAD, 1)
        pat_p1 = r'^build "\$P1" (?:.*\\\n)*.*$'
        ms = list(re.finditer(pat_p1, s, re.M))
        if len(ms) != 1:
            raise SystemExit("[opt] build_vendor.sh: build P1 命令匹配数 != 1")
        m, blk_p1 = ms[0], ms[0].group(0)
        if "msm8750" not in blk_p1 or blk_p1.rstrip().endswith("\\"):
            raise SystemExit("[opt] build_vendor.sh: build P1 命令解析异常")
        s = s[:m.start()] + VENDOR_CACHE_TAIL.replace("__BUILD__", blk_p1) + s[m.end():]
        m2 = re.search(
            r'^[ \t]*P2=\$W/op15\n([ \t]*prepare "\$P2" "\$ROOT/src/mods8850" 6\.12\n'
            r'[ \t]*# Wi-Fi comes from this tree[^\n]*\n[ \t]*python3 -I "\$ROOT/scripts/vendor_fix\.py" --only qcacld "\$P2/tree"\n)',
            s, re.M)
        if not m2:
            raise SystemExit("[opt] build_vendor.sh: 未找到 P2 prepare 锚点")
        s = s[:m2.start()] + m2.group(0).split("prepare")[0] + VENDOR_CACHE_P2 + s[m2.end():]
        print("[opt] build_vendor.sh: 注入 vendor-prep-cache（op13/op15 预处理缓存 + pass1 peach 跳过）")
    write(rel, s)


def patch_build_bootimg():
    rel, s = "scripts/build_bootimg.sh", read("scripts/build_bootimg.sh")
    if "mitigations=off" not in s:
        a = 'BASE="printk.devkmsg=on log_buf_len=16M sysctl.kernel.panic_on_oops=0 panic=5 initcall_blacklist=qcom_geni_serial_init android_arch_task_struct_size=1024 sched_proxy_exec=0 erofs.reserved_pages=64 restrict_cma_redirect=false sysctl.kernel.sched_util_clamp_min_rt_default=0"\n'
        a_no_bl = 'BASE="printk.devkmsg=on log_buf_len=16M sysctl.kernel.panic_on_oops=0 panic=5 android_arch_task_struct_size=1024 sched_proxy_exec=0 erofs.reserved_pages=64 restrict_cma_redirect=false sysctl.kernel.sched_util_clamp_min_rt_default=0"\n'
        old_fw = 'BASE="$BASE fw_devlink=on"\n'
        old_m17 = 'BASE="$BASE fw_devlink=on nohz_full=6-7"\n'
        old_m18 = 'BASE="$BASE fw_devlink=on nohz_full=6-7 isolcpus=managed_irq,6-7"\n'
        new_fw = 'BASE="$BASE fw_devlink=on nohz_full=6-7 isolcpus=managed_irq,6-7 mitigations=off"\n'
        if a in s:
            s = s.replace(a, a_no_bl, 1)
        if old_m18 in s:
            s = s.replace(old_m18, new_fw, 1)
        elif old_m17 in s:
            s = s.replace(old_m17, new_fw, 1)
        elif old_fw in s:
            s = s.replace(old_fw, new_fw, 1)
        elif s.count(a_no_bl) == 1:
            s = s.replace(a_no_bl, a_no_bl + new_fw, 1)
        else:
            raise SystemExit("[opt] build_bootimg.sh: BASE cmdline anchor count != 1")
        print("[opt] build_bootimg.sh: 去除 geni_serial 黑名单 + 注入 fw_devlink=on nohz_full=6-7 isolcpus=managed_irq,6-7 mitigations=off")
    drop = mods_drop()
    if "OP13_MODS_DROP" not in s and drop:
        a = 'for d in $DROP; do rm -f "$K/$d.ko"; done\n'
        if s.count(a) != 1:
            raise SystemExit("[opt] build_bootimg.sh: DROP 循环锚点 count != 1")
        s = s.replace(a, DROPPED_BLOCK.replace("__DROP__", " ".join(drop)) + a, 1)
        print("[opt] build_bootimg.sh: 注入模块裁剪 " + " ".join(drop))
    if 'relink "$B/initramfs.cpio" "$B/boot.img"' in s:
        s = s.replace('relink "$B/initramfs.cpio" "$B/boot.img"', "# [opt] skipped unused boot.img relink", 1)
        print("[opt] build_bootimg.sh: 跳过 boot.img 的二次 relink")
    avb_pfx, avb_skipped = "# [opt] skipped: AK3-only pipeline (opt/pack_ak3.sh): ", 0
    for line in (
        'avb_get avbtool.py e5a664a38db623da00f080219bc0ee60a640a9dc4a872803616fae4938ac749b "$AVB/avbtool.py"',
        'avb_get test/data/testkey_rsa4096.pem 6a224754880a57ab9cbd308267cd157d94cf05a1c8cb851aec4090e045d24121 "$AVB/testkey_rsa4096.pem"',
        'avb_footer "$B/boot-full.img"',
        'avb_footer "$B/boot.img"',
    ):
        if s.count("\n" + avb_pfx + line) == 1 and s.count("\n" + line) == 0:
            continue
        if s.count("\n" + line) != 1:
            raise SystemExit(f"[opt] build_bootimg.sh: AVB 行锚点 count != 1: {line.split()[0]} {line.split()[1]}")
        s, avb_skipped = s.replace("\n" + line, "\n" + avb_pfx + line, 1), avb_skipped + 1
    for ln in s.split("\n"):
        if ln.startswith(("avb_get ", "avb_footer ")):
            raise SystemExit(f"[opt] build_bootimg.sh: 仍有未注释的 AVB 调用: {ln}")
    if avb_skipped:
        print(f"[opt] build_bootimg.sh: 跳过上游的 AVB 调用 {avb_skipped} 行（avb_get ×2、avb_footer ×2；仅走 AK3 线路）")
    old_rpt = ('ls -la "$B/boot.img" | awk \'{print "build_bootimg: boot.img", $5, "bytes"}\'\n'
               'sha256sum "$B/boot.img" | cut -c1-16\n')
    if old_rpt in s:
        s = s.replace(old_rpt, old_rpt.replace("boot.img", "boot-full.img"), 1)
        print("[opt] build_bootimg.sh: 末尾报告改为 boot-full.img")
    if "op13: parallel strip+sign" not in s:
        i0 = s.find('for f in $(find "$S" -name ')
        i1 = s.find("\ndone\n", i0)
        if i0 < 0 or i1 < 0:
            raise SystemExit("[opt] build_bootimg.sh: 未找到 strip 循环")
        s = s[:i0] + PARALLEL_STRIP_BLOCK + s[s.find("\n", i1 + 1) + 1:]
        print("[opt] build_bootimg.sh: strip+sign 改为并发（xargs -P）")
    write(rel, s)


def patch_perf_tune():
    old = (
        '        r = subprocess.run(git + ["--check", pp], capture_output=True, text=True)\n'
        '        if r.returncode:\n'
        '            sys.exit(f"perf_tune: {p} does not apply:\\n{r.stderr[-1500:]}")\n'
        '        subprocess.run(git + [pp], check=True)\n'
    )
    inject_once("tools/perf_tune.py", old,
                '        r = subprocess.run(git + ["--check", pp], capture_output=True, text=True)\n'
                '        if r.returncode:\n'
                '            # op13 fork: -C1 fallback for minor LTS trailing-context drift (opt/apply_inject.py)\n'
                '            r1 = subprocess.run(git + ["-C1", "--check", pp], capture_output=True, text=True)\n'
                '            if r1.returncode == 0:\n'
                '                subprocess.run(git + ["-C1", pp], check=True)\n'
                '                changed.append(p)\n                continue\n'
                '            sys.exit(f"perf_tune: {p} does not apply:\\n{r.stderr[-1500:]}")\n'
                '        subprocess.run(git + [pp], check=True)\n',
                "op13 fork: -C1 fallback", "[opt] perf_tune.py: patches() anchor count != 1",
                "[opt] perf_tune.py: 注入补丁 -C1 上下文回退（适配 6.18.68）")


def patch_build_tp():
    a = 'python3 -I "$ROOT/scripts/tp_op13_fix.py" "$TP"\n'
    inject_once("scripts/build_tp.sh", a, a +
                'python3 -I "$ROOT/opt/vendor_fix.py" --only graphics-kernel "$TP"\n'
                'python3 -I "$ROOT/opt/vendor_fix.py" --if-present --only smcinvoke "$TP"\n',
                "--only graphics-kernel", "[opt] build_tp.sh: tp_op13_fix.py anchor count != 1",
                "[opt] build_tp.sh: 注入 KGSL Zero-TZ/M16 GPU UV + smcinvoke 日志降噪")
    sm = 'python3 -I "$ROOT/opt/vendor_fix.py" --if-present --only smcinvoke "$TP"\n'
    inject_once("scripts/build_tp.sh", sm, sm +
                'python3 -I "$ROOT/opt/vendor_fix.py" --only mm-drivers "$TP"\n'
                'python3 -I "$ROOT/opt/vendor_fix.py" --only synx-kernel "$TP"\n',
                "--only mm-drivers", "[opt] build_tp.sh: smcinvoke vendor_fix anchor count != 1",
                "[opt] build_tp.sh: 注入 M32 hw_fence <-> synx 硬件围栏桥接")
    old_repos = (
        '\t"synx|synx-kernel|SYNX_ROOT=%D|"\n'
        '\t"sync_fence|mm-drivers/sync_fence|SYNC_FENCE_ROOT=%P/|"\n'
        '\t"msm_ext_display|mm-drivers/msm_ext_display|MSM_EXT_DISPLAY_ROOT=%P/|"\n'
        '\t"hw_fence|mm-drivers/hw_fence|MSM_HW_FENCE_ROOT=%P/|%T/synx-kernel/msm/synx %T/synx-kernel/include %T/synx-kernel/include/uapi %T/synx-kernel/include/uapi/synx/media"\n'
    )
    new_repos = (
        '\t# op13 M32: build hw_fence before synx so synx links synx_hwfence_* ops (opt/apply_inject.py)\n'
        '\t"hw_fence|mm-drivers/hw_fence|MSM_HW_FENCE_ROOT=%P/|%T/synx-kernel/msm/synx %T/synx-kernel/include %T/synx-kernel/include/uapi %T/synx-kernel/include/uapi/synx/media"\n'
        '\t"synx|synx-kernel|SYNX_ROOT=%D|"\n'
        '\t"sync_fence|mm-drivers/sync_fence|SYNC_FENCE_ROOT=%P/|"\n'
        '\t"msm_ext_display|mm-drivers/msm_ext_display|MSM_EXT_DISPLAY_ROOT=%P/|"\n'
    )
    inject_once("scripts/build_tp.sh", old_repos, new_repos,
                "op13 M32: build hw_fence before synx",
                "[opt] build_tp.sh: REPOS synx/hw_fence order anchor count != 1",
                "[opt] build_tp.sh: 调整 hw_fence 在 synx 之前构建以传递 synx_hwfence_* 符号")


def patch_build_soc():
    a, add = 'python3 -I "$ROOT/scripts/soc_fix.py" "$S" "$C"\n', 'python3 -I "$ROOT/opt/soc_fix.py" "$S"\n'
    inject_once("scripts/build_soc.sh", a, a + add, add,
                "[opt] build_soc.sh: soc_fix.py anchor count != 1",
                "[opt] build_soc.sh: 注入 opt/soc_fix.py（qcom-dcvs × chaos 主动提频）")


def patch_build_walt():
    inject_once(
        "scripts/build_walt.sh",
        ': > "$ROOT/out/waltmods.list"\n',
        ': > "$ROOT/out/waltmods.list"\n'
        '# op13 M17: sched-walt 在 opt/mods-drop.txt 中时直接跳过 WALT 模块构建（opt/apply_inject.py）\n'
        'if grep -qx "sched-walt" "$ROOT/opt/mods-drop.txt" 2>/dev/null; then\n'
        '\techo "build_walt: skipped (sched-walt in opt/mods-drop.txt)"\n'
        '\texit 0\n'
        'fi\n',
        "op13 M17: sched-walt 在 opt/mods-drop.txt",
        "[opt] build_walt.sh: waltmods.list anchor count != 1",
        "[opt] build_walt.sh: 注入 M17 去 WALT 短路跳过",
    )
    for a, add, err, msg in (
        ('python3 -I "$ROOT/scripts/walt_fix.py" "$W/walt"\n',
         'python3 -I "$ROOT/opt/walt_chaos_gate.py" "$W/walt"\n',
         "[opt] build_walt.sh: walt_fix.py anchor count != 1",
         "[opt] build_walt.sh: 注入 opt/walt_chaos_gate.py（sched-walt 原生门控）"),
        ('python3 -I "$ROOT/scripts/vendor_fix618.py" "$P"\n',
         'python3 -I "$ROOT/opt/walt_chaos_gate.py" --penalty "$P"\n',
         "[opt] build_walt.sh: penalty vendor_fix618.py anchor count != 1",
         "[opt] build_walt.sh: 注入 opt/walt_chaos_gate.py --penalty（sched-penalty 原生门控）"),
    ):
        inject_once("scripts/build_walt.sh", a, a + add, add, err, msg)


if __name__ == "__main__":
    patch_fetch_sh()
    if FETCH_ONLY:
        sys.exit(0)
    patch_env_sh()
    patch_config_gki()
    patch_build_gki()
    patch_prep_common()
    patch_perf_tune()
    patch_build_tp()
    patch_build_soc()
    patch_build_vendor()
    patch_build_walt()
    patch_build_bootimg()
    subprocess.run([sys.executable, "-I", str(root / "opt/fast_relink.py"), str(root)], check=True)
    print("[opt] apply_inject 完成")
