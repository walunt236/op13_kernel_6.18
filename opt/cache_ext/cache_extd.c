// SPDX-License-Identifier: GPL-2.0
/*
 * cache_extd (M13): Autonomous Memory & Compaction Engine for SM8750.
 *
 * 1. Attaches op13_smart_cache BPF struct_ops policy to MGLRU and syncs
 *    foreground top-app UIDs at adaptive cadence (1s screen-on / 4s screen-off).
 * 2. Closed-loop fragmentation & compaction guard: reads /proc/pagetypeinfo
 *    (Movable order-4 64KB blocks), /proc/vmstat (compact_fail, kcompactd scan,
 *    allocstall_normal), and 64kB mTHP fallback ratio; demotes hugepages-64kB
 *    to madvise + throttles compaction_proactiveness=0 under fragmentation to
 *    eliminate kcompactd scan storms, while keeping non-CONTPTE 16kB mTHP
 *    disabled (CounterPoint Oryon-1 proof: 16kB gives 0% TLB coalescing and
 *    starves order-9 2MB blocks needed by M35 Huge-Text).
 */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#include <bpf/bpf.h>
#include <bpf/libbpf.h>
#include "cache_ext_shared.h"
#include "cache_ext.skel.h"

#define PATH_MTHP16_EN		"/sys/kernel/mm/transparent_hugepage/hugepages-16kB/enabled"
#define PATH_MTHP64_EN		"/sys/kernel/mm/transparent_hugepage/hugepages-64kB/enabled"
#define PATH_MTHP64_ALLOC	"/sys/kernel/mm/transparent_hugepage/hugepages-64kB/stats/anon_fault_alloc"
#define PATH_MTHP64_FALLBACK	"/sys/kernel/mm/transparent_hugepage/hugepages-64kB/stats/anon_fault_fallback"
#define PATH_COMPACT_PROACT	"/proc/sys/vm/compaction_proactiveness"
#define PATH_WM_BOOST		"/proc/sys/vm/watermark_boost_factor"
#define PATH_BACKLIGHT		"/sys/class/backlight/panel0-backlight/brightness"

static volatile sig_atomic_t g_stop;

static void on_sig(int sig)
{
	(void)sig;
	g_stop = 1;
}

static uint64_t mono_ms(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (uint64_t)ts.tv_sec * 1000ULL + (uint64_t)ts.tv_nsec / 1000000ULL;
}

static void read_small_file(const char *path, char *out, size_t sz)
{
	FILE *f = fopen(path, "r");

	out[0] = '\0';
	if (!f)
		return;
	if (fgets(out, (int)sz, f)) {
		size_t n = strlen(out);
		while (n > 0 && (out[n - 1] == '\n' || out[n - 1] == '\r'))
			out[--n] = '\0';
	}
	fclose(f);
}

static uint64_t read_u64_file(const char *path)
{
	char buf[64];

	read_small_file(path, buf, sizeof(buf));
	return buf[0] ? strtoull(buf, NULL, 10) : 0;
}

static void write_str_file(const char *path, const char *val)
{
	FILE *f = fopen(path, "w");

	if (!f)
		return;
	fputs(val, f);
	fputc('\n', f);
	fclose(f);
}

static bool screen_is_on(void)
{
	return read_u64_file(PATH_BACKLIGHT) > 0;
}

static int read_pid_uid(int pid, uint32_t *uid_out)
{
	char path[64], line[128];
	FILE *f;

	snprintf(path, sizeof(path), "/proc/%d/status", pid);
	f = fopen(path, "r");
	if (!f)
		return -1;
	while (fgets(line, sizeof(line), f)) {
		unsigned int u = 0;

		if (strncmp(line, "Uid:", 4) == 0 && sscanf(line + 4, "%u", &u) == 1) {
			fclose(f);
			*uid_out = (uint32_t)u;
			return 0;
		}
	}
	fclose(f);
	return -1;
}

