#!/bin/bash
# build_bootimg.sh: the boot image, to try with `fastboot boot` or to flash (with an AVB footer).
#
# Our module layer -- /lib/modules with the 6.18 modules (SoC, techpack, the kernel's own) and their
# lists, plus the batch loader's helper /k618_umh -- is built into the kernel as its initramfs. The
# kernel unpacks it AFTER the ramdisks the bootloader passes (tools/prep_common.sh, initramfs_last),
# so the phone's own vendor_boot and init_boot ramdisks run, with our modules and lists in place of
# the 6.6 ones. The device tree stays the stock one in vendor_boot. (The method is the reference
# port's: k618_bootimg.sh, k618_irbuild.sh.)
#
# No OS version or patch level in the header: the stock boot.img has none (init_boot carries them),
# and a different one would be a version change to the TEE.
#
# Output: out/boot/boot.img, plus what the lists left out in out/boot/*.txt.
set -e
. "$(dirname "$0")/env.sh"
B=$ROOT/out/boot
T=$B/stage
ST=$ROOT/device/op13/stock
REL=$(cat "$O/include/config/kernel.release")
# the bring-up logger (tools/prep_common.sh): its command line and module set with OP13_LOGGER=1 only
LOGGER=${OP13_LOGGER:-0}
# The reference's own boot options (tools/ak3/anykernel-618.sh), where they are not Xiaomi's: an oops
# in a driver is not a panic, the vendor's per-task area in task_struct (GKI sizes it at boot), no
# console on the debug UART, proxy execution off, Qualcomm's CMA use.
# RAMOOPS: the log where the stock kernel keeps its own (its ramoops: 0x240000@0x880000000, ecc 0,
# console 0x40000 then pmsg 0x200000, as the DT's qcom,ramoops node lays it out; written write-combined,
# not cached as the stock kernel maps it, so nothing is left in a cache at a reset), from the built-in
# ramoops and the reservation tools/prep_common.sh adds -- the stock kernel shows it after the next boot
RAMOOPS="op13_ramoops=0x240000@0x880000000 ramoops.mem_address=0x880000000 ramoops.mem_size=0x240000 ramoops.console_size=0x40000 ramoops.pmsg_size=0x200000 ramoops.record_size=0 ramoops.ftrace_size=0 ramoops.mem_type=0 ramoops.ecc=0"
# No reboot=warm: the phone's
# firmware refuses an architectural SYSTEM_RESET2 ("Reboot failed -- System halted", test-15), and
# its plain reset keeps the RAM (the log survived it). loglevel=7: the bootloader passes loglevel=6,
# which keeps KERN_INFO -- most of the log -- off the consoles, ramoops' among them.
RAMOOPS="$RAMOOPS loglevel=7"
# ramoops.console_pin: the console zone's first 96 KB keep the boot's start (the kernel's own ~37 KB,
# the first stage, the batch's start) and the other 160 KB are the ring with the end -- with nothing
# filtered, 256 KB of ring alone held the last ~80 s only (test-40's log began at 2.35 s).
# tools/prep_common.sh; the stock kernel shows the zone as ring (older), start, ring (newest)
RAMOOPS="$RAMOOPS ramoops.console_pin=98304"
# No sysctl.kernel.printk=1 (the reference has it): applied just before init runs (~0.74 s), it took
# the console level to 1 and left only KERN_EMERG -- k618_load and oopses -- in the pstore log from
# then on (test-15 to test-31: every driver and init message after 0.74 s was missing)
BASE="printk.devkmsg=on log_buf_len=16M sysctl.kernel.panic_on_oops=0 panic=5 initcall_blacklist=qcom_geni_serial_init android_arch_task_struct_size=1024 sched_proxy_exec=0 erofs.reserved_pages=64 restrict_cma_redirect=false sysctl.kernel.sched_util_clamp_min_rt_default=0"
# the performance tuning (OP13_PERF=1): hardware-tag KASAN and the usercopy checks off at boot
if [ "${OP13_PERF:-1}" = 1 ]; then BASE="$BASE kasan=off hardened_usercopy=off"; fi
[ "$LOGGER" = 1 ] && BASE="$BASE $RAMOOPS"
# With the logger (FULL, below): op13_deadline=60 -- no zygote after 60 s logs the boot's blocked
# tasks (tools/prep_common.sh). panic=0 (after BASE's
# panic=5, so it wins): the kernel stops there instead of restarting -- the phone's own restart is a
# cold one that loses the RAM log (test-13, test-21), a button reset keeps it (test-15)
# op13_hold_reboot=1: so does a restart userspace asks for (test-23 went to recovery after ~15 s):
# held, with its log kept for the button reset (tools/prep_common.sh)
# driver_async_probe: the touch screen's drivers (scripts/build_extra.sh) probe in the background, so
# the batch loader does not wait on a touch controller that takes long or never answers. That alone
# was not enough: loading a module ends with async_synchronize_full(), so the batch still waited on
# that background probe, and when it oopsed (test-31) the boot stopped there for good.
# oplus_bsp_synaptics_tcm2.async_probe=1 (k618_load hands it to the module) sets the module's
# async_probe_requested, which skips that wait
# msm_drm.k618_bl_level=1433: the brightness the panel comes up with (the OnePlus 13 panels' own
# default, oplus,dsi-brightness-default-level 0x599 of 0xffe). Without OnePlus' unpublished display
# extension it stayed at full brightness (test-56)
FULL="op13_modload_tolerate=1 driver_async_probe=synaptics_tcm_spi,synaptics_tcm_hbp oplus_bsp_synaptics_tcm2.async_probe=1 msm_drm.k618_bl_level=1433 $BASE"
[ "$LOGGER" = 1 ] && FULL="op13_deadline=60 op13_hold_reboot=1 $FULL panic=0"
CMDLINE=${CMDLINE:-$FULL}
echo "build_bootimg: logger $([ "$LOGGER" = 1 ] && echo on || echo off)"
[ -f "$O/Module.symvers" ] || { echo "build_bootimg: build the kernel first"; exit 1; }
# an image without the SoC modules cannot get past the first stage: none at all, rather than one
# that only looks testable
[ -f "$S/Module.symvers" ] && [ "$(find "$S" -name '*.ko' | wc -l)" -ge 50 ] \
	|| { echo "build_bootimg: the SoC modules are missing (see the SoC build): no image"; exit 1; }
