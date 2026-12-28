#!/usr/bin/env bash
# P3 Closed-Loop PMU/PGO -> DWARF5-Stripped IR Auto-Specialization Pipeline
# Enforces all 4 SM8750 historical red lines:
#   1. No cs-etm/SPE/BRBE (uses 8-core Oryon PMU / B1+CS-PGO profdata)
#   2. --lto-partitions=1 & mandatory opt -passes=strip-debug
#   3. Strict built-in allowlist (0 vendor modules / 0 kprobe targets)
#   4. Compact IR archive off boot.img (/home/lily/k618/p3_ir -> /data/adb/chaos/p3_ir)
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
MODE=${MODE:-auto}
GKI_OUT=${GKI_OUT:-/home/lily/k618/actions-runner-618/_work/op13_kernel_6.18/op13_kernel_6.18/out/gki}
PROFDATA=${PROFDATA:-/home/lily/k618/pgo/vmlinux.profdata}
OUT_DIR=${OUT_DIR:-/home/lily/k618/p3_ir}
LIMIT=${LIMIT:-12}
DURATION=${DURATION:-8}
APPLY_STEERING=${APPLY_STEERING:-0}
DEPLOY_DEVICE=${DEPLOY_DEVICE:-0}
ADB_SERIAL=${ADB_SERIAL:-}

mkdir -p "$OUT_DIR"

if [ "$MODE" = "auto" ]; then
    if command -v adb >/dev/null 2>&1 && adb devices 2>/dev/null | awk 'NR>1 && $2=="device"{found=1} END{exit !found}'; then
        MODE=live
    else
        MODE=profdata
    fi
fi

echo "[p3_loop] mode=$MODE out=$OUT_DIR limit=$LIMIT"
PROFILE_JSON="$OUT_DIR/p3_profile.json"

if [ "$MODE" = "live" ]; then
    EXTRA=()
    [ -n "$ADB_SERIAL" ] && EXTRA+=(--serial "$ADB_SERIAL")
    [ "$APPLY_STEERING" = "1" ] && EXTRA+=(--apply-steering)
    python3 "$SCRIPT_DIR/pmu_profile.py" --mode live --duration "$DURATION" --out "$PROFILE_JSON" "${EXTRA[@]}"
else
    python3 "$SCRIPT_DIR/pmu_profile.py" --mode profdata --profdata "$PROFDATA" --out "$PROFILE_JSON"
fi

python3 "$SCRIPT_DIR/ir_specialize.py" \
    --profile "$PROFILE_JSON" \
    --gki-out "$GKI_OUT" \
    --out-dir "$OUT_DIR" \
    --limit "$LIMIT" \
    --lto-partitions 1

if [ "$DEPLOY_DEVICE" = "1" ] && command -v adb >/dev/null 2>&1; then
    DEV_ARG=()
    [ -n "$ADB_SERIAL" ] && DEV_ARG=(-s "$ADB_SERIAL")
    adb "${DEV_ARG[@]}" shell "su -c 'mkdir -p /data/adb/chaos/p3_ir/ir'"
    adb "${DEV_ARG[@]}" push "$OUT_DIR/manifest.json" /data/local/tmp/p3_manifest.json
    adb "${DEV_ARG[@]}" push "$OUT_DIR/p3_lto_hints.txt" /data/local/tmp/p3_lto_hints.txt
    adb "${DEV_ARG[@]}" shell "su -c 'mv /data/local/tmp/p3_manifest.json /data/adb/chaos/p3_ir/manifest.json && mv /data/local/tmp/p3_lto_hints.txt /data/adb/chaos/p3_ir/p3_lto_hints.txt'"
    echo "[p3_loop] deployed manifest + hints to /data/adb/chaos/p3_ir/"
fi

echo "[p3_loop] DONE"
