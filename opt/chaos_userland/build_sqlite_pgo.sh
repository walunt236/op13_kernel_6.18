#!/usr/bin/env bash
# Two-stage LLVM 22 IR-PGO + Full-LTO + ExtTSP + Oryon-1 builder for Android libsqlite.so (3.51.0 + AOSP android_sqlite).
set -euo pipefail

DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$DIR/env.sh"

ADB="${ADB:-/mnt/c/WINDOWS/system32/adb.exe}"
SER="${ADB_SERIAL:-}"
ADB_CMD=("$ADB")
[ -n "$SER" ] && ADB_CMD+=(-s "$SER")
adb_run() { "${ADB_CMD[@]}" "$@" < /dev/null; }

SQ="$USERLAND_OUT/src/sqlite"
OUT="$USERLAND_OUT/out_libs"
STOCK="$USERLAND_OUT/stock_libs"
PGO_DIR="$USERLAND_OUT/pgo"
CHECK="$DIR/check_abi.py"
PGO_RT="-Wl,-u,__llvm_profile_runtime -l:libclang_rt.profile-aarch64-android.a"
mkdir -p "$OUT" "$PGO_DIR" "$USERLAND_OUT/pgo_libs" "$USERLAND_OUT/obj_sqlite"

PATCHED_C="$USERLAND_OUT/obj_sqlite/sqlite3_android_patched.c"
python3 - "$SQ/sqlite-amalgamation-3510000/sqlite3.c" "$PATCHED_C" << 'PY'
import sys
from pathlib import Path

src = Path(sys.argv[1]).read_text()

# 1. Include <android/fdsan.h>
t1 = "#ifdef HAVE_UTIME\n# include <utime.h>\n#endif"
r1 = "#if defined(__BIONIC__)\n# include <android/fdsan.h>\n#endif\n\n" + t1
assert src.count(t1) == 1, "hunk 1 mismatch"
src = src.replace(t1, r1, 1)

# 2. Tag opened fd with ANDROID_FDSAN_OWNER_TYPE_SQLITE in robust_open()
t2 = "#if defined(FD_CLOEXEC) && (!defined(O_CLOEXEC) || O_CLOEXEC==0)\n    osFcntl(fd, F_SETFD, osFcntl(fd, F_GETFD, 0) | FD_CLOEXEC);\n#endif\n  }\n  return fd;"
r2 = (
    "#if defined(FD_CLOEXEC) && (!defined(O_CLOEXEC) || O_CLOEXEC==0)\n"
    "    osFcntl(fd, F_SETFD, osFcntl(fd, F_GETFD, 0) | FD_CLOEXEC);\n"
    "#endif\n"
    "#if defined(__BIONIC__) && __ANDROID_API__ >= __ANDROID_API_Q__\n"
    "    uint64_t tag = android_fdsan_create_owner_tag(ANDROID_FDSAN_OWNER_TYPE_SQLITE, fd);\n"
    "    android_fdsan_exchange_owner_tag(fd, 0, tag);\n"
    "#endif\n"
    "  }\n"
    "  return fd;"
)
assert src.count(t2) == 1, "hunk 2 mismatch"
src = src.replace(t2, r2, 1)

# 3. Close tagged fd via android_fdsan_close_with_tag in robust_close()
t3 = "static void robust_close(unixFile *pFile, int h, int lineno){\n  if( osClose(h) ){"
r3 = (
    "static void robust_close(unixFile *pFile, int h, int lineno){\n"
    "#if defined(__BIONIC__) && __ANDROID_API__ >= __ANDROID_API_Q__\n"
    "  uint64_t tag = android_fdsan_create_owner_tag(ANDROID_FDSAN_OWNER_TYPE_SQLITE, h);\n"
    "  if( android_fdsan_close_with_tag(h, tag) ){\n"
    "#else\n"
    "  if( osClose(h) ){\n"
    "#endif"
)
assert src.count(t3) == 1, "hunk 3 mismatch"
src = src.replace(t3, r3, 1)

# 4. Disable fts3_tokenizer on Android & add fts1/fts2 backward aliases
t4 = '   && SQLITE_OK==(rc=sqlite3Fts3InitHashTable(db,&pHash->hash,"fts3_tokenizer"))'
r4 = '#ifndef ANDROID\n' + t4 + '\n#endif'
assert src.count(t4) == 1, "hunk 4 mismatch"
src = src.replace(t4, r4, 1)

