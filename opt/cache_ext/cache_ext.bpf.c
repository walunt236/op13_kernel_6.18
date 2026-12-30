// SPDX-License-Identifier: GPL-2.0
/*
 * op13_smart_cache (M13): SOSP '25 cache_ext-inspired mobile page-cache policy.
 *
 * Combines:
 *  1. Real-time per-inode sequential stream/scan detector -> immediate EVICT
 *     for video/download/backup/thumbnail scans before they evict app memory.
 *  2. Sliding-window, credit-budgeted refault ghost shield -> protects genuinely
 *     thrashing hot working-set files without spin-locking kswapd on giant files.
 *  3. Foreground top-app UID + coldstart + mapped .so/.odex/EROFS protection.
 *
 * ARM64 PAC rule: every helper is static __always_inline (.text == 0).
 */
#include "vmlinux.h"
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_tracing.h>
#include "cache_ext_shared.h"

char _license[] SEC("license") = "GPL";

#define DECAY_NS		(30ULL * 1000000000ULL)
#define REFAULT_DECAY_NS	(4ULL * 1000000000ULL)
#define REFAULT_ACTIVE_NS	(8ULL * 1000000000ULL)
#define RECLAIM_WIN_NS		(250ULL * 1000000ULL)

struct ce_reclaim_state {
	__u64 last_ns;
	__u64 prev_file_refaults;
	__u64 prev_anon_refaults;
	__u64 win_dfile;
	__u64 win_danon;
};

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(max_entries, 1);
	__type(key, __u32);
	__type(value, struct ce_reclaim_state);
} reclaim_state SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, CE_INODE_MAP_MAX);
	__type(key, struct ce_inode_key);
	__type(value, struct ce_inode_state);
} inode_tbl SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, CE_FG_UID_MAX);
	__type(key, __u32);
	__type(value, __u32);
} fg_uids SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, CE_APPFLOW_MAP_MAX);
	__type(key, struct ce_inode_key);
	__type(value, __u32);
} appflow_inodes SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(max_entries, 1);
	__type(key, __u32);
	__type(value, struct ce_cfg);
} cfg_map SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_PERCPU_ARRAY);
	__uint(max_entries, 1);
	__type(key, __u32);
	__type(value, struct ce_stats);
} stats_map SEC(".maps");

static __always_inline struct ce_stats *get_stats(void)
{
	__u32 zero = 0;

	return bpf_map_lookup_elem(&stats_map, &zero);
}

static __always_inline struct ce_cfg *get_cfg(void)
{
	__u32 zero = 0;

	return bpf_map_lookup_elem(&cfg_map, &zero);
}

SEC("struct_ops/folio_added")
void BPF_PROG(op13_folio_added, const struct cache_ext_folio_ctx *fctx)
{
	struct ce_inode_key key = {
		.ino = fctx->ino,
		.dev = fctx->dev,
		.pad = 0,
	};
	struct ce_stats *st_cnt = get_stats();
	struct ce_inode_state *st;
	__u64 now = bpf_ktime_get_ns();
	__u64 idx = fctx->index;
	__u32 nr = fctx->nr_pages ? fctx->nr_pages : 1;
	__u16 flags = fctx->flags;

	if (st_cnt) {
		st_cnt->added_total++;
		if (flags & CE_F_REFAULT)
			st_cnt->added_refault++;
	}

	st = bpf_map_lookup_elem(&inode_tbl, &key);
	if (!st) {
		struct ce_inode_state init = {
			.last_idx = idx + nr,
			.last_ns = now,
			.refault_win_ns = (flags & CE_F_REFAULT) ? now : 0,
			.seq_run = nr,
			.hits = 1,
			.refaults = (flags & CE_F_REFAULT) ? 1 : 0,
			.protect_credits = (flags & CE_F_REFAULT) ? 4 : 0,
			.pad = 0,
		};
		bpf_map_update_elem(&inode_tbl, &key, &init, BPF_ANY);
		return;
	}

	/* Age out stale streaming / hit history after 30s idle. */
	if (now > st->last_ns && (now - st->last_ns) > DECAY_NS) {
		st->seq_run >>= 2;
		st->hits >>= 1;
	}
	st->last_ns = now;

	/* Sliding 4s refault decay even under continuous activity so stale refaults never stick. */
	if (st->refault_win_ns && now > st->refault_win_ns &&
	    (now - st->refault_win_ns) >= REFAULT_DECAY_NS) {
		st->refaults >>= 1;
		st->protect_credits >>= 1;
		st->refault_win_ns = now;
	}

	if (idx >= st->last_idx && idx <= st->last_idx + 8) {
		__u32 run = st->seq_run + nr;

		st->seq_run = run > 65535 ? 65535 : run;
	} else {
		st->seq_run >>= 1;
		if (st->hits < 65000)
			st->hits++;
	}
	st->last_idx = idx + nr;

	if (flags & CE_F_REFAULT) {
		if (st->refaults < 64)
			st->refaults++;
		if (st->protect_credits < 28)
			st->protect_credits += 4;
		else
			st->protect_credits = 32;
		st->refault_win_ns = now;
	}
}

