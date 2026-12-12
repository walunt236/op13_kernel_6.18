#!/usr/bin/env python3
"""vendor_fix.py [--if-present] [--only <text>] <tree>: fixes to OnePlus' driver sources that are not 6.6 -> 6.18 API
changes -- warnings on 6.18 and log floods. Idempotent. From walunt236/op13_kernel_6.18 (opt/vendor_fix.py:
a5eca7a, 295bf77, fc17264, b4c1b2e, b9e8508, e408d28).

scripts/build_vendor.sh runs it on the OnePlus 13 tree after prepare (so after oplus_fix.py and the
6.18 sweeps); scripts/build_display.sh copies the display driver from that tree, so the display's fixes
reach it too. scripts/build_extra.sh (touch) runs it with --if-present on each directory it copies:
only the files that are there are fixed. On the OnePlus 15 tree, of which only a few drivers are
built (Wi-Fi among them), build_vendor.sh runs just its Wi-Fi fixes (--only qcacld). Every fix must find its anchor exactly once in each file it
matches, or the build stops; without --if-present, a fix that matches no file at all stops it too.
"""
import os
import pathlib
import sys

args = sys.argv[1:]
IF_PRESENT = False
ONLY = None	# --only <text>: just the fixes whose file pattern contains it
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

# (file glob in the tree, old text, new text, marker of a file already fixed). A glob matches every
# copy: prepare turned the tree's directory links into copies (charger/bazel/v2 -> ../v2 is a real
# directory), and the Bazel definitions build the copy, so each one is fixed, each with its anchor
# exactly once
FIXES = [
    # the charger's plc made /proc/charger/plc at probe with proc_mkdir("charger/plc", NULL), while
    # /proc/charger is oplus_chg_comm.c's. On 6.18 plc probes first: __xlate_proc_name warned "name
    # 'charger/plc'" and the entry was not made anyway. Without /proc/charger it now logs a line and
    # makes no proc entries (its protocols' proc setup skips a NULL plc_entry); nothing uses them
    (
        "vendor/oplus/kernel/charger/**/oplus_chg_plc.c",
        '\tchip->plc_entry = proc_mkdir("charger/plc", NULL);\n',
        "\t{\t/* op13: /proc/charger first (scripts/vendor_fix.py) */\n"
        "\t\tstruct path op13_charger;\n"
        "\n"
        '\t\tif (kern_path("/proc/charger", LOOKUP_DIRECTORY, &op13_charger)) {\n'
        '\t\t\tchg_info("/proc/charger not created yet: no charger/plc proc entries\\n");\n'
        "\t\t\tchip->plc_entry = NULL;\n"
        "\t\t} else {\n"
        "\t\t\tpath_put(&op13_charger);\n"
        '\t\t\tchip->plc_entry = proc_mkdir("charger/plc", NULL);\n'
        "\t\t}\n"
        "\t}\n",
        "op13: /proc/charger first",
    ),
    (
        "vendor/oplus/kernel/charger/**/oplus_chg_plc.c",
        "#include <linux/proc_fs.h>\n",
        "#include <linux/proc_fs.h>\n#include <linux/namei.h>\t/* op13: kern_path (scripts/vendor_fix.py) */\n",
        "op13: kern_path",
    ),

    # Wi-Fi: cnss2 (built from this tree) calls back into qca_cld3_peach_v2 (built from the OnePlus
    # 15's, check_op15_fallback.sh) through struct cnss_wlan_driver.update_status. The two trees'
    # cnss2.h declare it with different second parameters: uint32_t here, enum cnss_driver_status in
    # the OnePlus 15's, which qcacld's pld_pcie_uevent() is written against. The same ABI, but kCFI
    # hashes the prototype (0x88c0ad96 here, 0xba009050 for the target), so the call trapped and
    # panicked: "CFI failure at cnss_pci_update_status ... (target: pld_pcie_uevent ...)" on every
    # reboot (cnss_reboot_notifier sends CNSS_FW_DOWN, after init's shutdown), and on a Wi-Fi firmware
    # recovery (CNSS_RECOVERY) too. C takes either prototype for the other (the enum's compatible type
    # is unsigned int), so nothing warned at build time. This tree's header gets the OnePlus 15's
    # prototype, and so does this tree's own qcacld (pass 1 tries it first): whichever qcacld is
    # built, both sides hash the same
    (
        "vendor/qcom/opensource/wlan/platform/inc/cnss2.h",
        "\tvoid (*update_status)(struct pci_dev *pdev, uint32_t status);\n",
        "\tvoid (*update_status)(struct pci_dev *pdev,\t/* op13: qcacld's prototype, for kCFI (scripts/vendor_fix.py) */\n"
        "\t\t\t      enum cnss_driver_status status);\n",
        "op13: qcacld's prototype, for kCFI",
    ),
    # (the marker is the enum parameter itself: the OnePlus 15 tree's copy, which the --only qcacld
    # run also matches, has it already and is left alone)
    (
        "vendor/qcom/opensource/wlan/qcacld-3.0/core/pld/src/pld_pcie.c",
        "static void pld_pcie_uevent(struct pci_dev *pdev, uint32_t status)\n",
        "static void pld_pcie_uevent(struct pci_dev *pdev,\t/* op13: cnss2.h's prototype, for kCFI (scripts/vendor_fix.py) */\n"
        "\t\t\t    enum cnss_driver_status status)\n",
        "enum cnss_driver_status status)",
    ),

    # display: sde_crtc's enable called drm_crtc_set_max_vblank_count(crtc, INT_MAX) every time the
    # CRTC came on. DRM wants that while vblank is off (inmodeset); some screen-on paths do not turn it
    # off first, and it warned (drm_vblank.c, a full stack and module list) on screen on. The value is
    # always INT_MAX and nothing else changes it: set once, the same state without the warning
    (
        "vendor/qcom/opensource/display-drivers/msm/sde/sde_crtc.c",
        "\t\t\t\tdrm_crtc_set_max_vblank_count(crtc, INT_MAX);\n",
        "\t\t\t\tif (drm_crtc_vblank_crtc(crtc)->max_vblank_count != INT_MAX)"
        "\t/* op13: set once (scripts/vendor_fix.py) */\n"
        "\t\t\t\t\tdrm_crtc_set_max_vblank_count(crtc, INT_MAX);\n",
        "op13: set once (scripts/vendor_fix.py)",
    ),

    # ---- log floods: info-level lines logged per event or every second, at most 3 a minute per call
    # site, the rest dropped (no "callbacks suppressed" line). Occasional lines (state changes, probe
    # results) are not affected; error and warning levels are not touched. The top of an 18-minute
    # dmesg on 6.18: oplus_btuart_ux 7187 lines, the charger's chg_info ~5000 and its
    # oplus_charge_info ~1000, eSIM's GPIO ioctl trace ~1600.
    # the charger v2's chg_info, per call site at the default level; oplus_log_level raised to
    # ALL_ERR still logs everything
    (
        "vendor/oplus/kernel/charger/**/v2/include/oplus_chg.h",
        "extern int oplus_log_level;\n",
        "extern int oplus_log_level;\n"
        "\n"
        "/* op13 (scripts/vendor_fix.py): true at most 3 times a minute per call site; no \"suppressed\" lines */\n"
        "#include <linux/ratelimit.h>\n"
        "#define OP13_RL() ({ static struct ratelimit_state _op13_rs =\t\t\t\\\n"
        "\tRATELIMIT_STATE_INIT_FLAGS(_op13_rs, 60 * HZ, 3, RATELIMIT_MSG_ON_RELEASE);\t\\\n"
        "\t__ratelimit(&_op13_rs); })\n",
        "op13 (scripts/vendor_fix.py): true at most 3 times",
    ),
    (
        "vendor/oplus/kernel/charger/**/v2/include/oplus_chg.h",
        "\t\telse if (oplus_log_level >= LOG_LEVEL_INFO)                    \\\n"
        "\t\t\tprintk(KERN_INFO \"[INFO]: OPLUS_CHG\" pr_fmt(fmt),      \\\n",
        "\t\telse if (oplus_log_level >= LOG_LEVEL_INFO && OP13_RL())      \\\n"
        "\t\t\tprintk(KERN_INFO \"[INFO]: OPLUS_CHG\" pr_fmt(fmt),      \\\n",
        "oplus_log_level >= LOG_LEVEL_INFO && OP13_RL()",
    ),
    # oplus_fix.py's chg_err limit (3 lines per 10 s per call site) also printed "<func>: N callbacks
    # suppressed" every period (237 lines in 42 minutes): the same limit, without that line
    (
        "vendor/oplus/kernel/charger/**/v2/include/oplus_chg.h",
        "static DEFINE_RATELIMIT_STATE(k618_chg_rs, 10 * HZ, 3);",
        "static struct ratelimit_state k618_chg_rs = "
        "RATELIMIT_STATE_INIT_FLAGS(k618_chg_rs, 10 * HZ, 3, RATELIMIT_MSG_ON_RELEASE);",
        "RATELIMIT_STATE_INIT_FLAGS(k618_chg_rs",
    ),
    # the charger v2's status line (oplus_charge_info, about once a second)
    (
        "vendor/oplus/kernel/charger/**/v2/monitor/oplus_monitor_core.c",
        '\tprintk(KERN_INFO "OPLUS_CHG[oplus_charge_info]: "\n',
        '\tif (OP13_RL())\t/* op13: rate-limited (scripts/vendor_fix.py) */\n'
        '\tprintk(KERN_INFO "OPLUS_CHG[oplus_charge_info]: "\n',
        "op13: rate-limited (scripts/vendor_fix.py)",
    ),
    # Bluetooth UART scheduling: a line from its kprobe handler on every redirect
    (
        "vendor/oplus/kernel/bluetooth/**/oplus_btuart_ux.c",
        '\t\tpr_info("oplus_btuart_ux: handler: redirecting to oplus_bt_tty workqueue\\n");\n',
        '\t\tif (({ static struct ratelimit_state op13_rs =\t/* op13: rate-limited (scripts/vendor_fix.py) */\n'
        '\t\t\tRATELIMIT_STATE_INIT_FLAGS(op13_rs, 60 * HZ, 3, RATELIMIT_MSG_ON_RELEASE);\n'
        '\t\t\t__ratelimit(&op13_rs); }))\n'
        '\t\t\tpr_info("oplus_btuart_ux: handler: redirecting to oplus_bt_tty workqueue\\n");\n',
        "op13: rate-limited (scripts/vendor_fix.py)",
    ),
    (
        "vendor/oplus/kernel/bluetooth/**/oplus_btuart_ux.c",
        "#include <linux/kprobes.h>\n",
        "#include <linux/kprobes.h>\n#include <linux/ratelimit.h>\t/* op13 (scripts/vendor_fix.py) */\n",
        "#include <linux/ratelimit.h>\t/* op13",
    ),
    # eSIM's GPIO ioctl trace (two info lines per ioctl)
    (
        "vendor/oplus/kernel/network/**/oplus_network_esim.c",
        "#define OPLUS_GPIO_MSG(a, arg...) \\\n"
        "do { \\\n"
        "\tprintk(KERN_INFO log_fmt(a), __LINE__, GPIO_DEVICE_NAME, __func__, ##arg); \\\n"
        "} while (0)\n",
        "#include <linux/ratelimit.h>\t/* op13: rate-limited per call site (scripts/vendor_fix.py) */\n"
        "#define OPLUS_GPIO_MSG(a, arg...) \\\n"
        "do { \\\n"
        "\tstatic struct ratelimit_state op13_rs = \\\n"
        "\t\tRATELIMIT_STATE_INIT_FLAGS(op13_rs, 60 * HZ, 3, RATELIMIT_MSG_ON_RELEASE); \\\n"
        "\tif (__ratelimit(&op13_rs)) \\\n"
        "\t\tprintk(KERN_INFO log_fmt(a), __LINE__, GPIO_DEVICE_NAME, __func__, ##arg); \\\n"
        "} while (0)\n",
        "op13: rate-limited per call site",
    ),
]

