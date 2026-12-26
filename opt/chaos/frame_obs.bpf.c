// SPDX-License-Identifier: GPL-2.0
/*
 * frame_obs.bpf.c - Standalone zero-.text CO-RE frame-time observer for M12.
 *
 * Attached independently by `chaos guard` without touching pinned sched_ext
 * struct_ops (zero reboot / zero walt.c:2968 detach risk).
 *
 * Hooks verified on SM8750 Adreno 830 HWSCHED (adreno_hwsched.c):
 *   1. tp/kgsl/adreno_cmdbatch_queued : captures KGSL_CMDBATCH_END_OF_FRAME (0x100),
 *      rejects MARKER (0x2) / SYNC (0x400), tracks 4-deep pipelined submits per ctx.
 *   2. tp/kgsl/adreno_cmdbatch_done   : always fires in adreno_hwsched_retire_cmdobj();
 *      matches (ctx_id, timestamp) -> exact gpu_e2e_us + present-to-present dt_us.
 *   3. tp/sde/sde_encoder_underrun    : real hardware display underrun counter.
 */

#include "vmlinux.h"
#include <bpf/bpf_helpers.h>
#include "chaos.h"

char _license[] SEC("license") = "GPL";

#define KGSL_FLAG_MARKER	0x00000002U
#define KGSL_FLAG_EOF		0x00000100U
#define KGSL_FLAG_SYNC		0x00000400U
#define FRAME_CTX_SLOTS		64U
#define FRAME_PEND_DEPTH	4U
#define FRAME_DT_MIN_US		3500U	/* >285 fps duplicate/split-EOF artifact */
#define FRAME_DT_MAX_US		100000U	/* <10 fps static-screen / pause gap */

struct tp_obs_cmdbatch_queued {
	u64 pad0;
	u32 id;
	u32 timestamp;
	u32 queued;
	u32 flags;
	u32 prio;
};

struct tp_obs_cmdbatch_submitted {
	u64 pad0;
	u32 id;
	u32 timestamp;
	s32 inflight;
	u32 flags;
};

struct tp_obs_cmdbatch_done {
	u64 pad0;
	u32 id;
	u32 prio;
	u32 timestamp;
};

struct tp_obs_sde_underrun {
	u64 pad0;
	u32 enc_id;
	u32 underrun_cnt;
};

struct tp_obs_sde_calc_crtc {
	u64 pad0;
	u32 crtc;
};

struct frame_ctx_slot {
	u32 ctx_id;
	u32 tgid;
	u32 is_comp;
	u32 pend_head;
	u64 last_done_ns;
	u32 pend_ts[FRAME_PEND_DEPTH];
	u64 pend_submit_ns[FRAME_PEND_DEPTH];
};

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(max_entries, 1);
	__type(key, u32);
	__type(value, struct chaos_frame_hdr);
} frame_hdr SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(max_entries, CHAOS_FRAME_RING_SIZE);
	__type(key, u32);
	__type(value, struct chaos_frame_sample);
} frame_ring SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(max_entries, FRAME_CTX_SLOTS);
	__type(key, u32);
	__type(value, struct frame_ctx_slot);
} frame_ctxs SEC(".maps");

static __always_inline u32 comm_is_compositor(void)
{
	char comm[16] = {};

	if (bpf_get_current_comm(comm, sizeof(comm)) != 0)
		return 0;
	/* surfaceflinger */
	if (comm[0] == 's' && comm[1] == 'u' && comm[2] == 'r' &&
	    comm[3] == 'f' && comm[7] == 'f')
		return 1;
	/* RenderEngine (distinct from app RenderThread: comm[6] == 'E' vs 'T') */
	if (comm[0] == 'R' && comm[1] == 'e' && comm[2] == 'n' &&
	    comm[3] == 'd' && comm[6] == 'E' && comm[7] == 'n')
		return 1;
	/* composer / hwcomposer */
	if ((comm[0] == 'c' && comm[1] == 'o' && comm[2] == 'm' &&
	     comm[3] == 'p' && comm[4] == 'o') ||
	    (comm[0] == 'h' && comm[1] == 'w' && comm[2] == 'c' &&
	     comm[3] == 'o' && comm[4] == 'm'))
		return 1;
	return 0;
}