SEC("struct_ops/folio_evict")
int BPF_PROG(op13_folio_evict, const struct cache_ext_folio_ctx *fctx)
{
	struct ce_inode_key key = {
		.ino = fctx->ino,
		.dev = fctx->dev,
		.pad = 0,
	};
	struct ce_stats *st_cnt = get_stats();
	struct ce_cfg *cfg = get_cfg();
	struct ce_inode_state *st;
	__u32 uid_key;
	__u32 *fg_val;
	__u16 flags = fctx->flags;
	__u32 stream_thresh = cfg ? cfg->stream_thresh : 64;
	__u32 bg_stream_thresh = cfg ? cfg->bg_stream_thresh : 32;
	__u32 refault_shield = cfg ? cfg->refault_shield : 3;
	__u32 hit_shield = cfg ? cfg->hit_shield : 4;
	__u32 large_pages = cfg ? cfg->large_file_pages : 4096;
	__u32 en_protect = cfg ? cfg->enable_protect : 1;
	__u32 en_evict = cfg ? cfg->enable_evict : 1;
	__u32 refault_max_pages = (cfg && cfg->refault_max_pages) ? cfg->refault_max_pages : 32768;
	__u32 min_prio = (cfg && cfg->min_protect_prio) ? cfg->min_protect_prio : 9;
	bool is_fg = false;
	bool is_exec_or_ro = (flags & (CE_F_EXEC | CE_F_EROFS)) != 0;
	bool is_mapped = (flags & CE_F_MAPPED) != 0;

	if (st_cnt)
		st_cnt->evict_total++;

	/* 0. M37 AppFlow (MobiCom '26): protect launch-critical hot-app .odex/.so inodes
	 *    BEFORE cold-large/stream eviction so preloaded/recently-used app code survives
	 *    between launches (yields cleanly under heavy reclaim sc_priority < 6). */
	if (en_protect && fctx->sc_priority >= 6) {
		__u32 *af_val = bpf_map_lookup_elem(&appflow_inodes, &key);

		if (af_val && *af_val) {
			if (st_cnt)
				st_cnt->evict_protect_appflow++;
			return CE_VERDICT_PROTECT;
		}
	}

	uid_key = fctx->inode_uid;
	if (uid_key >= 10000) {
		fg_val = bpf_map_lookup_elem(&fg_uids, &uid_key);
		if (fg_val && *fg_val)
			is_fg = true;
	}

	st = bpf_map_lookup_elem(&inode_tbl, &key);

	/* 1. Streaming / sequential scan pollution: evict immediately (never bypass dirty folios). */
	if (en_evict && !is_exec_or_ro && !is_mapped &&
	    !(flags & CE_F_DIRTY) && (flags & CE_F_F2FS)) {
		__u32 thresh = is_fg ? stream_thresh : bg_stream_thresh;

		if (st && st->seq_run >= thresh && st->refaults == 0) {
			if (st_cnt)
				st_cnt->evict_force_stream++;
			return CE_VERDICT_EVICT;
		}
		if (!is_fg && fctx->file_pages >= large_pages &&
		    (!st || (st->hits <= 1 && st->refaults == 0))) {
			if (st_cnt)
				st_cnt->evict_force_cold_large++;
			return CE_VERDICT_EVICT;
		}
	}

	if (!en_protect)
		goto out_default;

	/* 2. Direct bridge with 0035 coldstart_prefetch during app launch. */
	if (flags & CE_F_COLDSTART) {
		if (st_cnt)
			st_cnt->evict_protect_coldstart++;
		return CE_VERDICT_PROTECT;
	}

	/* 3. Foreground App working set protection (allow down to sc_priority >= 7). */
	if (is_fg && fctx->sc_priority >= 7 &&
	    (is_mapped || (flags & CE_F_EXEC) || (st && st->hits >= 2))) {
		if (st_cnt)
			st_cnt->evict_protect_fg++;
		return CE_VERDICT_PROTECT;
	}

	/* Under medium/heavy reclaim pressure (sc_priority < min_prio), yield to MGLRU instead
	 * of hammering CACHE_EXT_MAX_BATCH_PROTECT and spinning kswapd. */
	if (fctx->sc_priority < min_prio)
		goto out_default;

	/* 4. Credit-budgeted, size-bounded active refault ghost shield (fixes 76% capped storm). */
	if (st && st->refaults >= refault_shield) {
		__u64 now = bpf_ktime_get_ns();
		bool fresh = st->refault_win_ns && now >= st->refault_win_ns &&
			     (now - st->refault_win_ns) <= REFAULT_ACTIVE_NS;

		if (fresh && fctx->file_pages <= refault_max_pages && st->protect_credits > 0) {
			st->protect_credits--;
			if (st_cnt)
				st_cnt->evict_protect_refault++;
			return CE_VERDICT_PROTECT;
		}
		if (!fresh) {
			st->refaults >>= 1;
			st->protect_credits = 0;
		}
		if (st_cnt)
			st_cnt->evict_refault_budget_skip++;
	}

	/* 5. Hot mapped executable / EROFS system & vendor .so/.odex pages. */
	if (is_exec_or_ro && is_mapped &&
	    (fctx->tier >= 1 || fctx->refs >= 1 || (flags & CE_F_WORKINGSET))) {
		if (st_cnt)
			st_cnt->evict_protect_exec++;
		return CE_VERDICT_PROTECT;
	}

	/* 6. High random-access density hot files (SQLite DBs, game indices). */
	if (st && st->hits >= hit_shield && st->seq_run < 16 &&
	    fctx->file_pages <= refault_max_pages) {
		if (st_cnt)
			st_cnt->evict_protect_hot++;
		return CE_VERDICT_PROTECT;
	}

out_default:
	if (st_cnt)
		st_cnt->evict_default++;
	return CE_VERDICT_DEFAULT;
}

