#!/bin/bash
# config_gki.sh <kernel src> <out dir> [make args...]: gki_defconfig plus what the OP13 port needs.
set -e
C=$(cd "$1" && pwd); O=$2; shift 2
mkdir -p "$O"; O=$(cd "$O" && pwd)
M="make -C $C O=$O ARCH=arm64 LLVM=1 LLVM_IAS=1 $*"
$M gki_defconfig > "$O/../gki-config.log" 2>&1
# kernel-own modules the stock second stage loads that gki_defconfig lacks (as the reference;
# STM_PROTO_BASIC left out: it needs STM, which is a vendor module here)
# the kernel's name: 6.18.<n>$KNAME (no "-4k", no git hash: scripts/env.sh passes LOCALVERSION= so
# setlocalversion appends nothing)
KNAME=-palaziks.ShiftPorts
GKI_MODS="MTD MTD_BLKDEVS MTD_BLOCK MTD_OOPS MTD_BLOCK2MTD MTD_OF_PARTS QCOM_PMIC_GLINK
	  UCSI_PMIC_GLINK USB_EHSET_TEST_FIXTURE IR_SPI IIO_BUFFER_CB
	  TLS PTP_1588_CLOCK_KVM DRM_LONTIUM_LT9611UXC COMMON_CLK_SCMI"
# (clk-scmi: the kernel's own, stock loads it from vendor_dlkm and coresight's atclk is an SCMI
# clock -- the SoC repo's copy does not build for 6.18, without it coresight defers for ever, test-40)
# (atmel_mxt_ts and goodix_ts: the phone's are Qualcomm's touch-drivers techpack ones, build_vendor.sh)
# and the ones only a selector reaches: snd-soc-hdmi-codec (the LT9611UXC bridge above) -- y or m.
# Not usb_f_rndis: with the gadget configfs built in it can only be built in too, and Qualcomm's
# usb_f_gsi (USB, adb) exports the same rndis_* functions -- modpost refused it and with it the whole
# SoC build (run 45217710500). usb_f_gsi's RNDIS is the one this phone uses.
GKI_SELECTED="SND_SOC_HDMI_CODEC"
args=""
for c in $GKI_MODS; do args="$args -m $c"; done
# STATIC_USERMODEHELPER off: the reference's batch module loader is a usermode helper.
# MEMCG_V1: ColorOS mounts the v1 memory cgroup (test-45: "cgroup: Unknown subsys name 'memory'"),
# as the stock 6.6 kernel offers it; 6.18 has it behind its own option, off in gki_defconfig.
# Debug info and BTF as gki_defconfig and the stock kernel have them (DWARF5, zstd-compressed,
# DEBUG_INFO_BTF): BPF programs and tools read the kernel's types from /sys/kernel/btf/vmlinux.
# Symbol CRCs from DWARF (gendwarfksyms), as gki_defconfig has them: Rust needs it with MODVERSIONS
# (init/Kconfig), and with Rust go ashmem -- Android's, in Rust since 6.12 -- and the Rust binder
# module; genksyms here had turned all three off (olddefconfig, silently). SHA-256 module
# signatures: hosts with a strict crypto policy (RHEL 9) refuse to make SHA-1 ones.
# KernelSU is not built in (scripts/build_ksu_lkm.sh builds the official one as a module).
# NoMount built in (tools/prep_common.sh), and tmpfs with extended attributes and ACLs: KernelSU's
# meta modules build their overlays on tmpfs (both off in gki_defconfig and on the stock kernel).
# CMDLINE_EXTEND: gki_defconfig's own command line (kvm-arm.mode=protected, bootconfig, ...) stays,
# with the boot image's and the bootloader's after it; otherwise the bootloader's replaced it, and a
# flashed image lost it (JlANBA/op13_kernel_6.18, 5bfd0de).
# HWMON and CORESIGHT off, PID_IN_CONTEXTIDR on, as 6.18.32's gki_defconfig had them and the
# stock 6.6 kernel does: the hardware-monitoring core and Qualcomm's CoreSight drivers are SoC
# modules here (hwmon.ko, coresight*.ko: the phone's vendor_dlkm list loads them, scripts/soc_fix.py
# builds hwmon.c). android17-6.18-lts' gki_defconfig builds HWMON in and the kernel's CoreSight as
# modules: duplicate exports for the SoC's hwmon and two coresight.ko.
# Netfilter features GKI leaves out (walunt236/op13_kernel_6.18, 03d5bc4), built in; none acts until a
# rule uses it: TTL / hop-limit rewriting (carriers that tell tethered traffic by its TTL), "-m
# addrtype" (transparent proxies, firewall scripts), IPv6 NAT and MASQUERADE (IPv6 tethering and
# forwarding; IPv4's is in GKI), ipset with "-m set" (one set instead of thousands of rules)
NF_SW="IP_NF_TARGET_TTL IP6_NF_TARGET_HL NETFILTER_XT_MATCH_ADDRTYPE IP6_NF_NAT IP6_NF_TARGET_MASQUERADE IP_SET IP_SET_HASH_IP IP_SET_HASH_NET IP_SET_HASH_IPPORT IP_SET_HASH_NETPORT IP_SET_LIST_SET NETFILTER_XT_SET"
$C/scripts/config --file "$O/.config" $args -d STATIC_USERMODEHELPER \
	-e DEBUG_INFO_BTF -e MODULE_ALLOW_BTF_MISMATCH -e MEMCG_V1 \
	-e RUST -e GENDWARFKSYMS -d MODULE_SIG_SHA1 -e MODULE_SIG_SHA256 --set-val LOG_BUF_SHIFT 18 \
	-d HWMON -d CORESIGHT -e PID_IN_CONTEXTIDR -e CMDLINE_EXTEND -e NOMOUNT -e TMPFS_XATTR -e TMPFS_POSIX_ACL \
	$(printf -- '-e %s ' $NF_SW) \
	--set-str LOCALVERSION "$KNAME" -d LOCALVERSION_AUTO