SEC("tp/kgsl/adreno_cmdbatch_queued")
int tp_frame_queued_prog(struct tp_obs_cmdbatch_queued *ctx)
{
	u32 zero = 0;
	struct chaos_frame_hdr *hdr = bpf_map_lookup_elem(&frame_hdr, &zero);
	u32 flags = ctx->flags;
	u32 slot_k, p;
	struct frame_ctx_slot *slot;
	u64 now;

	if (!hdr)
		return 0;
	if (flags & (KGSL_FLAG_MARKER | KGSL_FLAG_SYNC)) {
		__sync_fetch_and_add(&hdr->rej_marker_sync, 1);
		return 0;
	}
	if (!(flags & KGSL_FLAG_EOF)) {
		__sync_fetch_and_add(&hdr->rej_non_eof, 1);
		/* Track active Vulkan/non-EOF app tgid so sde_perf_calc_crtc attributes the game. */
		if (!comm_is_compositor()) {
			hdr->last_vk_tgid = (u32)(bpf_get_current_pid_tgid() >> 32);
			hdr->last_vk_ts_ns = bpf_ktime_get_ns();
		}
		return 0;
	}

	slot_k = ctx->id & (FRAME_CTX_SLOTS - 1U);
	slot = bpf_map_lookup_elem(&frame_ctxs, &slot_k);
	if (!slot)
		return 0;

	now = bpf_ktime_get_ns();
	if (slot->ctx_id != ctx->id) {
		slot->ctx_id = ctx->id;
		slot->last_done_ns = 0;
		slot->pend_head = 0;
		#pragma unroll
		for (u32 i = 0; i < FRAME_PEND_DEPTH; i++) {
			slot->pend_submit_ns[i] = 0;
			slot->pend_ts[i] = 0;
		}
	}
	slot->tgid = (u32)(bpf_get_current_pid_tgid() >> 32);
	slot->is_comp = comm_is_compositor();

	p = slot->pend_head & (FRAME_PEND_DEPTH - 1U);
	slot->pend_head = p + 1U;
	/* Clear submit_ns before rewriting pair so concurrent retire never reads torn match. */
	slot->pend_submit_ns[p] = 0;
	asm volatile("" ::: "memory");
	slot->pend_ts[p] = ctx->timestamp;
	asm volatile("" ::: "memory");
	slot->pend_submit_ns[p] = now;
	__sync_fetch_and_add(&hdr->eof_queued, 1);
	return 0;
}

SEC("tp/kgsl/adreno_cmdbatch_submitted")
int tp_frame_submitted_prog(struct tp_obs_cmdbatch_submitted *ctx)
{
	u32 slot_k = ctx->id & (FRAME_CTX_SLOTS - 1U);
	struct frame_ctx_slot *slot = bpf_map_lookup_elem(&frame_ctxs, &slot_k);
	u64 now;

	if (!slot || slot->ctx_id != ctx->id)
		return 0;
	if (!(ctx->flags & KGSL_FLAG_EOF) || (ctx->flags & (KGSL_FLAG_MARKER | KGSL_FLAG_SYNC)))
		return 0;

	/* Refine submit_ns from ioctl-queue time to actual HW ringbuffer dispatch time
	 * (excludes input-fence / VSYNC wait so gpu_e2e_us reflects real GPU execution). */
	now = bpf_ktime_get_ns();
	#pragma unroll
	for (u32 i = 0; i < FRAME_PEND_DEPTH; i++) {
		if (slot->pend_submit_ns[i] && slot->pend_ts[i] == ctx->timestamp) {
			slot->pend_submit_ns[i] = now;
			break;
		}
	}
	return 0;
}