rm -rf "$B" && mkdir -p "$T/rd/lib/modules" "$T/mods/lib/modules/$REL/kernel" "$B/helpers"

# the batch loader (a module) and its helper (a static program: the first-stage ramdisk has no libc)
# (not the reference's k618_probe, which writes the log onto the rawdump partition: no image writes
# a partition of this phone -- pstore's console holds the log)
cp "$ROOT/modules/k618_load.c" "$B/helpers/"
echo "obj-m += k618_load.o" > "$B/helpers/Kbuild"
"${KMAKE[@]}" M="$B/helpers" modules > "$B/helpers/build.log" 2>&1 || { tail -20 "$B/helpers/build.log"; exit 1; }
clang --target=aarch64-linux-gnu -O2 -nostdlib -static -ffreestanding -fno-stack-protector \
	-fuse-ld=lld -Wl,--build-id=none -s -o "$T/rd/k618_umh" "$ROOT/modules/k618_umh.c"
chmod 755 "$T/rd/k618_umh"

# the modules: vendor ones (SoC, techpack, helpers) stripped and signed with the kernel's key --
# GKI's module protection refuses unsigned modules some of its symbols -- and the kernel's own from
# modules_install (already stripped and signed), where no vendor module has the same name
K=$T/mods/lib/modules/$REL/kernel
SIGN() { "$O/scripts/sign-file" sha256 "$O/certs/signing_key.pem" "$O/certs/signing_key.x509" "$1"; }
for f in $(find "$S" -name '*.ko') "$ROOT"/out/tpmods/*.ko "$ROOT"/out/oplusmods/*.ko "$ROOT"/out/extramods/*.ko "$ROOT"/out/vendormods/*.ko "$ROOT"/out/waltmods/*.ko "$B"/helpers/*.ko; do
	[ -f "$f" ] || continue
	llvm-strip --strip-debug -o "$K/$(basename "$f")" "$f"
	SIGN "$K/$(basename "$f")"
done
# Left out of the boot, with the logger (OP13_LOGGER=1) only: qcom-dload-mode (Qualcomm's crash-dump
# switch). With it loaded, the phone's resets go through the crash-dump path and the RAM -- the ramoops log with it -- does not survive
# them (test-15: the same forced reset kept the log of the image without our modules and lost the
# full image's); its download_mode=0 even turns dump mode on until it probes. Without it the
# bootloader's own setting stands, as in the image without modules. Nothing depends on it.
# Always: the SoC's GPU governors (governor_msm_adreno_tz, governor_gpubw_mon): KGSL (the OnePlus 15's)
# registers its own copies of both, built from its own headers (env.sh's soc_autoconf keeps those
# options from it). Loaded first, the SoC's took the name "msm-adreno-tz", KGSL's registration
# failed with -EINVAL and KGSL turned GPU frequency scaling off ("Failed to add adreno tz governor:
# -22", test-70). Nothing else uses them.
# And, with the logger only, qcom_dynamic_ramoops: all it does is register a "ramoops" device from
# the DT's ramoops-region, and the built-in ramoops (op13_ramoops= / ramoops.* on the command line, prep_common.sh) has that
# device from the start: "cannot create duplicate filename '/devices/platform/ramoops'" and its
# probe failed every boot (test-70). Nothing depends on it. Without the logger both load as on the
# stock kernel: its own ramoops (pstore) and crash-dump setting
DROP="governor_msm_adreno_tz governor_gpubw_mon"
[ "$LOGGER" = 1 ] && DROP="$DROP qcom-dload-mode qcom_dynamic_ramoops"
# And oplus_bsp_memleak_detect, a debug module: the OnePlus 13's does not build on 6.18 (mm/slab.h
# internals), and the OnePlus 15's carries 6.12 copies of the slab allocator's structures (which 6.18
# changed: sheaves, barn) and hooks kmalloc_slab when it loads (kmalloc_debug=1): slab corruption.
# Nothing depends on it (walunt236/op13_kernel_6.18, 53d169b)
DROP="$DROP oplus_bsp_memleak_detect"
for d in $DROP; do rm -f "$K/$d.ko"; done
# modules the boot cannot do without: a techpack that failed to link leaves them out without stopping
# its build (test-26 lost securemsm and msm_drm that way, and with them KeyMint and the display);
# dwc3-msm and usb_f_gsi: USB, adb
for m in smcinvoke_dlkm qseecom_dlkm si_core_module mem_object msm_drm msm_kgsl qcom_ice ufshcd-crypto-qti oplus_mdmfeature \
	dwc3-msm usb_f_gsi; do
	[ -f "$K/$m.ko" ] || { echo "build_bootimg: $m.ko is missing (see its build log): no image"; exit 1; }
done
vendor_n=$(ls "$K" | wc -l)
canon() { basename "$1" .ko | tr '-' '_'; }
declare -A HAVE
for f in "$K"/*.ko; do HAVE[$(canon "$f")]=1; done
gki_n=0
while read -r f; do
	[ -n "${HAVE[$(canon "$f")]}" ] && continue
	cp "$f" "$K/" && gki_n=$((gki_n + 1))
done < <(find "$ROOT/out/gki-staging" -name '*.ko')
echo "build_bootimg: $vendor_n vendor modules, $gki_n of the kernel's own"

# the kernel's built-in module lists: modprobe takes a dependency on a built-in driver as met
cp "$O/modules.builtin" "$O/modules.builtin.modinfo" "$T/mods/lib/modules/$REL/"
# the drivers new to the boot -- those scripts/build_vendor.sh brought over, WALT (build_walt.sh:
# the scheduler modules it needs are among build_vendor.sh's) and the SoC modules built only since
# build_soc.sh sets the options sun_perf leaves off (out/soc-forced.txt): in boot.img's layer
# unloaded, loaded last in boot-full.img's (mklists.py). One whose symbol versions differ is left out
# with what needs it, instead of costing the image (below)
NEW=$B/vendormods.list
cat "$ROOT/out/vendormods.list" "$ROOT/out/waltmods.list" "$ROOT/out/soc-forced.txt" 2>/dev/null | sort -u > "$NEW" || : > "$NEW"
# boot.img holds the new ones, less those both images load (device/op13/boot-load.txt)
NEW_BOOT=$B/vendormods-held.list
grep -vxF -f <(sed -e 's/#.*//' -e '/^[[:space:]]*$/d' "$ROOT/device/op13/boot-load.txt" 2>/dev/null) "$NEW" > "$NEW_BOOT" \
	|| cp "$NEW" "$NEW_BOOT"
