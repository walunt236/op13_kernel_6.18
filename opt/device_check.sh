#!/system/bin/sh
# opt/device_check.sh —— 刷机后的实机验收 + 性能基线（在手机上以 root 运行，toybox sh）
#
#   adb push opt/device_check.sh /data/local/tmp/ && adb shell su -c 'sh /data/local/tmp/device_check.sh'
#
# 每行 "key: value"，键名固定，前后两次的输出可以直接 diff。检查项不通过的行以 "FAIL " 开头，有 FAIL 时
# 退出码为 1。开机后尽早跑一次（dmesg 从 0 秒起），用上几小时后再跑一次（qdss 警告等只在久用后出现）。

fails=0
say() { echo "$1: $2"; }
check() {	# check <key> <ok:0|1> <value>
	if [ "$2" = 0 ]; then echo "$1: $3"; else echo "FAIL $1: $3"; fails=$((fails + 1)); fi
}
DM=/data/local/tmp/.device_check.dmesg
dmesg > "$DM" 2>/dev/null
LC=/data/local/tmp/.device_check.logcat
logcat -d -b all > "$LC" 2>/dev/null
cnt() { grep -cE "$1" "$2" 2>/dev/null || true; }

echo "## identity"
say kernel "$(uname -r)"
say kernel_build "$(uname -v)"
say rom "$(getprop ro.build.display.id) (security patch $(getprop ro.build.version.security_patch))"
slot=$(getprop ro.boot.slot_suffix)
say boot_sha256 "$(sha256sum /dev/block/by-name/boot$slot 2>/dev/null | cut -c1-16) (boot$slot)"
say uptime_s "$(cut -d' ' -f1 /proc/uptime)"
say dmesg_span "$(head -1 "$DM" | sed -E 's/^\[ *([0-9.]+)\].*/\1/')s .. $(tail -1 "$DM" | sed -E 's/^\[ *([0-9.]+)\].*/\1/')s"
b=$(grep -m1 'processing action (sys.boot_completed=1)' "$DM" | sed -E 's/^\[ *([0-9.]+)\].*/\1/')
say boot_completed_s "${b:-unknown (dmesg no longer starts at 0)}"

echo "## kernel"
cfg() { zcat /proc/config.gz 2>/dev/null | grep -E "^CONFIG_$1=|^# CONFIG_$1 is not set" | head -1; }
say config "$(cfg LTO_CLANG_THIN) | $(cfg AUTOFDO_CLANG) | $(cfg MODVERSIONS) | $(cfg KSU) | $(cfg NOMOUNT) | $(cfg MEMCOMP)"
ctx=$(cat /proc/self/attr/current 2>/dev/null)
check kernelsu "$([ "$ctx" = u:r:ksu:s0 ] && echo 0 || echo 1)" "$ctx"
nmod=$(wc -l < /proc/modules)
say modules_loaded "$nmod"
bad=$(cnt 'Unknown symbol|disagrees about version|module verification failed' "$DM")
check module_load_errors "$([ "$bad" = 0 ] && echo 0 || echo 1)" "$bad"
w=$(grep -E 'WARNING: CPU|BUG:|Oops|Internal error|kernel BUG' "$DM" | sed -E 's/^\[[^]]*\] //; s/CPU: [0-9]+ PID: [0-9]+ //; s/\+0x[0-9a-f]+\/0x[0-9a-f]+//; s/\.llvm\.[0-9]+//')
nw=$(printf '%s' "$w" | grep -c . || true)
say kernel_warnings "$nw"
[ -n "$w" ] && printf '%s\n' "$w" | sort | uniq -c | sort -rn | head -8 | sed 's/^/  warning_site: /'
say qdss_warnings "$(cnt 'qdss already (disabled|unprepared)' "$DM")"
say charger_plc_warning "$(cnt "name 'charger/plc'" "$DM")"
say avc_denials "$(cnt 'avc:  denied' "$DM")"

echo "## fork features"
he=$(getprop sys.oplus.hmbird.manager.enable); hs=$(getprop init.svc.oplusHmbirdBpfManager)
hn=$(cnt "starting service 'oplusHmbirdBpfManager'" "$DM")
check hmbird "$([ "$hn" = 0 ] && [ ! -d /proc/hmbird_sched ] && echo 0 || echo 1)" "enable=$he svc=${hs:-none} starts=$hn proc=$([ -d /proc/hmbird_sched ] && echo present || echo absent)"
fr=$(cnt 'resetting flags' "$LC")
check flag_resets "$([ "$fr" = 0 ] && echo 0 || echo 1)" "$fr"