static void sync_top_app_uids(int map_fd, uint32_t *prev_uids, int *prev_cnt)
{
	static const char *const paths[] = {
		"/dev/cpuset/top-app/cgroup.procs",
		"/sys/fs/cgroup/top-app/cgroup.procs",
		"/dev/stune/top-app/cgroup.procs",
	};
	uint32_t cur_uids[CE_FG_UID_MAX];
	int cur_cnt = 0;
	FILE *f = NULL;

	for (size_t i = 0; i < sizeof(paths) / sizeof(paths[0]); i++) {
		f = fopen(paths[i], "r");
		if (f)
			break;
	}
	if (!f)
		return;

	char line[64];
	while (fgets(line, sizeof(line), f) && cur_cnt < CE_FG_UID_MAX) {
		int pid = atoi(line);
		uint32_t uid = 0;

		if (pid <= 0 || read_pid_uid(pid, &uid) != 0 || uid < 10000)
			continue;

		bool dup = false;
		for (int j = 0; j < cur_cnt; j++) {
			if (cur_uids[j] == uid) {
				dup = true;
				break;
			}
		}
		if (!dup)
			cur_uids[cur_cnt++] = uid;
	}
	fclose(f);

	bool changed = (cur_cnt != *prev_cnt);
	if (!changed) {
		for (int i = 0; i < cur_cnt; i++) {
			bool found = false;
			for (int j = 0; j < *prev_cnt; j++) {
				if (cur_uids[i] == prev_uids[j]) {
					found = true;
					break;
				}
			}
			if (!found) {
				changed = true;
				break;
			}
		}
	}

	for (int i = 0; i < *prev_cnt; i++) {
		bool keep = false;
		for (int j = 0; j < cur_cnt; j++) {
			if (prev_uids[i] == cur_uids[j]) {
				keep = true;
				break;
			}
		}
		if (!keep)
			bpf_map_delete_elem(map_fd, &prev_uids[i]);
	}

	uint32_t val = 1;
	for (int j = 0; j < cur_cnt; j++)
		bpf_map_update_elem(map_fd, &cur_uids[j], &val, BPF_ANY);

	if (changed) {
		/* M19 v2.0: push live top-app UIDs into ARM64 ce_evict JIT stub (harmless no-op on v1). */
		char sbuf[144];
		int pos = snprintf(sbuf, sizeof(sbuf), "ce_fg");
		int lim = cur_cnt < 8 ? cur_cnt : 8;
		for (int j = 0; j < lim && pos > 0 && (size_t)pos < sizeof(sbuf) - 16; j++)
			pos += snprintf(sbuf + pos, sizeof(sbuf) - (size_t)pos, " %u", cur_uids[j]);
		write_str_file("/proc/chaos_synth", sbuf);
	}

	memcpy(prev_uids, cur_uids, (size_t)cur_cnt * sizeof(uint32_t));
	*prev_cnt = cur_cnt;
}

/* M13 closed-loop fragmentation & compaction governor state. */
struct m13_mm_gov {
	bool inited;
	bool stressed;
	uint64_t last_eval_ms;
	uint64_t stress_until_ms;
	uint64_t prev_compact_fail;
	uint64_t prev_compact_scan;
	uint64_t prev_allocstall;
	uint64_t prev_64k_alloc;
	uint64_t prev_64k_fb;
	uint64_t demotions;
	uint64_t promotions;
};

static void read_movable_orders(uint32_t *order2_out, uint32_t *order4_out)
{
	FILE *f = fopen("/proc/pagetypeinfo", "r");
	char line[256];
	uint64_t sum_o2 = 0, sum_o4_equiv = 0;

	*order2_out = 0;
	*order4_out = 0;
	if (!f)
		return;
	while (fgets(line, sizeof(line), f)) {
		char *p = strstr(line, "type      Movable");

		if (!p)
			p = strstr(line, "type Movable");
		if (p) {
			unsigned long o[11] = { 0 };
			int n = 0;

			p = strstr(p, "Movable");
			if (!p)
				continue;
			p += 7;
			/* Linux 6.18 /proc/pagetypeinfo prints ">100000" when free count exceeds 100k. */
			while (*p && n < 11) {
				while (*p == ' ' || *p == '\t')
					p++;
				if (!*p || *p == '\n')
					break;
				if (*p == '>')
					p++;
				char *end = NULL;
				unsigned long v = strtoul(p, &end, 10);
				if (end == p)
					break;
				o[n++] = v;
				p = end;
			}
			if (n >= 5) {
				sum_o2 += o[2];
				for (int k = 4; k < n && k <= 10; k++)
					sum_o4_equiv += ((uint64_t)o[k]) << (k - 4);
			}
		}
	}
	fclose(f);
	*order2_out = sum_o2 > UINT32_MAX ? UINT32_MAX : (uint32_t)sum_o2;
	*order4_out = sum_o4_equiv > UINT32_MAX ? UINT32_MAX : (uint32_t)sum_o4_equiv;
}

