#!/usr/bin/env bash
# opt/apply.sh —— Phase 0.5 构建期注入（幂等）
# 上游 scripts/ tools/ 必须与 upstream/dev 零差异：CI 的 if: always() 步骤会 git checkout -- scripts/ tools/ 还原。
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
DAILY_MODE=${DAILY_MODE:-true}
info() { echo "[opt] $*"; }
info "ROOT=$ROOT DAILY_MODE=$DAILY_MODE"

# ---- 1) 纯修复补丁注入（上游已合入/已应用则自动跳过）----
# opt/patches 里也可能有打给内核树（src/common/）的补丁（opt/patches/0001-*），它们由
# tools/prep_common.sh 在 fetch 之后施加。目标路径不在本仓库时不算冲突，跳过
in_repo() {
    local f
    for f in $(git apply --numstat "$1" 2>/dev/null | cut -f3); do
        [ -e "$f" ] || return 1
    done
    return 0
}
shopt -s nullglob
for p in opt/patches/*.patch; do
    if git apply --reverse --check "$p" >/dev/null 2>&1; then
        info "补丁已在源码树中，跳过: $(basename "$p")"
    elif git apply --check "$p" >/dev/null 2>&1; then
        git apply "$p"
        info "已应用补丁: $(basename "$p")"
    elif ! in_repo "$p"; then
        info "补丁目标是内核树（src/common），由 tools/prep_common.sh 施加，跳过: $(basename "$p")"
    else
        echo "::error::补丁冲突: $(basename "$p") 既不能反向应用（非已合入），也不能正向应用（上下文不匹配）" >&2
        git apply --check -v "$p" 2>&1 | tail -n 10 >&2 || true
        exit 1
    fi
done
shopt -u nullglob

# ---- 2~4) env.sh / tools/config_gki.sh / scripts/build_bootimg.sh 构建期注入 ----
python3 "$ROOT/opt/apply_inject.py" "$ROOT" "$DAILY_MODE"

info "注入完成；上游文件改动如下（CI 会在 always() 步骤还原）："
git diff --stat -- scripts/ tools/ || true