echo "## network"
shs=$(ls /proc/shs 2>/dev/null | wc -l)
sp=$(pidof shsusrd); sr=$(cnt "Service 'vendor.shsusrd'.*exited" "$DM")
check rmnet_shs "$([ "$shs" = 6 ] && [ -n "$sp" ] && [ "$sr" = 0 ] && echo 0 || echo 1)" "nodes=$shs shsusrd=${sp:-none} restarts=$sr"
wf=$(cmd wifi status 2>/dev/null | head -1)
say wifi "$wf"
# 蜂窝数据：Wi-Fi 是默认网络、且没开"移动数据始终开启"时，系统会主动断开蜂窝数据（不算故障）；
# 这时只要求蜂窝在网（数据注册 IN_SERVICE）。要实测蜂窝上网，关掉 Wi-Fi 再跑
ds=$(dumpsys telephony.registry 2>/dev/null | grep -oE 'mDataConnectionState=[0-9]+' | cut -d= -f2 | tr '\n' ',')
reg=$(dumpsys telephony.registry 2>/dev/null | grep 'mServiceState=' | grep -c 'mDataRegState=0(IN_SERVICE)')
dflt=$(dumpsys connectivity 2>/dev/null | grep -A0 -m1 'Active default network' | grep -oE '[0-9]+$')
dtr=$(dumpsys connectivity 2>/dev/null | grep -E "NetworkAgentInfo\\{network\\{$dflt\\}" | grep -oE 'Transports: [A-Z|]+' | head -1)
case ",$ds" in
*,2,*) check mobile_data 0 "connected (sims: $ds; 2 = connected)" ;;
*) check mobile_data "$([ "$dtr" = 'Transports: WIFI' ] && [ "$reg" -gt 0 ] && echo 0 || echo 1)" "standby: default network ${dtr:-none}, $reg sim(s) IN_SERVICE (sims: $ds)" ;;
esac
pg=$(ping -c 3 -W 3 223.5.5.5 2>&1 | tail -1)
check ping "$(echo "$pg" | grep -q 'rtt' && echo 0 || echo 1)" "$pg"

echo "## power"
ps=/sys/class/power_supply/battery
say battery "$(cat $ps/capacity 2>/dev/null)% $(cat $ps/status 2>/dev/null) $(cat $ps/health 2>/dev/null) temp=$(( $(cat $ps/temp 2>/dev/null || echo 0) / 10 ))C"
say charger_module "$(grep -c '^oplus_chg_v2 ' /proc/modules)"
t=$(for z in /sys/class/thermal/thermal_zone*; do v=$(cat $z/temp 2>/dev/null) && echo "$v $(cat $z/type)"; done | sort -rn | head -1)
say hottest_zone "$(echo "$t" | awk '{printf "%s %.1fC", $2, $1/1000}')"

echo "## security"
us=$(dumpsys user 2>/dev/null | grep -m1 -oE 'State: [A-Z_]+')
check user0_unlocked "$([ "$us" = 'State: RUNNING_UNLOCKED' ] && echo 0 || echo 1)" "$us"
fp=$(dumpsys fingerprint 2>/dev/null | grep -m1 -oE '"count":[0-9]+,"accept":[0-9]+,"reject":[0-9]+')
say fingerprint "$fp"
km=$(grep -iE 'gatekeeper|keymint|keystore2' "$LC" | grep -ciE 'downgrade|ROLLBACK|INVALID_KEY_BLOB' || true)
check keymint_errors "$([ "$km" = 0 ] && echo 0 || echo 1)" "$km"
say selinux "$(getenforce)"

echo "## services"
grep -oE "Service '[^']+' \(pid [0-9]+\) (exited with status [1-9][0-9]*|received signal [0-9]+|received SIG[A-Z]+)" "$DM" \
	| sed -E "s/^Service '([^']+)'.*/\1/" | sort | uniq -c | sort -rn | awk '$1 >= 3 {printf "  restarting: %s x%d\n", $2, $1}' | head -6

echo "## baseline"
for p in /sys/devices/system/cpu/cpufreq/policy*; do
	say "cpufreq_$(basename $p)" "cpus=$(cat $p/related_cpus | tr ' ' ',') gov=$(cat $p/scaling_governor) cur=$(( $(cat $p/scaling_cur_freq) / 1000 ))MHz range=$(( $(cat $p/scaling_min_freq) / 1000 ))-$(( $(cat $p/scaling_max_freq) / 1000 ))MHz"
done
say mem "$(awk '/^MemTotal|^MemAvailable|^SwapTotal|^SwapFree/ {printf "%s=%dMB ", $1, $2/1024}' /proc/meminfo)"
# （sh 的整数是 32 位：字节数用 awk 算）
if [ -d /sys/block/zram0 ]; then
	say zram "$(cat /sys/block/zram0/comp_algorithm 2>/dev/null | grep -oE '\[[a-z0-9-]+\]') disksize=$(awk '{printf "%dMB", $1/1048576}' /sys/block/zram0/disksize 2>/dev/null)"
else
	say zram "absent"
fi
# memcomp（CONFIG_MEMCOMP=y）：zram 关闭时的内存压缩。stat 的三列是字节数，同样用 awk 算
if [ -r /sys/kernel/mm/memcomp/stat ]; then
	say memcomp "$(awk -v comp="$(cat /sys/kernel/mm/memcomp/compressor 2>/dev/null || echo unknown)" '{r=$2>0?$1/$2:0; printf "comp=%s stored=%dMB compr=%dMB pool=%dMB ratio=%.2fx", comp, $1/1048576, $2/1048576, $3/1048576, r}' /sys/kernel/mm/memcomp/stat)"
else
	say memcomp "absent"
fi
say io_scheduler "$(cat /sys/block/sda/queue/scheduler 2>/dev/null)"
say tcp_congestion "$(cat /proc/sys/net/ipv4/tcp_congestion_control)"
say loadavg "$(cut -d' ' -f1-3 /proc/loadavg)"

rm -f "$DM" "$LC"
echo "## result"
say fails "$fails"
[ "$fails" = 0 ]