static void read_vmstat_mm(uint64_t *cfail, uint64_t *cscan, uint64_t *astall)
{
	FILE *f = fopen("/proc/vmstat", "r");
	char line[128];

	*cfail = 0;
	*cscan = 0;
	*astall = 0;
	if (!f)
		return;
	while (fgets(line, sizeof(line), f)) {
		if (strncmp(line, "compact_fail ", 13) == 0)
			*cfail = strtoull(line + 13, NULL, 10);
		else if (strncmp(line, "compact_daemon_free_scanned ", 28) == 0)
			*cscan = strtoull(line + 28, NULL, 10);
		else if (strncmp(line, "allocstall_normal ", 18) == 0)
			*astall = strtoull(line + 18, NULL, 10);
	}
	fclose(f);
}

static void m13_apply_mm_mode(bool stressed)
{
	/* CounterPoint Oryon-1: keep non-CONT_PTE 16kB disabled to protect order-9 2MB blocks. */
	write_str_file(PATH_MTHP16_EN, "never");
	if (stressed) {
		write_str_file(PATH_MTHP64_EN, "madvise");
		write_str_file(PATH_COMPACT_PROACT, "0");
		write_str_file(PATH_WM_BOOST, "0");
	} else {
		write_str_file(PATH_MTHP64_EN, "always");
		write_str_file(PATH_COMPACT_PROACT, "5");
		write_str_file(PATH_WM_BOOST, "0");
	}
}

static void m13_step_mm_gov(struct m13_mm_gov *g, bool force_now)
{
	uint64_t now = mono_ms();

	if (!force_now && g->inited && now - g->last_eval_ms < 2000ULL)
		return;

	uint32_t mov_o2 = 0, mov_o4 = 0;
	uint64_t cfail = 0, cscan = 0, astall = 0;
	uint64_t a64 = read_u64_file(PATH_MTHP64_ALLOC);
	uint64_t f64 = read_u64_file(PATH_MTHP64_FALLBACK);

	/* NEVER scan /proc/pagetypeinfo in the periodic daemon loop: on 16GB SM8750 it
	 * holds global zone->lock IRQ-off for ~58ms (7x 120Hz frames) every 2s just to
	 * log unused telemetry. Only read it on explicit --once / --status diagnostics. */
	if (force_now)
		read_movable_orders(&mov_o2, &mov_o4);
	read_vmstat_mm(&cfail, &cscan, &astall);

	uint64_t d_cfail = g->inited && cfail >= g->prev_compact_fail ? (cfail - g->prev_compact_fail) : 0;
	uint64_t d_cscan = g->inited && cscan >= g->prev_compact_scan ? (cscan - g->prev_compact_scan) : 0;
	uint64_t d_astall = g->inited && astall >= g->prev_allocstall ? (astall - g->prev_allocstall) : 0;
	uint64_t d_a64 = g->inited && a64 >= g->prev_64k_alloc ? (a64 - g->prev_64k_alloc) : 0;
	uint64_t d_f64 = g->inited && f64 >= g->prev_64k_fb ? (f64 - g->prev_64k_fb) : 0;
	uint64_t d_64tot = d_a64 + d_f64;

	bool fb_high = d_64tot >= 16 && (d_f64 * 100ULL >= d_64tot * 8ULL);
	bool fb_low = d_64tot == 0 || (d_f64 * 100ULL < d_64tot * 4ULL);
	/* Trigger STRESSED strictly on real compaction/allocation/fallback stress.
	 * Transient mov_o2/mov_o4 dips under 16kB=always with zero stalls are normal
	 * buddy turnover and must NOT disable proactive compaction (which self-deadlocks). */
	bool bad = (d_cfail > 0) || (d_cscan > 16384ULL) || (d_astall > 0) || fb_high;

	if (!g->inited) {
		g->stressed = false;
		g->stress_until_ms = 0;
		m13_apply_mm_mode(false);
		g->inited = true;
	} else if (bad) {
		if (!g->stressed) {
			g->stressed = true;
			g->demotions++;
			m13_apply_mm_mode(true);
		}
		g->stress_until_ms = now + 60000ULL;
	} else if (g->stressed && now >= g->stress_until_ms && fb_low) {
		g->stressed = false;
		g->promotions++;
		m13_apply_mm_mode(false);
	}

	g->last_eval_ms = now;
	g->prev_compact_fail = cfail;
	g->prev_compact_scan = cscan;
	g->prev_allocstall = astall;
	g->prev_64k_alloc = a64;
	g->prev_64k_fb = f64;

	mkdir("/data/adb/chaos", 0755);
	FILE *sf = fopen(CE_M13_STATUS_PATH ".tmp", "w");
	if (sf) {
		fprintf(sf,
			"state=%s mov_o2=%u mov_o4=%u 64k=%s proact=%u d_cfail=%llu d_cscan=%llu d_astall=%llu demote=%llu promote=%llu\n",
			g->stressed ? "STRESSED" : "HEALTHY",
			mov_o2, mov_o4,
			g->stressed ? "madvise" : "always",
			g->stressed ? 0U : 5U,
			(unsigned long long)d_cfail,
			(unsigned long long)d_cscan,
			(unsigned long long)d_astall,
			(unsigned long long)g->demotions,
			(unsigned long long)g->promotions);
		fclose(sf);
		rename(CE_M13_STATUS_PATH ".tmp", CE_M13_STATUS_PATH);
	}
}