t5 = '    rc = sqlite3_create_module_v2(\n        db, "fts3", &fts3Module, (void *)pHash, hashDestroy\n    );'
r5 = (
    t5 + '\n'
    '#ifdef SQLITE_ENABLE_FTS3_BACKWARDS\n'
    '    if( rc==SQLITE_OK ){\n'
    '      pHash->nRef++;\n'
    '      rc = sqlite3_create_module_v2(db, "fts1", &fts3Module, (void *)pHash, hashDestroy);\n'
    '    }\n'
    '    if( rc==SQLITE_OK ){\n'
    '      pHash->nRef++;\n'
    '      rc = sqlite3_create_module_v2(db, "fts2", &fts3Module, (void *)pHash, hashDestroy);\n'
    '    }\n'
    '#endif'
)
assert src.count(t5) == 1, "hunk 5 mismatch"
src = src.replace(t5, r5, 1)

Path(sys.argv[2]).write_text(src)
print("[sqlite] patched sqlite3.c 3.51.0 with Android fdsan + FTS3 flags OK")
PY

SQLITE_DEFS=(
  -DANDROID -DNDEBUG=1 -DHAVE_USLEEP=1 -DSQLITE_HAVE_ISNAN
  -DSQLITE_DEFAULT_JOURNAL_SIZE_LIMIT=1048576
  -DSQLITE_DEFAULT_MMAP_SIZE=33554432
  -DSQLITE_MAX_MMAP_SIZE=134217728
  -DSQLITE_DEFAULT_MEMSTATUS=0
  -DSQLITE_USE_ALLOCA
  -DSQLITE_LIKE_DOESNT_MATCH_BLOBS
  -DSQLITE_THREADSAFE=2 -DSQLITE_TEMP_STORE=3
  -DSQLITE_POWERSAFE_OVERWRITE=1 -DSQLITE_DEFAULT_FILE_FORMAT=4
  -DSQLITE_DEFAULT_AUTOVACUUM=1 -DSQLITE_ENABLE_DBSTAT_VTAB
  -DSQLITE_ENABLE_MEMORY_MANAGEMENT=1 -DSQLITE_ENABLE_FTS3
  -DSQLITE_ENABLE_FTS3_BACKWARDS -DSQLITE_ENABLE_FTS4
  -DSQLITE_OMIT_BUILTIN_TEST -DSQLITE_OMIT_COMPILEOPTION_DIAGS
  -DSQLITE_OMIT_LOAD_EXTENSION -DSQLITE_DEFAULT_FILE_PERMISSIONS=0600
  -DSQLITE_SECURE_DELETE -DSQLITE_ENABLE_BATCH_ATOMIC_WRITE
  -DBIONIC_IOCTL_NO_SIGNEDNESS_OVERLOAD -DSQLITE_DEFAULT_LEGACY_ALTER_TABLE
  -DSQLITE_ALLOW_ROWID_IN_VIEW -DSQLITE_ENABLE_BYTECODE_VTAB
  -DSQLITE_ENABLE_COLUMN_METADATA -DSQLITE_ENABLE_ICU
  -DUSE_PREAD64 -Dfdatasync=fdatasync -DHAVE_MALLOC_H=1
  -U_FORTIFY_SOURCE
)
SQLITE_INCS=(
  -I"$SQ/sqlite-amalgamation-3510000"
  -I"$SQ/android"
  -I"$SQ/icu_inc"
  -I"$SQ/log_inc"
)
SQLITE_LINK_LIBS=(
  -L"$SQ/sys_stubs" -landroidicu -llog $ORYON_LIBS
)