SEC("tp/kgsl/adreno_cmdbatch_done")
int tp_frame_done_prog(struct tp_obs_cmdbatch_done *ctx)
{
	u32 zero = 0;
	struct chaos_frame_hdr *hdr = bpf_map_lookup_elem(&frame_hdr, &zero);
	u32 slot_k = ctx->id & (FRAME_CTX_SLOTS - 1U);
	struct frame_ctx_slot *slot = bpf_map_lookup_elem(&frame_ctxs, &slot_k);
	u64 submit_ns = 0, now, prev_done;
	u32 gpu_e2e_us, dt_us = 0, valid_dt = 0;
	u64 seq;
	u32 ridx;
	struct chaos_frame_sample *s;

	if (!hdr || !slot || slot->ctx_id != ctx->id)
		return 0;

	#pragma unroll
	for (u32 i = 0; i < FRAME_PEND_DEPTH; i++) {
		u64 sns = slot->pend_submit_ns[i];
		if (sns && slot->pend_ts[i] == ctx->timestamp) {
			submit_ns = sns;
			slot->pend_submit_ns[i] = 0;
			break;
		}
	}
	if (!submit_ns)
		return 0;

	now = bpf_ktime_get_ns();
	__sync_fetch_and_add(&hdr->eof_done, 1);

	if (now > submit_ns) {
		u64 diff_us = (now - submit_ns) / 1000ULL;
		gpu_e2e_us = diff_us > 100000ULL ? 100000U : (u32)diff_us;
		if (gpu_e2e_us < 50U)
			gpu_e2e_us = 50U;
	} else {
		gpu_e2e_us = 50U;
	}

	prev_done = slot->last_done_ns;
	if (!prev_done || now <= prev_done) {
		slot->last_done_ns = now;
		return 0;
	}
	{
		u64 d_us = (now - prev_done) / 1000ULL;
		if (d_us < FRAME_DT_MIN_US) {
			__sync_fetch_and_add(&hdr->rej_dup_eof, 1);
			return 0;
		}
		if (d_us > FRAME_DT_MAX_US) {
			/* Static screen / pause / app switch gap: re-anchor cleanly, no jank! */
			slot->last_done_ns = now;
			__sync_fetch_and_add(&hdr->rej_gap_pause, 1);
			return 0;
		}
		dt_us = (u32)d_us;
		valid_dt = 1U;
	}
	slot->last_done_ns = now;

	seq = __sync_fetch_and_add(&hdr->write_idx, 1) + 1ULL;
	ridx = (u32)((seq - 1ULL) & (CHAOS_FRAME_RING_SIZE - 1U));
	s = bpf_map_lookup_elem(&frame_ring, &ridx);
	if (!s)
		return 0;

	/* Seqlock-style publish: write payload first, then commit monotonic seq last. */
	s->done_ns = now;
	s->dt_us = dt_us;
	s->gpu_e2e_us = gpu_e2e_us;
	s->ctx_id = ctx->id;
	s->tgid_flags = (slot->tgid & 0x00ffffffU) |
			((slot->is_comp & 1U) << 24) |
			(valid_dt << 25);
	asm volatile("" ::: "memory");
	s->seq = seq;
	return 0;
}

SEC("tp/sde/sde_encoder_underrun")
int tp_frame_sde_underrun_prog(struct tp_obs_sde_underrun *ctx)
{
	u32 zero = 0;
	struct chaos_frame_hdr *hdr = bpf_map_lookup_elem(&frame_hdr, &zero);

	if (hdr)
		__sync_fetch_and_add(&hdr->sde_underruns, 1);
	return 0;
}

/* Universal hardware display-commit fallback: fires 1:1 on EVERY presented panel frame
 * (covers UE4/Unity Vulkan games that omit KGSL EOF 0x100 + HW video playback overlays). */
SEC("tp/sde/sde_perf_calc_crtc")
int tp_frame_sde_calc_crtc_prog(struct tp_obs_sde_calc_crtc *ctx)
{
	u32 zero = 0;
	struct chaos_frame_hdr *hdr = bpf_map_lookup_elem(&frame_hdr, &zero);
	u64 now, prev, seq;
	u32 dt_us, ridx, tgid = 0;
	struct chaos_frame_sample *s;

	if (!hdr)
		return 0;
	now = bpf_ktime_get_ns();
	prev = hdr->last_crtc_ns;
	hdr->last_crtc_ns = now;
	__sync_fetch_and_add(&hdr->sde_commits, 1);
	if (!prev || now <= prev)
		return 0;

	{
		u64 d_us = (now - prev) / 1000ULL;
		if (d_us < FRAME_DT_MIN_US)
			return 0;
		if (d_us > FRAME_DT_MAX_US) {
			__sync_fetch_and_add(&hdr->rej_gap_pause, 1);
			return 0;
		}
		dt_us = (u32)d_us;
	}
	if (hdr->last_vk_tgid && now > hdr->last_vk_ts_ns &&
	    (now - hdr->last_vk_ts_ns) < 300000000ULL)
		tgid = hdr->last_vk_tgid;

	seq = __sync_fetch_and_add(&hdr->write_idx, 1) + 1ULL;
	ridx = (u32)((seq - 1ULL) & (CHAOS_FRAME_RING_SIZE - 1U));
	s = bpf_map_lookup_elem(&frame_ring, &ridx);
	if (!s)
		return 0;

	s->done_ns = now;
	s->dt_us = dt_us;
	s->gpu_e2e_us = 0;
	s->ctx_id = 0xffff0000U | (ctx->crtc & 0xffffU);
	/* bit 25 = valid_dt, bit 26 = is_sde_crtc universal present source */
	s->tgid_flags = (tgid & 0x00ffffffU) | (1U << 25) | (1U << 26);
	asm volatile("" ::: "memory");
	s->seq = seq;
	return 0;
}