for try in 1 2 3 4; do
	rm -rf "$T/rd/lib/modules" && mkdir -p "$T/rd/lib/modules"
	depmod -b "$T/mods" -F "$O/System.map" -e "$REL" 2> "$B/depmod.err" || true
	grep -v 'could not open modules.\(builtin\|order\)' "$B/depmod.err" | head -20 || true
	M=$T/mods/lib/modules/$REL
	cp "$K"/*.ko "$T/rd/lib/modules/"
	sed -e 's|kernel/|/lib/modules/|g' "$M/modules.dep" > "$T/rd/lib/modules/modules.dep"
	cp "$M/modules.alias" "$M/modules.softdep" "$M/modules.builtin" "$M/modules.builtin.modinfo" "$T/rd/lib/modules/"
	# boot.img: the new drivers in the layer, loaded by nothing (boot-full.img loads them, below)
	python3 -I "$ROOT/scripts/mklists.py" "$T/rd/lib/modules" "$ST" "$B" "$NEW_BOOT" hold
	# every versioned import of every module against its provider (the kernel or another module of the
	# layer): one that differs is refused at load, so no image (the reference's k618_stage_crc.py)
	set +e
	python3 -I "$REF/k618_stage_crc.py" "$O/Module.symvers" "$T/rd/lib/modules" > "$B/crc.txt"
	rc=$?
	set -e
	tail -12 "$B/crc.txt"
	[ $rc = 0 ] && break
	# only new drivers may go: anything else that differs stops the image as before
	bad=$(grep -v '^k618_stage_crc:' "$B/crc.txt" | grep -oE '^[^ :]+:' | tr -d ':' | sort -u)
	drop=
	for m in $bad; do
		grep -qx "$m" "$NEW" || { echo "build_bootimg: symbol versions differ (above): no image"; exit 1; }
		drop="$drop $m"
	done
	# with every module that needs one of them
	while :; do
		more=$(for d in $drop; do grep -E "[ /]$d\.ko( |\$)" "$M/modules.dep" | cut -d: -f1; done | xargs -r -n1 basename | sed 's/\.ko$//' | sort -u)
		new=$(comm -13 <(echo "$drop" | tr ' ' '\n' | sort -u) <(echo "$more" | sort -u))
		[ -z "$new" ] && break
		drop="$drop $new"
	done
	echo "build_bootimg: new drivers left out for their symbol versions:$drop" | tee -a "$B/vendor-dropped.txt"
	for d in $drop; do rm -f "$K/$d.ko"; done
	[ $try = 4 ] && { echo "build_bootimg: symbol versions still differ: no image"; exit 1; }
done

# boot-full.img: boot.img's layer with every driver build_vendor.sh brought over loaded too -- at the
# end of the batch, probing in the background (mklists.py). Apart, so a new driver that hangs in its
# init cannot cost the boot test.
cp -a "$T/rd" "$T/rd-full"
mkdir -p "$B/full"
python3 -I "$ROOT/scripts/mklists.py" "$T/rd-full/lib/modules" "$ST" "$B/full" "$NEW"

# the layer, built into the kernel: INITRAMFS_SOURCE set and the Image relinked (INITRAMFS_FORCE
# stays off, or the phone's own ramdisks would not be unpacked at all)
(cd "$T/rd" && find lib k618_umh | sort | cpio -o -H newc -R 0:0 --quiet) > "$B/initramfs.cpio"
(cd "$T/rd-full" && find lib k618_umh | sort | cpio -o -H newc -R 0:0 --quiet) > "$B/initramfs-full.cpio"
echo "build_bootimg: layer $(du -h "$B/initramfs.cpio" | cut -f1) uncompressed"
cp "$O/Module.symvers" "$B/Module.symvers.before"
# diag-nolayer.img: the same kernel without our modules, loading the phone's 6.6 ones (which it
# refuses, without op13_modload_tolerate): first-stage init gives up and reboots on its own within a
# minute or so -- if the kernel itself gets that far. It stays on the logo only if it does not.
python3 "$ROOT/src/mkbootimg/mkbootimg.py" --header_version 4 --kernel "$O/arch/arm64/boot/Image" \
	--cmdline "$BASE" -o "$B/diag-nolayer.img"
# The layer zstd-compressed (RD_ZSTD, INITRAMFS_COMPRESSION_ZSTD; the choice exists only once
# INITRAMFS_SOURCE is set, so here): uncompressed, boot-full.img was larger than the OnePlus 13's
# 96 MB boot partition -- it booted with fastboot boot, but could not be flashed. From
# JlANBA/op13_kernel_6.18 (5bfd0de)
BOOT_PART=$((96 * 1024 * 1024))
# The command line built into the kernel too (CONFIG_CMDLINE, after gki_defconfig's own; the kernel
# puts the bootloader's after it, CMDLINE_EXTEND), not only in the image's header: from the flashed
# partition the phone booted without it -- stuck at the ColorOS logo, then recovery (test-83) --
# while with fastboot boot it had it. JlANBA/op13_kernel_6.18 builds it in so and flashes the image;
# the header keeps it as well, as there.
GKI_CMDLINE=$(sed -n 's/^CONFIG_CMDLINE="\(.*\)"$/\1/p' "$O/.config")
GKI_CMDLINE=${GKI_CMDLINE%" $CMDLINE"}	# a run stopped before the restore below
[[ "$GKI_CMDLINE" == *kvm-arm.mode=protected*bootconfig* ]] \
	|| { echo "build_bootimg: gki_defconfig's command line is gone: $GKI_CMDLINE"; exit 1; }
relink() {	# relink <initramfs> <image>
	"$C/scripts/config" --file "$O/.config" --set-str INITRAMFS_SOURCE "$1" -d INITRAMFS_FORCE \
		-e RD_ZSTD -e INITRAMFS_COMPRESSION_ZSTD --set-str CMDLINE "$GKI_CMDLINE $CMDLINE"
	"${KMAKE[@]}" olddefconfig > /dev/null
	grep -qxF "CONFIG_CMDLINE=\"$GKI_CMDLINE $CMDLINE\"" "$O/.config" \
		|| { echo "build_bootimg: the command line did not go into the kernel"; exit 1; }
	"${KMAKE[@]}" "${AFDO[@]}" -j"$J" Image > "$B/relink.log" 2>&1 || { tail -30 "$B/relink.log"; exit 1; }
	# the exports and their CRCs must stay what the modules were built against
	cmp -s <(awk -F'\t' '$3 == "vmlinux"' "$B/Module.symvers.before" | sort) <(sort "$O/vmlinux.symvers") \
		|| { echo "build_bootimg: the relinked kernel's exports differ from the modules' build"; exit 1; }
	python3 "$ROOT/src/mkbootimg/mkbootimg.py" --header_version 4 --kernel "$O/arch/arm64/boot/Image" \
		--cmdline "$CMDLINE" -o "$2"
	grep -q '^CONFIG_INITRAMFS_COMPRESSION_ZSTD=y' "$O/.config" \
		|| { echo "build_bootimg: the layer is not zstd-compressed"; exit 1; }
	local size; size=$(stat -c %s "$2")
	echo "build_bootimg: $(basename "$2") $size bytes (boot partition $BOOT_PART)"
	[ "$size" -le "$BOOT_PART" ] || { echo "build_bootimg: $(basename "$2") is larger than the 96 MB boot partition"; exit 1; }
}
# The AVB hash footer, as on the stock boot image: the image padded to the whole partition, then its
# vbmeta (a hash descriptor and boot's properties) and the footer at the partition's end. Without it,
# a flashed image is refused and the phone stops in fastboot (`fastboot boot` does not verify the
# partition, so it booted). Signed with AOSP's test key: an unlocked bootloader accepts any key. The
# properties are the stock boot's (device/op13/stock/avb-boot.txt): the bootloader reports a flashed
# boot's to the TEE, and without them the kernel stopped at the logo and restarted into recovery.
# avbtool pinned (avbtool 1.3.0) and checked, as walunt236/op13_kernel_6.18 (opt/pack_avb.sh) packs
# his flashable image, with the same properties.
AVB_REV=761178607206f4cb2af79ed9eec52d8cbd814adb
AVB=$B/avb
mkdir -p "$AVB"
avb_get() {	# avb_get <path in platform/external/avb> <sha256> <out>
	[ "$(sha256sum "$3" 2>/dev/null | cut -d' ' -f1)" = "$2" ] && return
	curl -fsSL --retry 5 "https://android.googlesource.com/platform/external/avb/+/$AVB_REV/$1?format=TEXT" \
		| base64 -d > "$3.tmp"
	[ "$(sha256sum "$3.tmp" | cut -d' ' -f1)" = "$2" ] || { echo "build_bootimg: $1: not the pinned file"; exit 1; }
	mv -f "$3.tmp" "$3"
}
avb_get avbtool.py e5a664a38db623da00f080219bc0ee60a640a9dc4a872803616fae4938ac749b "$AVB/avbtool.py"
avb_get test/data/testkey_rsa4096.pem 6a224754880a57ab9cbd308267cd157d94cf05a1c8cb851aec4090e045d24121 "$AVB/testkey_rsa4096.pem"
avb_prop() { sed -n "s/^$1=//p" "$ST/avb-boot.txt"; }
AVB_OSV=$(avb_prop os_version); AVB_SPL=$(avb_prop security_patch); AVB_FP=$(avb_prop fingerprint)
[[ "$AVB_OSV" =~ ^[0-9]+(\.[0-9]+){0,2}$ && "$AVB_SPL" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ && "$AVB_FP" =~ ^[^[:space:]]+/[^[:space:]]+:[^[:space:]]+$ ]] \
	|| { echo "build_bootimg: device/op13/stock/avb-boot.txt: os_version '$AVB_OSV', security_patch '$AVB_SPL', fingerprint '$AVB_FP'"; exit 1; }
avb_footer() {	# avb_footer <image>
	python3 -I "$AVB/avbtool.py" add_hash_footer --image "$1" --partition_size "$BOOT_PART" \
		--partition_name boot --algorithm SHA256_RSA4096 --key "$AVB/testkey_rsa4096.pem" \
		--prop "com.android.build.boot.os_version:$AVB_OSV" \
		--prop "com.android.build.boot.fingerprint:$AVB_FP" \
		--prop "com.android.build.boot.security_patch:$AVB_SPL"
	python3 -I "$AVB/avbtool.py" info_image --image "$1" > "$1.avb.txt"
	grep -q "Image size: *$BOOT_PART bytes" "$1.avb.txt" && grep -q "Partition Name: *boot" "$1.avb.txt" \
		&& grep -qF "com.android.build.boot.os_version -> '$AVB_OSV'" "$1.avb.txt" \
		&& grep -qF "com.android.build.boot.fingerprint -> '$AVB_FP'" "$1.avb.txt" \
		&& grep -qF "com.android.build.boot.security_patch -> '$AVB_SPL'" "$1.avb.txt" \
		&& [ "$(stat -c %s "$1")" = "$BOOT_PART" ] || { echo "build_bootimg: $(basename "$1"): no AVB footer"; cat "$1.avb.txt"; exit 1; }
	echo "build_bootimg: $(basename "$1"): AVB footer (boot, os_version $AVB_OSV, security_patch $AVB_SPL)"
}
relink "$B/initramfs-full.cpio" "$B/boot-full.img"
relink "$B/initramfs.cpio" "$B/boot.img"
avb_footer "$B/boot-full.img"
avb_footer "$B/boot.img"
# back to a kernel without the layer, so the next module build sees the configuration it expects
"$C/scripts/config" --file "$O/.config" --set-str INITRAMFS_SOURCE "" --set-str CMDLINE "$GKI_CMDLINE"
"${KMAKE[@]}" olddefconfig > /dev/null
echo "build_bootimg: $REL, $(ls "$T"/rd/lib/modules/*.ko | wc -l) modules in the layer"
ls -la "$B/boot.img" | awk '{print "build_bootimg: boot.img", $5, "bytes"}'
sha256sum "$B/boot.img" | cut -c1-16