build_sqlite() {
  local mode="$1" prof="$2"
  local cf="$ORYON_CFLAGS" lf="$ORYON_LDFLAGS" dst="$OUT"
  if [ "$mode" = "gen" ]; then
    cf="$cf -fprofile-generate"
    lf="$lf $PGO_RT"
    dst="$USERLAND_OUT/pgo_libs"
  else
    cf="$cf $ORYON_LTO_CFLAGS -fprofile-use=$prof"
    lf="$lf $ORYON_LTO_LDFLAGS"
    dst="$OUT"
  fi
  local B="$USERLAND_OUT/obj_sqlite/$mode"
  rm -rf "$B"; mkdir -p "$B"
  $CC $cf "${SQLITE_DEFS[@]}" "${SQLITE_INCS[@]}" -Wno-unused-parameter -c "$PATCHED_C" -o "$B/sqlite3.o"
  for cpp in sqlite3_android.cpp PhoneNumberUtils.cpp OldPhoneNumberUtils.cpp; do
    $CXX $cf -std=c++17 -fno-exceptions -fno-rtti -fno-threadsafe-statics \
      "${SQLITE_DEFS[@]}" "${SQLITE_INCS[@]}" -Wno-unused-function -Wno-unused-variable \
      -c "$SQ/android/$cpp" -o "$B/${cpp%.cpp}.o"
  done
  $CXX $lf -shared -Wl,-soname,libsqlite.so "$B"/*.o "${SQLITE_LINK_LIBS[@]}" -o "$dst/libsqlite.so"
  if [ "$mode" = "use" ]; then
    $STRIP --strip-unneeded "$dst/libsqlite.so"
    python3 "$CHECK" "$STOCK/libsqlite.so" "$dst/libsqlite.so"
  fi
}

# Build realistic Android daily-use SQLite benchmark binary
BENCH="$USERLAND_OUT/obj_sqlite/bench_sqlite"
cat > "$USERLAND_OUT/obj_sqlite/bench_sqlite.c" << 'C'
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <dlfcn.h>
#include <sqlite3.h>

static double now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1000.0 + ts.tv_nsec / 1e6;
}

int main(int argc, char **argv) {
    const char *lib = argc > 1 ? argv[1] : "/system/lib64/libsqlite.so";
    void *h = dlopen(lib, RTLD_NOW);
    if (!h) { fprintf(stderr, "dlopen(%s) failed: %s\n", lib, dlerror()); return 1; }

    int (*s_open)(const char*, sqlite3**) = dlsym(h, "sqlite3_open");
    int (*s_close)(sqlite3*) = dlsym(h, "sqlite3_close");
    int (*s_exec)(sqlite3*, const char*, int(*)(void*,int,char**,char**), void*, char**) = dlsym(h, "sqlite3_exec");
    int (*s_prep)(sqlite3*, const char*, int, sqlite3_stmt**, const char**) = dlsym(h, "sqlite3_prepare_v2");
    int (*s_step)(sqlite3_stmt*) = dlsym(h, "sqlite3_step");
    int (*s_reset)(sqlite3_stmt*) = dlsym(h, "sqlite3_reset");
    int (*s_fin)(sqlite3_stmt*) = dlsym(h, "sqlite3_finalize");
    int (*s_bi)(sqlite3_stmt*, int, int) = dlsym(h, "sqlite3_bind_int");
    int (*s_bt)(sqlite3_stmt*, int, const char*, int, void(*)(void*)) = dlsym(h, "sqlite3_bind_text");
    int (*s_ci)(sqlite3_stmt*, int) = dlsym(h, "sqlite3_column_int");
    int (*reg_and)(sqlite3*, int) = dlsym(h, "register_android_functions");
    const char *(*s_ver)(void) = dlsym(h, "sqlite3_libversion");

    sqlite3 *db = NULL;
    if (s_open(":memory:", &db) != SQLITE_OK) return 2;
    int reg_rc = reg_and ? reg_and(db, 0) : -1;

    s_exec(db, "PRAGMA temp_store=MEMORY; PRAGMA cache_size=-16000;", NULL, NULL, NULL);
    s_exec(db, "CREATE TABLE msgs(id INTEGER PRIMARY KEY, chat_id INT, sender INT, ts INT, body TEXT, flags INT);"
               "CREATE INDEX idx_chat_ts ON msgs(chat_id, ts DESC);"
               "CREATE TABLE chats(chat_id INTEGER PRIMARY KEY, title TEXT, unread INT);"
               "CREATE VIRTUAL TABLE fts_msgs USING fts4(body);", NULL, NULL, NULL);

    /* 1. Bulk insert (simulating app sync / chat load) */
    double t0 = now_ms();
    s_exec(db, "BEGIN;", NULL, NULL, NULL);
    sqlite3_stmt *st = NULL, *st_c = NULL, *st_f = NULL;
    s_prep(db, "INSERT INTO chats VALUES(?, ?, ?);", -1, &st_c, NULL);
    for (int c = 1; c <= 200; c++) {
        char buf[64]; snprintf(buf, sizeof(buf), "Chat Group %d Daily Message", c);
        s_bi(st_c, 1, c); s_bt(st_c, 2, buf, -1, SQLITE_TRANSIENT); s_bi(st_c, 3, c % 15);
        s_step(st_c); s_reset(st_c);
    }
    s_fin(st_c);

    s_prep(db, "INSERT INTO msgs VALUES(?, ?, ?, ?, ?, ?);", -1, &st, NULL);
    s_prep(db, "INSERT INTO fts_msgs VALUES(?);", -1, &st_f, NULL);
    const char *samples[4] = {
        "Hello OnePlus 13 SM8750 smooth scrolling chat message alpha beta gamma",
        "Android 17 ColorOS SQLite VDBE query performance test delta epsilon",
        "Photo video sticker cache entry media store index lookup zeta eta",
        "Notification sync timeline feed item update record theta iota kappa"
    };
    for (int i = 1; i <= 40000; i++) {
        char body[160];
        snprintf(body, sizeof(body), "%s #%d user_%d", samples[i & 3], i, i % 97);
        s_bi(st, 1, i); s_bi(st, 2, (i % 200) + 1); s_bi(st, 3, i % 500);
        s_bi(st, 4, 1700000000 + i * 7); s_bt(st, 5, body, -1, SQLITE_TRANSIENT); s_bi(st, 6, i & 7);
        s_step(st); s_reset(st);
        if ((i & 7) == 0) { s_bt(st_f, 1, body, -1, SQLITE_TRANSIENT); s_step(st_f); s_reset(st_f); }
    }
    s_fin(st); s_fin(st_f);
    s_exec(db, "COMMIT;", NULL, NULL, NULL);
    double t1 = now_ms();

    /* 2. Indexed point & range lookups (chat list scrolling) */
    s_prep(db, "SELECT m.id, m.body, c.title FROM msgs m JOIN chats c ON m.chat_id=c.chat_id WHERE m.chat_id=? ORDER BY m.ts DESC LIMIT 20;", -1, &st, NULL);
    long sum = 0;
    for (int q = 0; q < 4000; q++) {
        s_bi(st, 1, (q % 200) + 1);
        while (s_step(st) == SQLITE_ROW) sum += s_ci(st, 0);
        s_reset(st);
    }
    s_fin(st);
    double t2 = now_ms();

    /* 3. Aggregation + GROUP BY + LIKE scan + FTS4 + Android PHONE_NUMBER_COMPARE */
    s_prep(db, "SELECT chat_id, COUNT(*), SUM(flags) FROM msgs WHERE flags >= ? GROUP BY chat_id ORDER BY COUNT(*) DESC LIMIT 20;", -1, &st, NULL);
    for (int q = 0; q < 40; q++) {
        s_bi(st, 1, q & 3);
        while (s_step(st) == SQLITE_ROW) sum += s_ci(st, 1);
        s_reset(st);
    }
    s_fin(st);

    s_prep(db, "SELECT COUNT(*) FROM fts_msgs WHERE body MATCH ?;", -1, &st, NULL);
    const char *terms[4] = {"OnePlus", "SQLite", "Media", "timeline"};
    for (int q = 0; q < 400; q++) {
        s_bt(st, 1, terms[q & 3], -1, SQLITE_STATIC);
        if (s_step(st) == SQLITE_ROW) sum += s_ci(st, 0);
        s_reset(st);
    }
    s_fin(st);

    s_prep(db, "SELECT PHONE_NUMBER_COMPARE('+8613800138000', '138-0013-8000');", -1, &st, NULL);
    int ph_ok = (s_step(st) == SQLITE_ROW) ? s_ci(st, 0) : -9;
    s_fin(st);
    double t3 = now_ms();

    printf("  SQLITE(%s) ins=%.1fms join=%.1fms agg_fts=%.1fms total=%.1fms reg=%d ph=%d sum=%ld\n",
           s_ver ? s_ver() : "?", t1 - t0, t2 - t1, t3 - t2, t3 - t0, reg_rc, ph_ok, sum);
    s_close(db);
    dlclose(h);
    return 0;
}
C
$CC $ORYON_CFLAGS $ORYON_LDFLAGS -I"$SQ/sqlite-amalgamation-3510000" "$USERLAND_OUT/obj_sqlite/bench_sqlite.c" $ORYON_LIBS -o "$BENCH"

