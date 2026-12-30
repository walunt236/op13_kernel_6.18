/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _CHAOS_VRS_SHM_H
#define _CHAOS_VRS_SHM_H

#include <stdint.h>

#define CHAOS_VRS_MAGIC		0x43565253U /* "CVRS" */
#define CHAOS_VRS_VER		1U
#define CHAOS_VRS_SHM_PATH	"/data/local/debug/vulkan/chaos_vrs.shm"

#define CHAOS_VRS_MODE_1X1	0U
#define CHAOS_VRS_MODE_2X1	1U
#define CHAOS_VRS_MODE_2X2	2U

#define CHAOS_VRS_F_ENABLE	(1U << 0)
#define CHAOS_VRS_F_AUTO	(1U << 1)
#define CHAOS_VRS_F_FORCE_ALL	(1U << 2)
#define CHAOS_VRS_F_FP16	(1U << 3)

/* Exact 64-byte lockless cacheline-aligned IPC block between chaos guard (M12)
 * and libVkLayer_chaos_vrs.so (M14). */
struct chaos_vrs_shm {
	uint32_t magic;
	uint32_t version;
	uint32_t target_mode;		/* 0=1x1, 1=2x1, 2=2x2 (written by chaos guard) */
	uint32_t flags;			/* CHAOS_VRS_F_* */
	uint64_t update_ns;		/* CLOCK_MONOTONIC ns of last guard update */
	uint32_t pareto_trim_pct;	/* 0..100 */
	uint32_t gpu_busy_pct;		/* 0..100 */
	uint32_t skin_c_x10;		/* skin temp * 10 */
	uint32_t jank_pct_x10;		/* jank% * 10 */
	uint64_t layer_frames;		/* present/submit frames observed by Vulkan layer */
	uint64_t layer_vrs_binds;	/* 3D depth pipeline binds receiving VRS != 1x1 */
	uint64_t layer_ui_1x1;		/* 2D/UI/shadow pipeline binds preserved at 1x1 */
};

_Static_assert(sizeof(struct chaos_vrs_shm) == 64, "chaos_vrs_shm must be 64 bytes");

#endif /* _CHAOS_VRS_SHM_H */