static void print_status(void)
{
	FILE *f = fopen("/proc/cache_ext", "r");
	char buf[512];

	if (f) {
		printf("=== /proc/cache_ext ===\n");
		while (fgets(buf, sizeof(buf), f))
			fputs(buf, stdout);
		fclose(f);
	} else {
		printf("/proc/cache_ext unavailable (%s)\n", strerror(errno));
	}

	char m13[256];
	read_small_file(CE_M13_STATUS_PATH, m13, sizeof(m13));
	if (m13[0])
		printf("=== M13 Memory Autonomy ===\n%s\n", m13);

	char corder[32], en64[64], alloc64[32], fb64[32], proact[32];
	read_small_file("/proc/sys/vm/compact_target_order", corder, sizeof(corder));
	read_small_file(PATH_COMPACT_PROACT, proact, sizeof(proact));
	read_small_file(PATH_MTHP64_EN, en64, sizeof(en64));
	read_small_file(PATH_MTHP64_ALLOC, alloc64, sizeof(alloc64));
	read_small_file(PATH_MTHP64_FALLBACK, fb64, sizeof(fb64));
	if (corder[0] || en64[0]) {
		printf("=== CONTPTE 64KB mTHP ===\n"
		       "compact_target_order=%s proact=%s hugepages-64kB=%s alloc=%s fallback=%s\n",
		       corder[0] ? corder : "?", proact[0] ? proact : "?",
		       en64[0] ? en64 : "?",
		       alloc64[0] ? alloc64 : "0", fb64[0] ? fb64 : "0");
	}

	int sfd = bpf_obj_get(CE_PIN_STATS);
	if (sfd < 0)
		return;

	int ncpus = libbpf_num_possible_cpus();
	if (ncpus <= 0) {
		close(sfd);
		return;
	}
	struct ce_stats *percpu = calloc((size_t)ncpus, sizeof(*percpu));
	struct ce_stats sum = { 0 };
	uint32_t zero = 0;

	if (percpu && bpf_map_lookup_elem(sfd, &zero, percpu) == 0) {
		for (int i = 0; i < ncpus; i++) {
			sum.evict_total += percpu[i].evict_total;
			sum.evict_protect_t0 += percpu[i].evict_protect_t0;
			sum.evict_protect_coldstart += percpu[i].evict_protect_coldstart;
			sum.evict_protect_refault += percpu[i].evict_protect_refault;
			sum.evict_protect_fg += percpu[i].evict_protect_fg;
			sum.evict_protect_exec += percpu[i].evict_protect_exec;
			sum.evict_protect_hot += percpu[i].evict_protect_hot;
			sum.evict_force_stream += percpu[i].evict_force_stream;
			sum.evict_force_cold_large += percpu[i].evict_force_cold_large;
			sum.evict_default += percpu[i].evict_default;
			sum.added_total += percpu[i].added_total;
			sum.added_refault += percpu[i].added_refault;
			sum.reclaim_total += percpu[i].reclaim_total;
			sum.reclaim_file += percpu[i].reclaim_file;
			sum.reclaim_anon += percpu[i].reclaim_anon;
			sum.reclaim_default += percpu[i].reclaim_default;
			sum.evict_refault_budget_skip += percpu[i].evict_refault_budget_skip;
		}
		printf("=== BPF policy breakdown ===\n"
		       "evict_total=%llu default=%llu refault_budget_skip=%llu\n"
		       "protect: t0=%llu coldstart=%llu refault=%llu fg=%llu exec=%llu hot=%llu\n"
		       "evict:   stream=%llu cold_large=%llu\n"
		       "added:   total=%llu refault=%llu\n"
		       "reclaim: total=%llu file=%llu anon=%llu default=%llu\n",
		       (unsigned long long)sum.evict_total,
		       (unsigned long long)sum.evict_default,
		       (unsigned long long)sum.evict_refault_budget_skip,
		       (unsigned long long)sum.evict_protect_t0,
		       (unsigned long long)sum.evict_protect_coldstart,
		       (unsigned long long)sum.evict_protect_refault,
		       (unsigned long long)sum.evict_protect_fg,
		       (unsigned long long)sum.evict_protect_exec,
		       (unsigned long long)sum.evict_protect_hot,
		       (unsigned long long)sum.evict_force_stream,
		       (unsigned long long)sum.evict_force_cold_large,
		       (unsigned long long)sum.added_total,
		       (unsigned long long)sum.added_refault,
		       (unsigned long long)sum.reclaim_total,
		       (unsigned long long)sum.reclaim_file,
		       (unsigned long long)sum.reclaim_anon,
		       (unsigned long long)sum.reclaim_default);
	}
	free(percpu);
	close(sfd);
}