echo "=== STAGE 1: BUILD PGO-INSTRUMENTED libsqlite.so (3.51.0) ==="
build_sqlite gen ""

echo "=== STAGE 1.5: COLLECT REAL SM8750 SQLITE IR-PGO PROFILE ==="
WIN_TMP=/mnt/d/_ul_sq_pgo
rm -rf "$WIN_TMP"; mkdir -p "$WIN_TMP"
cp "$BENCH" "$USERLAND_OUT/pgo_libs/libsqlite.so" "$WIN_TMP/"
adb_run shell "rm -rf /data/local/tmp/ul_sq && mkdir -p /data/local/tmp/ul_sq"
adb_run push "D:/_ul_sq_pgo/bench_sqlite" /data/local/tmp/ul_sq/bench_sqlite >/dev/null 2>&1
adb_run push "D:/_ul_sq_pgo/libsqlite.so" /data/local/tmp/ul_sq/libsqlite.so >/dev/null 2>&1
adb_run shell "chmod 0755 /data/local/tmp/ul_sq/bench_sqlite && LD_LIBRARY_PATH=/apex/com.android.i18n/lib64:/system/lib64 LLVM_PROFILE_FILE=/data/local/tmp/ul_sq/sqlite_%m.profraw /data/local/tmp/ul_sq/bench_sqlite /data/local/tmp/ul_sq/libsqlite.so && chmod 0644 /data/local/tmp/ul_sq/*.profraw" 2>&1 | tr -d '\r'
rm -f "$PGO_DIR"/sqlite_*.profraw "$PGO_DIR/sqlite.profdata"
for rf in $(adb_run shell "ls /data/local/tmp/ul_sq/*.profraw" 2>/dev/null | tr -d '\r'); do
  bn=$(basename "$rf")
  adb_run pull "$rf" "D:/_ul_sq_pgo/$bn" >/dev/null 2>&1
  mv -f "$WIN_TMP/$bn" "$PGO_DIR/$bn"
