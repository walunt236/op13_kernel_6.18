#!/system/bin/sh
DIR=${1:-/data/adb/chaos/io_profiles}
LOG=${2:-/data/adb/chaos/io_prefetch.log}
CAP=8388608
RATIO=90

ce_ready=0
if [ -d /data/user/0/android ]; then
  ce=$(getprop sys.user.0.ce_available 2>/dev/null)
  case "$ce" in
    1|true) ce_ready=1 ;;
  esac
  if [ "$ce_ready" != "1" ] && dumpsys user 2>/dev/null | grep -q 'State: RUNNING_UNLOCKED'; then
    ce_ready=1
  fi
fi
if [ "$ce_ready" != "1" ]; then
  echo "[$(date '+%F %T')] trim profiles: skipped (user 0 CE not unlocked)" >> "$LOG"
  exit 0
fi

[ -d "$DIR" ] || exit 0

MAP="$DIR/.szmap.$$"
OUT="$DIR/.kept.$$"
: > "$MAP"
trap 'rm -f "$MAP" "$OUT"' EXIT INT TERM

awk '
  /^#/ { next }
  $1 !~ /^[0-9]+$/ || $2 !~ /^[0-9]+$/ { next }
  {
    p=$0
    if ($3 ~ /^[0-9]+$/) sub(/^[^ ]+ +[^ ]+ +[^ ]+ +/,"",p)
    else sub(/^[^ ]+ +[^ ]+ +/,"",p)
    if (length(p)>0) print p
  }
' "$DIR"/*.prof 2>/dev/null | sort -u | while IFS= read -r p; do
  sz=$(stat -c %s "$p" 2>/dev/null)
  [ -n "$sz" ] || sz=-1
  printf '%s\t%s\n' "$sz" "$p" >> "$MAP"
done
[ -s "$MAP" ] || printf '%s\t%s\n' -1 /nonexistent > "$MAP"

total_m=0; total_o=0; total_c=0; total_db=0; empty_rm=0
for f in "$DIR"/*.prof; do
  [ -f "$f" ] || continue
  : > "$OUT"
  stats=$(awk -v out="$OUT" -v CAP="$CAP" -v RATIO="$RATIO" '
    NR==FNR {
      p=$0; sub(/^[^\t]+\t/,"",p)
      s=$0; sub(/\t.*/,"",s)
      sz[p]=s+0; next
    }
    /^#/ { hdr = hdr $0 "\n"; next }
    {
      if ($1 !~ /^[0-9]+$/ || $2 !~ /^[0-9]+$/) next
      isv2 = ($3 ~ /^[0-9]+$/)
      if (isv2) {
        hits = $3
        path=$0; sub(/^[^ ]+ +[^ ]+ +[^ ]+ +/,"",path)
      } else {
        path=$0; sub(/^[^ ]+ +[^ ]+ +/,"",path)
      }
      off=$1+0; len=$2+0
      s = (path in sz) ? sz[path] : -1
      if (s <= 0)            { m++;  db+=len; next }
      if (off >= s)          { o++;  db+=len; next }
      if (len > CAP && len*100 >= s*RATIO) { c++; db+=len; next }
      if (keep == 0 && hdr != "") printf "%s", hdr > out
      if (isv2) print off, len, hits, path > out
      else      print off, len, path > out
      keep++
    }
    END { printf "%d %d %d %d %d\n", m+0, o+0, c+0, db+0, keep+0 }
  ' "$MAP" "$f" 2>/dev/null)
  set -- $stats
  m=${1:-0}; o=${2:-0}; c=${3:-0}; db=${4:-0}; keep=${5:-0}
  total_m=$((total_m + m)); total_o=$((total_o + o)); total_c=$((total_c + c))
  total_db=$((total_db + db))
  if [ "$keep" -eq 0 ]; then
    rm -f "$f" "$OUT"
    empty_rm=$((empty_rm + 1))
  else
    if mv -f "$OUT" "$f" 2>/dev/null; then chmod 0666 "$f"; else rm -f "$OUT"; fi
  fi
done

rm -f "$MAP" "$OUT"
total=$((total_m + total_o + total_c))
echo "[$(date '+%F %T')] trim profiles: dropped=$total (missing=$total_m oob=$total_o cap=$total_c) bytes=$total_db empty_rm=$empty_rm" >> "$LOG"
exit 0