static void cleanup_pins(void)
{
	unlink(CE_PIN_LINK);
	unlink(CE_PIN_CFG);
	unlink(CE_PIN_FG_UIDS);
	unlink(CE_PIN_STATS);
}

int main(int argc, char **argv)
{
	bool once = false;

	for (int i = 1; i < argc; i++) {
		if (strcmp(argv[i], "--status") == 0) {
			print_status();
			return 0;
		}
		if (strcmp(argv[i], "--once") == 0)
			once = true;
	}

	signal(SIGINT, on_sig);
	signal(SIGTERM, on_sig);

	libbpf_set_strict_mode(LIBBPF_STRICT_ALL);
	struct cache_ext_bpf *skel = cache_ext_bpf__open_and_load();
	if (!skel) {
		fprintf(stderr, "cache_extd: open_and_load failed: %s\n", strerror(errno));
		return 1;
	}

	struct ce_cfg cfg = {
		.stream_thresh = 64,
		.bg_stream_thresh = 32,
		.refault_shield = 3,
		.hit_shield = 4,
		.large_file_pages = 4096,
		.enable_protect = 1,
		.enable_evict = 1,
		.enable_reclaim = 1,
		.refault_max_pages = 16384,
		.min_protect_prio = 9,
	};
	uint32_t zero = 0;
	if (bpf_map__update_elem(skel->maps.cfg_map, &zero, sizeof(zero),
				 &cfg, sizeof(cfg), BPF_ANY) != 0) {
		fprintf(stderr, "cache_extd: seed cfg failed: %s\n", strerror(errno));
		cache_ext_bpf__destroy(skel);
		return 1;
	}

	struct bpf_link *link = bpf_map__attach_struct_ops(skel->maps.op13_smart_cache);
	if (!link) {
		fprintf(stderr, "cache_extd: attach_struct_ops failed: %s\n", strerror(errno));
		cache_ext_bpf__destroy(skel);
		return 1;
	}

	mkdir(CE_PIN_DIR, 0755);
	cleanup_pins();
	bpf_link__pin(link, CE_PIN_LINK);
	bpf_map__pin(skel->maps.cfg_map, CE_PIN_CFG);
	bpf_map__pin(skel->maps.fg_uids, CE_PIN_FG_UIDS);
	bpf_map__pin(skel->maps.stats_map, CE_PIN_STATS);

	fprintf(stderr, "cache_extd (M13): attached op13_smart_cache (pid=%d)\n", getpid());

	uint32_t prev_uids[CE_FG_UID_MAX] = { 0 };
	int prev_cnt = 0;
	int fg_fd = bpf_map__fd(skel->maps.fg_uids);
	struct m13_mm_gov mm_gov = { 0 };

	while (!g_stop) {
		bool scr_on = screen_is_on();

		sync_top_app_uids(fg_fd, prev_uids, &prev_cnt);
		m13_step_mm_gov(&mm_gov, once);
		if (once) {
			print_status();
			break;
		}
		/* Adaptive cadence: 1s screen-on / 4s screen-off (4x-16x fewer wakeups). */
		usleep(scr_on ? 1000000U : 4000000U);
	}

	cleanup_pins();
	bpf_link__destroy(link);
	cache_ext_bpf__destroy(skel);
	fprintf(stderr, "cache_extd (M13): detached cleanly\n");
	return 0;
}