done
adb_run shell "rm -rf /data/local/tmp/ul_sq" >/dev/null 2>&1
rm -rf "$WIN_TMP"
$PROFDATA merge -o "$PGO_DIR/sqlite.profdata" "$PGO_DIR"/sqlite_*.profraw
$PROFDATA show "$PGO_DIR/sqlite.profdata" | head -n 8

echo "=== STAGE 2: BUILD FINAL ORYON-1 + IR-PGO + FULL-LTO + EXTTSP libsqlite.so ==="
build_sqlite use "$PGO_DIR/sqlite.profdata"

echo "=== STAGE 3: PINNED-CORE ABBA BENCHMARK (Prime cpu6 + Perf cpu2) ==="
WIN_TMP=/mnt/d/_ul_sq_b
rm -rf "$WIN_TMP"; mkdir -p "$WIN_TMP"
cp "$BENCH" "$OUT/libsqlite.so" "$WIN_TMP/"
adb_run shell "rm -rf /data/local/tmp/ul_sq2 && mkdir -p /data/local/tmp/ul_sq2"
adb_run push "D:/_ul_sq_b/bench_sqlite" /data/local/tmp/ul_sq2/bench_sqlite >/dev/null 2>&1
adb_run push "D:/_ul_sq_b/libsqlite.so" /data/local/tmp/ul_sq2/libsqlite.so >/dev/null 2>&1
rm -rf "$WIN_TMP"
adb_run shell "
chmod 0755 /data/local/tmp/ul_sq2/bench_sqlite
LP=/apex/com.android.i18n/lib64:/system/lib64
echo '=== SQLITE PINNED PRIME CPU6 (0x40, ABBA) ==='
LD_LIBRARY_PATH=\$LP taskset 40 /data/local/tmp/ul_sq2/bench_sqlite /system/lib64/libsqlite.so
LD_LIBRARY_PATH=\$LP taskset 40 /data/local/tmp/ul_sq2/bench_sqlite /data/local/tmp/ul_sq2/libsqlite.so
LD_LIBRARY_PATH=\$LP taskset 40 /data/local/tmp/ul_sq2/bench_sqlite /data/local/tmp/ul_sq2/libsqlite.so
LD_LIBRARY_PATH=\$LP taskset 40 /data/local/tmp/ul_sq2/bench_sqlite /system/lib64/libsqlite.so
echo '=== SQLITE PINNED PERF CPU2 (0x04, ABBA) ==='
LD_LIBRARY_PATH=\$LP taskset 04 /data/local/tmp/ul_sq2/bench_sqlite /system/lib64/libsqlite.so
LD_LIBRARY_PATH=\$LP taskset 04 /data/local/tmp/ul_sq2/bench_sqlite /data/local/tmp/ul_sq2/libsqlite.so
LD_LIBRARY_PATH=\$LP taskset 04 /data/local/tmp/ul_sq2/bench_sqlite /data/local/tmp/ul_sq2/libsqlite.so
LD_LIBRARY_PATH=\$LP taskset 04 /data/local/tmp/ul_sq2/bench_sqlite /system/lib64/libsqlite.so
rm -rf /data/local/tmp/ul_sq2
" 2>&1 | tr -d '\r'