SEC("struct_ops/choose_reclaim_type")
int BPF_PROG(op13_choose_reclaim_type, const struct cache_ext_reclaim_ctx *rctx)
{
	struct ce_stats *st_cnt = get_stats();
	struct ce_cfg *cfg = get_cfg();
	__u32 zero = 0;
	struct ce_reclaim_state *rs;
	__u64 now, df, da;

	if (st_cnt)
		st_cnt->reclaim_total++;

	if ((cfg && !cfg->enable_reclaim) || rctx->sc_priority <= 2) {
		if (st_cnt)
			st_cnt->reclaim_default++;
		return CE_RECLAIM_DEFAULT;
	}

	rs = bpf_map_lookup_elem(&reclaim_state, &zero);
	if (!rs) {
		if (st_cnt)
			st_cnt->reclaim_default++;
		return CE_RECLAIM_DEFAULT;
	}

	now = bpf_ktime_get_ns();
	if (!rs->last_ns) {
		rs->last_ns = now;
		rs->prev_file_refaults = rctx->file_refaults;
		rs->prev_anon_refaults = rctx->anon_refaults;
		if (st_cnt)
			st_cnt->reclaim_default++;
		return CE_RECLAIM_DEFAULT;
	}

	if (now > rs->last_ns && (now - rs->last_ns) >= RECLAIM_WIN_NS) {
		__u64 elapsed = now - rs->last_ns;
		__u64 cur_f = rctx->file_refaults;
		__u64 cur_a = rctx->anon_refaults;

		if (elapsed > (RECLAIM_WIN_NS << 1)) {
			/* Idle gap > 500ms: re-baseline without acting on stale cumulative deltas. */
			rs->win_dfile = 0;
			rs->win_danon = 0;
		} else {
			rs->win_dfile = cur_f >= rs->prev_file_refaults
				? (cur_f - rs->prev_file_refaults) : 0;
			rs->win_danon = cur_a >= rs->prev_anon_refaults
				? (cur_a - rs->prev_anon_refaults) : 0;
		}
		rs->prev_file_refaults = cur_f;
		rs->prev_anon_refaults = cur_a;
		rs->last_ns = now;
	}

	df = rs->win_dfile;
	da = rs->win_danon;

	/* File cache thrashing: push cold anon into memcomp/swap in kswapd only. */
	if (!rctx->is_t0 && rctx->swappiness > 60 &&
	    df >= 16 && df > (da << 1) &&
	    rctx->nr_anon_pages >= 16384 &&
	    rctx->nr_anon_pages > (rctx->nr_file_pages >> 1)) {
		if (st_cnt)
			st_cnt->reclaim_anon++;
		return CE_RECLAIM_ANON;
	}

	/* Anon thrashing (memcomp decompress storm): prefer evicting file cache. */
	if (da >= 16 && da > (df << 1) && rctx->nr_file_pages >= 16384) {
		if (st_cnt)
			st_cnt->reclaim_file++;
		return CE_RECLAIM_FILE;
	}

	if (st_cnt)
		st_cnt->reclaim_default++;
	return CE_RECLAIM_DEFAULT;
}

SEC(".struct_ops.link")
struct cache_ext_ops op13_smart_cache = {
	.folio_evict		= (void *)op13_folio_evict,
	.folio_added		= (void *)op13_folio_added,
	.choose_reclaim_type	= (void *)op13_choose_reclaim_type,
	.flags			= 0,
	.name			= "op13_smart_cache",
};