# ---- per call site: a log call statement becomes "{ if (<3 a minute>) <call>; }", built only from what
# printk.h already includes (ratelimit_types.h: RATELIMIT_STATE_INIT_FLAGS, __ratelimit), and braced so
# an unbraced if/else branch keeps its meaning. (file glob, the call's opening text). A glob starting
# with **/ matches by the end of the path: the OnePlus 13 tree and build_extra.sh's one-directory
# copies alike. Counts are from the first 18 minutes of a 6.18 boot
RL_MARK = "/* op13: rate-limited (scripts/vendor_fix.py) */"
RL_COND = ("({ static struct ratelimit_state op13_rs = RATELIMIT_STATE_INIT_FLAGS(op13_rs, 60 * HZ, 3, "
           "RATELIMIT_MSG_ON_RELEASE); __ratelimit(&op13_rs); })")
RL_WRAP = [
    # display: ADFR, a line per refresh-rate decision (378)
    ("**/display-drivers/oplus/SM8750/oplus_adfr.c",
     'ADFR_INFO("auto_mode:%u[%d],sa_min_fps:%u[%d],sw_fps:%u,handled:0x%02x\\n",'),
    # display: the fingerprint HBM backlight level, per change (322)
    ("**/display-drivers/oplus/SM8750/oplus_onscreenfingerprint.c", 'OFP_INFO("backlight lvl:%u\\n", bl_level);'),
    # display: every partial-update region (294)
    ("**/display-drivers/msm/dsi/dsi_panel.c", 'DSI_INFO("[%s] send roi x %d y %d w %d h %d\\n", panel->name,'),
    # the alert slider: every panel event, at pr_err level (436)
    ("**/tri_state_key/oplus_tri_key.c", 'TRI_KEY_LOG("Notification type:%d, early_trigger:%d",'),
    # Synaptics touch: every panel event and refresh-rate change (436 + 340; build_extra.sh)
    ("**/synaptics_hbp/syna_tcm2.c", 'LOGI("Notification type:%d, early_trigger:%d",'),
    ("**/synaptics_hbp/syna_tcm2.c", 'LOGI("shashank:Received fps change old fps:%d new fps:%d\\n",'),
    # counts below from 42 minutes of a 6.18 boot (80531 lines)
    # display: the reference port's bring-up traces (its k618_tp_fix.py), pr_err, one each per screen on (496)
    ("**/display-drivers/msm/dsi/dsi_display.c", 'pr_err("k618_disp: prepare\\n");'),
    ("**/display-drivers/msm/dsi/dsi_display.c", 'pr_err("k618_disp: display enable\\n");'),
    ("**/display-drivers/msm/dsi/dsi_panel.c", 'pr_err("k618_disp: panel enable\\n");'),
    # display: each mode set's transfer parameters (496)
    ("**/display-drivers/msm/dsi/dsi_display.c",
     'DSI_INFO("mdp_transfer_time=%d, hactive=%d, vactive=%d, fps=%d, h_skew=%d, clk_rate=%llu, h_sync_width=%d,\\'),
    ("**/display-drivers/msm/dsi/dsi_display.c",
     'DSI_INFO("mdp_transfer_time=%d, hactive=%d, vactive=%d, fps=%d, clk_rate=%llu\\n",'),
    # display: ADFR's status reset (495), the panel command trace (484 + 305), the backlight register
    # read-back (323), the backlight delay count (222)
    ("**/display-drivers/oplus/SM8750/oplus_adfr.c",
     'ADFR_INFO("sa status reset: auto_mode:%u,sa_min_fps:%u,sa_high_precision_fps:%u\\n",'),
    ("**/display-drivers/oplus/SM8750/oplus_adfr.c", 'ADFR_INFO("sa status reset: auto_mode:%u,sa_min_fps:%u\\n",'),
    ("**/display-drivers/oplus/SM8750/oplus_display_panel_cmd.c", 'OPLUS_DSI_DEBUG_DCS("dsi_cmd: %s\\n", buf);'),
    ("**/display-drivers/oplus/SM8750/oplus_display_panel_cmd.c",
     'ADFR_DEBUG("[%s] dsi_cmd: %s, count=%d\\n", panel->oplus_panel.vendor_name,'),
    # (that one prints only with oplus_adfr_idle_min_fps_log set; the same function's next two print
    # on every panel command: 22 + 23 lines in a boot's first two minutes; walunt236, f1d4ff8)
    ("**/display-drivers/oplus/SM8750/oplus_display_panel_cmd.c",
     'ADFR_INFO("[%s] dsi_cmd: %s, count=%d\\n", panel->oplus_panel.vendor_name,'),
    ("**/display-drivers/oplus/SM8750/oplus_display_panel_cmd.c",
     'OPLUS_DSI_INFO("[%s] dsi_cmd: %s\\n", panel->oplus_panel.vendor_name,'),
    ("**/display-drivers/oplus/SM8750/oplus_display_bl.c",
     'OPLUS_DSI_INFO("bl_lvl=%u, read panel reg of 52=%u\\n", bl_lvl, bl_52_lvl);'),
    ("**/display-drivers/oplus/SM8750/oplus_display_bl.c", 'DSI_INFO("invalid disable_delay_bl_count\\n");'),
    # fingerprint (uff): its wakelock ioctls, a line each way (327 + 327)
    ("**/fingerprints/bsp/uff/driver/fp_driver.c", 'pr_info("%s FP_IOC_WAKELOCK_TIMEOUT_ENABLE\\n", __func__);'),
    ("**/fingerprints/bsp/uff/driver/fp_driver.c", 'pr_info("%s FP_IOC_WAKELOCK_TIMEOUT_DISABLE\\n", __func__);'),
    # Wi-Fi (qca_cld3_peach_v2, from the OnePlus 15 tree: --only qcacld): a line on every suspend and
    # resume (393 + 384)
    ("**/qcacld-3.0/components/pmo/core/src/wlan_pmo_suspend_resume.c", 'pmo_info("drv wow is enabled");'),
    ("**/qcacld-3.0/components/pmo/core/src/wlan_pmo_suspend_resume.c", 'pmo_info("Host wakeup indication sent to fw");'),
]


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