# The performance tuning's configuration (perf/gki.conf, OP13_PERF=1, the default): module BTF off
# among it, so MODULE_ALLOW_BTF_MISMATCH is not checked then
ROOT=$(cd "$(dirname "$0")/.." && pwd)
PERF=${OP13_PERF:-1}
PERF_SW=
[ "$PERF" = 1 ] && PERF_SW=$(grep -vE '^[[:space:]]*(#|$)' "$ROOT/perf/gki.conf" | tr '\n' ' ')
[ -n "$PERF_SW" ] && $C/scripts/config --file "$O/.config" $PERF_SW
$M olddefconfig >> "$O/../gki-config.log" 2>&1
CHECK="MEMCG_V1 RUST ASHMEM GENDWARFKSYMS DEBUG_INFO_DWARF5 DEBUG_INFO_BTF MODULE_ALLOW_BTF_MISMATCH MODULE_SIG_SHA256 CMDLINE_EXTEND NOMOUNT TMPFS_XATTR TMPFS_POSIX_ACL $NF_SW"
[ "$PERF" = 1 ] && CHECK=$(echo " $CHECK " | sed -e 's/ MODULE_ALLOW_BTF_MISMATCH / /')
for c in $CHECK; do
	grep -q "^CONFIG_$c=y" "$O/.config" || { echo "config_gki: CONFIG_$c did not take"; exit 1; }
done
if [ "$PERF" = 1 ]; then
	# every switch that did not take, then stop
	bad=$(grep -vE '^[[:space:]]*(#|$)' "$ROOT/perf/gki.conf" | while read -r op name val; do
		case "$op" in
		-e) grep -q "^CONFIG_$name=y" "$O/.config" ;;
		-d) ! grep -qE "^CONFIG_$name=[ym]" "$O/.config" ;;
		--set-val) grep -qx "CONFIG_$name=$val" "$O/.config" ;;
		--set-str) grep -qx "CONFIG_$name=\"$val\"" "$O/.config" ;;
		esac || echo "$op $name $val ($(grep -E "^(# )?CONFIG_$name[= ]" "$O/.config" || echo "not in .config"))"
	done)
	[ -z "$bad" ] || { echo "config_gki: perf/gki.conf: did not take:"; echo "$bad"; exit 1; }
fi
grep -q '^CONFIG_CMDLINE=".*kvm-arm.mode=protected.*bootconfig' "$O/.config" \
	|| { echo "config_gki: gki_defconfig's command line is gone: $(grep '^CONFIG_CMDLINE=' "$O/.config")"; exit 1; }
for c in $GKI_MODS; do
	grep -q "^CONFIG_$c=m" "$O/.config" || { echo "config_gki: CONFIG_$c did not take"; exit 1; }
done
for c in $GKI_SELECTED; do
	grep -qE "^CONFIG_$c=[ym]" "$O/.config" || { echo "config_gki: CONFIG_$c did not take"; exit 1; }
done
grep -q '^# CONFIG_STATIC_USERMODEHELPER is not set' "$O/.config" || { echo "config_gki: STATIC_USERMODEHELPER still on"; exit 1; }
for c in HWMON CORESIGHT; do
	grep -q "^# CONFIG_$c is not set" "$O/.config" || { echo "config_gki: CONFIG_$c still on"; exit 1; }
done
grep -q '^CONFIG_PID_IN_CONTEXTIDR=y' "$O/.config" || { echo "config_gki: CONFIG_PID_IN_CONTEXTIDR did not take"; exit 1; }
echo "config_gki: ok ($(grep '^CONFIG_MODULE_SIG_HASH' "$O/.config")$([ "$PERF" = 1 ] && echo ", perf/gki.conf: $(grep -cvE '^[[:space:]]*(#|$)' "$ROOT/perf/gki.conf") switches"))"
