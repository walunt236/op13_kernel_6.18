/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _CACHE_EXT_SHARED_H
#define _CACHE_EXT_SHARED_H

#ifdef __BPF__
#define CE_U64 __u64
#define CE_U32 __u32
#define CE_U16 __u16
#else
#include <stdint.h>
#define CE_U64 uint64_t
#define CE_U32 uint32_t
#define CE_U16 uint16_t
#endif

#define CE_VERDICT_DEFAULT	0
#define CE_VERDICT_PROTECT	1
#define CE_VERDICT_EVICT	2

#define CE_RECLAIM_DEFAULT	0
#define CE_RECLAIM_FILE		1
#define CE_RECLAIM_ANON		2

#define CE_F_EXEC		(1U << 0)
#define CE_F_MAPPED		(1U << 1)
#define CE_F_WORKINGSET		(1U << 2)
#define CE_F_DIRTY		(1U << 3)
#define CE_F_READAHEAD		(1U << 4)
#define CE_F_REFAULT		(1U << 5)
#define CE_F_EROFS		(1U << 6)
#define CE_F_F2FS		(1U << 7)
#define CE_F_COLDSTART		(1U << 8)

#define CE_INODE_MAP_MAX	8192
#define CE_FG_UID_MAX		64
#define CE_APPFLOW_MAP_MAX	128

#define CE_PIN_DIR		"/sys/fs/bpf/cache_ext"
#define CE_PIN_LINK		"/sys/fs/bpf/cache_ext/link"
#define CE_PIN_CFG		"/sys/fs/bpf/cache_ext/cfg"
#define CE_PIN_FG_UIDS		"/sys/fs/bpf/cache_ext/fg_uids"
#define CE_PIN_APPFLOW		"/sys/fs/bpf/cache_ext/appflow_inodes"
#define CE_PIN_STATS		"/sys/fs/bpf/cache_ext/stats"
#define CE_M13_STATUS_PATH	"/data/adb/chaos/m13_mm.status"

struct ce_inode_key {
	CE_U64 ino;
	CE_U32 dev;
	CE_U32 pad;
};

struct ce_inode_state {
	CE_U64 last_idx;
	CE_U64 last_ns;
	CE_U64 refault_win_ns;
	CE_U32 seq_run;
	CE_U16 hits;
	CE_U16 refaults;
	CE_U16 protect_credits;
	CE_U16 pad;
};

struct ce_cfg {
	CE_U32 stream_thresh;		/* Sequential pages for fg stream eviction (default 64 = 256KB) */
	CE_U32 bg_stream_thresh;	/* Sequential pages for bg stream eviction (default 32 = 128KB) */
	CE_U32 refault_shield;		/* Active refaults to trigger protect (default 3) */
	CE_U32 hit_shield;		/* Random hits to trigger protect (default 4) */
	CE_U32 large_file_pages;	/* Cold bg large file threshold (default 4096 = 16MB) */
	CE_U32 enable_protect;		/* 1 = enable PROTECT verdicts */
	CE_U32 enable_evict;		/* 1 = enable EVICT verdicts */
	CE_U32 enable_reclaim;		/* 1 = enable dynamic anon/file reclaim steering */
	CE_U32 refault_max_pages;	/* Max file size eligible for refault shield (default 16384 = 64MB) */
	CE_U32 min_protect_prio;	/* Min vmscan sc_priority for refault/hot shield (default 9) */
};

struct ce_stats {
	CE_U64 evict_total;
	CE_U64 evict_protect_t0;
	CE_U64 evict_protect_coldstart;
	CE_U64 evict_protect_refault;
	CE_U64 evict_protect_fg;
	CE_U64 evict_protect_exec;
	CE_U64 evict_protect_hot;
	CE_U64 evict_force_stream;
	CE_U64 evict_force_cold_large;
	CE_U64 evict_default;
	CE_U64 added_total;
	CE_U64 added_refault;
	CE_U64 reclaim_total;
	CE_U64 reclaim_file;
	CE_U64 reclaim_anon;
	CE_U64 reclaim_default;
	CE_U64 evict_refault_budget_skip;
	CE_U64 evict_protect_appflow;
};

#endif /* _CACHE_EXT_SHARED_H */
