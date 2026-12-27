// SPDX-License-Identifier: GPL-2.0
/* Thin C FFI bridge for bpftool-generated chaos.skel.h and libbpf helpers. */
#define _GNU_SOURCE
#include <errno.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include <bpf/bpf.h>
#include <bpf/libbpf.h>
#include <scx/common.h>
#include "chaos.h"
#include "chaos.skel.h"
#include "frame_obs.skel.h"

struct chaos_topo_ffi {
	__u32 c0_mask;
	__u32 c1_mask;
	__u32 pack_mask;
	__u32 c0_cap;
	__u32 c1_cap;
	__u32 c0_scale;
	__u32 c0_fmin_perf;
	__u32 c1_fmin_perf;
	__u32 c0_rep_cpu;
	__u32 c1_rep_cpu;
};

_Static_assert(sizeof(struct chaos_cfg) == 108, "chaos_cfg ABI");
_Static_assert(sizeof(struct chaos_gpu_state) == 64, "chaos_gpu_state ABI");
_Static_assert(sizeof(struct chaos_pmu_state) == 56, "chaos_pmu_state ABI");
_Static_assert(sizeof(struct chaos_binder_state) == 40, "chaos_binder_state ABI");
_Static_assert(sizeof(struct chaos_vsync_state) == 40, "chaos_vsync_state ABI");
_Static_assert(sizeof(struct chaos_lock_state) == 40, "chaos_lock_state ABI");
_Static_assert(sizeof(struct chaos_mpc_lut) == 128, "chaos_mpc_lut ABI");
_Static_assert(sizeof(struct chaos_cpu_snap) == 32, "chaos_cpu_snap ABI");
_Static_assert(STAT_NR == 58, "STAT_NR ABI");
_Static_assert(sizeof(struct chaos_stats) == 464, "chaos_stats ABI");
_Static_assert(sizeof(struct chaos_touch_state) == 24, "chaos_touch_state ABI");
_Static_assert(sizeof(struct chaos_topo_ffi) == 40, "chaos_topo ABI");
_Static_assert(sizeof(struct chaos_frame_sample) == 32, "chaos_frame_sample ABI");
_Static_assert(sizeof(struct chaos_frame_hdr) == 96, "chaos_frame_hdr ABI");

extern int chaos_rust_main(int argc, char **argv);

int main(int argc, char **argv)
{
	return chaos_rust_main(argc, argv);
}

static void disable_tp_autoattach(struct chaos_bpf *skel)
{
	struct bpf_program *progs[16] = {
		skel->progs.tp_kgsl_gpubusy_prog,
		skel->progs.tp_kgsl_pwrlevel_prog,
		skel->progs.tp_kgsl_issueibcmds_prog,
		skel->progs.tp_kgsl_waittimestamp_entry_prog,
		skel->progs.tp_kgsl_waittimestamp_exit_prog,
		skel->progs.tp_kgsl_thermal_constraint_prog,
		skel->progs.tp_pmu_sched_switch,
		skel->progs.tp_binder_transaction_prog,
		skel->progs.tp_binder_thread_selected_prog,
		skel->progs.tp_binder_transaction_received_prog,
		skel->progs.tp_binder_wait_for_work_prog,
		skel->progs.tp_drm_vblank_prog,
		skel->progs.tp_lock_contention_begin_prog,
		skel->progs.tp_lock_contention_end_prog,
		skel->progs.tp_sys_enter_futex_prog,
		skel->progs.kp_touch_trigger_prog,
	};

	for (int i = 0; i < 16; i++)
		if (progs[i])
			bpf_program__set_autoattach(progs[i], false);
}

struct chaos_bpf *chaos_ffi_open_load(const struct chaos_topo_ffi *topo, int *err_out)
{
	libbpf_set_strict_mode(LIBBPF_STRICT_ALL);
	struct chaos_bpf *skel = SCX_OPS_OPEN(chaos_ops, chaos_bpf);
	if (!skel) {
		if (err_out)
			*err_out = errno ? errno : EIO;
		return NULL;
	}
	disable_tp_autoattach(skel);
	skel->rodata->topo_c0_mask      = topo->c0_mask;
	skel->rodata->topo_c1_mask      = topo->c1_mask;
	skel->rodata->topo_pack_mask    = topo->pack_mask;
	skel->rodata->topo_c0_cap       = topo->c0_cap;
	skel->rodata->topo_c1_cap       = topo->c1_cap;
	skel->rodata->topo_c0_scale     = topo->c0_scale;
	skel->rodata->topo_c0_fmin_perf = topo->c0_fmin_perf;
	skel->rodata->topo_c1_fmin_perf = topo->c1_fmin_perf;
	skel->rodata->topo_c0_rep_cpu   = topo->c0_rep_cpu;
	skel->rodata->topo_c1_rep_cpu   = topo->c1_rep_cpu;

	UEI_SET_SIZE(skel, chaos_ops, uei);
	if (chaos_bpf__load(skel)) {
		if (err_out)
			*err_out = errno ? errno : EIO;
		chaos_bpf__destroy(skel);
		return NULL;
	}
	if (err_out)
		*err_out = 0;
	return skel;
}

void chaos_ffi_destroy(struct chaos_bpf *skel)
{
	chaos_bpf__destroy(skel);
}

int chaos_ffi_seed_cfg(struct chaos_bpf *skel, const struct chaos_cfg *cfg)
{
	__u32 zero = 0;
	return bpf_map__update_elem(skel->maps.cfg, &zero, sizeof(zero),
				    cfg, sizeof(*cfg), BPF_ANY);
}

struct bpf_link *chaos_ffi_attach_ops(struct chaos_bpf *skel)
{
	return SCX_OPS_ATTACH(skel, chaos_ops, chaos_bpf);
}

int chaos_ffi_link_pin(struct bpf_link *link, const char *path)
{
	return bpf_link__pin(link, path);
}

void chaos_ffi_link_destroy(struct bpf_link *link)
{
	bpf_link__destroy(link);
}

void chaos_ffi_pin_core_maps(struct chaos_bpf *skel)
{
	unlink(CHAOS_PIN_STATS);
	bpf_map__pin(skel->maps.stats, CHAOS_PIN_STATS);
	unlink(CHAOS_PIN_CFG);
	bpf_map__pin(skel->maps.cfg, CHAOS_PIN_CFG);
	unlink(CHAOS_PIN_GPU);
	bpf_map__pin(skel->maps.gpu_state, CHAOS_PIN_GPU);
	unlink(CHAOS_PIN_BINDER);
	bpf_map__pin(skel->maps.binder_state, CHAOS_PIN_BINDER);
	unlink(CHAOS_PIN_VSYNC);
	bpf_map__pin(skel->maps.vsync_state, CHAOS_PIN_VSYNC);
	unlink(CHAOS_PIN_LOCK);
	bpf_map__pin(skel->maps.lock_state, CHAOS_PIN_LOCK);
	unlink(CHAOS_PIN_MPC_LUT);
	bpf_map__pin(skel->maps.mpc_lut, CHAOS_PIN_MPC_LUT);
	unlink(CHAOS_PIN_CPU_SNAP);
	bpf_map__pin(skel->maps.cpu_snap, CHAOS_PIN_CPU_SNAP);
	unlink(CHAOS_PIN_TOUCH);
	bpf_map__pin(skel->maps.touch_state, CHAOS_PIN_TOUCH);
}

int chaos_ffi_attach_gpu(struct chaos_bpf *skel, struct bpf_link **links, bool pin)
{
	struct bpf_program *progs[6] = {
		skel->progs.tp_kgsl_gpubusy_prog,
		skel->progs.tp_kgsl_pwrlevel_prog,
		skel->progs.tp_kgsl_issueibcmds_prog,
		skel->progs.tp_kgsl_waittimestamp_entry_prog,
		skel->progs.tp_kgsl_waittimestamp_exit_prog,
		skel->progs.tp_kgsl_thermal_constraint_prog,
	};
	static const char *const pins[6] = {
		CHAOS_PIN_TP_BUSY, CHAOS_PIN_TP_PWR, CHAOS_PIN_TP_ISSUE,
		CHAOS_PIN_TP_WENT, CHAOS_PIN_TP_WEXIT, CHAOS_PIN_TP_THERM,
	};
	int attached = 0;

	for (int i = 0; i < 6; i++) {
		links[i] = NULL;
		if (!progs[i])
			continue;
		links[i] = bpf_program__attach(progs[i]);
		if (!links[i])
			continue;
		if (pin) {
			unlink(pins[i]);
			if (bpf_link__pin(links[i], pins[i]) != 0)
				fprintf(stderr, "chaos: warn: pin %s failed: %s\n",
					pins[i], strerror(errno));
		}
		attached++;
	}
	return attached;
}

int chaos_ffi_attach_binder(struct chaos_bpf *skel, struct bpf_link **links, bool pin)
{
	struct bpf_program *progs[4] = {
		skel->progs.tp_binder_transaction_prog,
		skel->progs.tp_binder_thread_selected_prog,
		skel->progs.tp_binder_transaction_received_prog,
		skel->progs.tp_binder_wait_for_work_prog,
	};
	static const char *const pins[4] = {
		CHAOS_PIN_TP_BTRANS, CHAOS_PIN_TP_BSEL,
		CHAOS_PIN_TP_BRECV, CHAOS_PIN_TP_BWAIT,
	};
	int attached = 0;

	for (int i = 0; i < 4; i++) {
		links[i] = NULL;
		if (!progs[i])
			continue;
		links[i] = bpf_program__attach(progs[i]);
		if (!links[i])
			continue;
		if (pin) {
			unlink(pins[i]);
			if (bpf_link__pin(links[i], pins[i]) != 0)
				fprintf(stderr, "chaos: warn: pin %s failed: %s\n",
					pins[i], strerror(errno));
		}
		attached++;
	}
	return attached;
}

int chaos_ffi_update_pmu_cpu(struct chaos_bpf *skel, __u32 cpu, int fd_c, int fd_i, int fd_s, int fd_l2)
{
	if (bpf_map__update_elem(skel->maps.pmu_cyc, &cpu, sizeof(cpu), &fd_c, sizeof(fd_c), BPF_ANY) == 0 &&
	    bpf_map__update_elem(skel->maps.pmu_inst, &cpu, sizeof(cpu), &fd_i, sizeof(fd_i), BPF_ANY) == 0 &&
	    bpf_map__update_elem(skel->maps.pmu_stall, &cpu, sizeof(cpu), &fd_s, sizeof(fd_s), BPF_ANY) == 0) {
		if (fd_l2 >= 0)
			(void)bpf_map__update_elem(skel->maps.pmu_l2r, &cpu, sizeof(cpu),
						   &fd_l2, sizeof(fd_l2), BPF_ANY);
		return 0;
	}
	return -1;
}

struct bpf_link *chaos_ffi_attach_pmu(struct chaos_bpf *skel, bool pin)
{
	struct bpf_link *plink = bpf_program__attach(skel->progs.tp_pmu_sched_switch);
	if (pin) {
		if (plink) {
			unlink(CHAOS_PIN_TP_PMU);
			bpf_link__pin(plink, CHAOS_PIN_TP_PMU);
		}
		unlink(CHAOS_PIN_PMU);
		bpf_map__pin(skel->maps.pmu_state, CHAOS_PIN_PMU);
		unlink(CHAOS_PIN_PMU_CYC);
		bpf_map__pin(skel->maps.pmu_cyc, CHAOS_PIN_PMU_CYC);
		unlink(CHAOS_PIN_PMU_INST);
		bpf_map__pin(skel->maps.pmu_inst, CHAOS_PIN_PMU_INST);
		unlink(CHAOS_PIN_PMU_STALL);
		bpf_map__pin(skel->maps.pmu_stall, CHAOS_PIN_PMU_STALL);
		unlink(CHAOS_PIN_PMU_L2R);
		bpf_map__pin(skel->maps.pmu_l2r, CHAOS_PIN_PMU_L2R);
	}
	return plink;
}

struct bpf_link *chaos_ffi_attach_vsync(struct chaos_bpf *skel, bool pin)
{
	struct bpf_link *vlink = bpf_program__attach(skel->progs.tp_drm_vblank_prog);

	if (pin && vlink) {
		unlink(CHAOS_PIN_TP_VBLANK);
		if (bpf_link__pin(vlink, CHAOS_PIN_TP_VBLANK) != 0)
			fprintf(stderr, "chaos: warn: pin %s failed: %s\n",
				CHAOS_PIN_TP_VBLANK, strerror(errno));
	}
	return vlink;
}

struct bpf_link *chaos_ffi_attach_touch(struct chaos_bpf *skel, bool pin)
{
	struct bpf_link *tlink;

	if (!skel->progs.kp_touch_trigger_prog)
		return NULL;
	tlink = bpf_program__attach(skel->progs.kp_touch_trigger_prog);
	if (pin && tlink) {
		unlink(CHAOS_PIN_KP_TOUCH);
		if (bpf_link__pin(tlink, CHAOS_PIN_KP_TOUCH) != 0)
			fprintf(stderr, "chaos: warn: pin %s failed: %s\n",
				CHAOS_PIN_KP_TOUCH, strerror(errno));
	}
	return tlink;
}

int chaos_ffi_attach_lock(struct chaos_bpf *skel, struct bpf_link **links, bool pin)
{
	struct bpf_program *progs[3] = {
		skel->progs.tp_lock_contention_begin_prog,
		skel->progs.tp_lock_contention_end_prog,
		skel->progs.tp_sys_enter_futex_prog,
	};
	static const char *const pins[3] = {
		CHAOS_PIN_TP_LBEG, CHAOS_PIN_TP_LEND, CHAOS_PIN_TP_FUTEX,
	};
	int attached = 0;

	for (int i = 0; i < 3; i++) {
		links[i] = NULL;
		if (!progs[i])
			continue;
		links[i] = bpf_program__attach(progs[i]);
		if (!links[i])
			continue;
		if (pin) {
			unlink(pins[i]);
			if (bpf_link__pin(links[i], pins[i]) != 0)
				fprintf(stderr, "chaos: warn: pin %s failed: %s\n",
					pins[i], strerror(errno));
		}
		attached++;
	}
	return attached;
}

void chaos_ffi_read_states(struct chaos_bpf *skel,
			   struct chaos_gpu_state *gs,
			   struct chaos_pmu_state *ps,
			   struct chaos_binder_state *bs,
			   struct chaos_vsync_state *vs,
			   struct chaos_lock_state *ls)
{
	__u32 zero = 0;
	bpf_map__lookup_elem(skel->maps.gpu_state, &zero, sizeof(zero), gs, sizeof(*gs), 0);
	bpf_map__lookup_elem(skel->maps.pmu_state, &zero, sizeof(zero), ps, sizeof(*ps), 0);
	bpf_map__lookup_elem(skel->maps.binder_state, &zero, sizeof(zero), bs, sizeof(*bs), 0);
	bpf_map__lookup_elem(skel->maps.vsync_state, &zero, sizeof(zero), vs, sizeof(*vs), 0);
	bpf_map__lookup_elem(skel->maps.lock_state, &zero, sizeof(zero), ls, sizeof(*ls), 0);
}

int chaos_ffi_obj_get(const char *path)
{
	return bpf_obj_get(path);
}

int chaos_ffi_map_lookup(int fd, const void *key, void *val)
{
	return bpf_map_lookup_elem(fd, key, val);
}

/* Prefix-safe lookup for pinned maps that may come from an earlier chaos boot. */
int chaos_ffi_map_lookup_compat(int fd, const void *key, void *val, __u32 val_sz)
{
	struct bpf_map_info info = {};
	__u32 len = sizeof(info);

	if (bpf_obj_get_info_by_fd(fd, &info, &len) != 0 ||
	    info.value_size == 0 || info.value_size > val_sz)
		return -1;
	memset(val, 0, val_sz);
	return bpf_map_lookup_elem(fd, key, val);
}

/* Stride-safe per-CPU stats aggregation compatible across STAT_NR bumps. */
int chaos_ffi_stats_sum_compat(int fd, __u64 *sums, __u32 nr_stats)
{
	struct bpf_map_info info = {};
	__u32 len = sizeof(info), zero = 0;
	int ncpus = libbpf_num_possible_cpus();
	__u32 stride, copy_n;
	__u8 *buf;
	int rc;

	if (ncpus <= 0 || ncpus > 64)
		ncpus = CHAOS_NR_CPUS;
	if (bpf_obj_get_info_by_fd(fd, &info, &len) != 0 || info.value_size < 8)
		return -1;
	stride = (info.value_size + 7U) & ~7U;
	buf = calloc((size_t)ncpus, stride);
	if (!buf)
		return -1;
	rc = bpf_map_lookup_elem(fd, &zero, buf);
	if (rc == 0) {
		copy_n = info.value_size / sizeof(__u64);
		if (copy_n > nr_stats)
			copy_n = nr_stats;
		memset(sums, 0, (size_t)nr_stats * sizeof(__u64));
		for (int c = 0; c < ncpus; c++) {
			const __u64 *row = (const __u64 *)(buf + (size_t)c * stride);
			for (__u32 i = 0; i < copy_n; i++)
				sums[i] += row[i];
		}
	}
	free(buf);
	return rc;
}

int chaos_ffi_map_update(int fd, const void *key, const void *val)
{
	return bpf_map_update_elem(fd, key, val, BPF_ANY);
}

int chaos_ffi_num_possible_cpus(void)
{
	return libbpf_num_possible_cpus();
}

struct chaos_frame_obs_handle {
	struct frame_obs_bpf *skel;
	struct bpf_link *links[5];
};

/* Standalone M12 frame observer attached by `chaos guard` / `chaos verify` (zero scx detach). */
void *chaos_ffi_frame_open_attach(bool pin_maps, int *attached_out)
{
	struct chaos_frame_obs_handle *h;
	struct bpf_program *progs[5];
	int attached = 0;

	if (attached_out)
		*attached_out = 0;
	h = calloc(1, sizeof(*h));
	if (!h)
		return NULL;
	h->skel = frame_obs_bpf__open_and_load();
	if (!h->skel) {
		free(h);
		return NULL;
	}
	progs[0] = h->skel->progs.tp_frame_queued_prog;
	progs[1] = h->skel->progs.tp_frame_submitted_prog;
	progs[2] = h->skel->progs.tp_frame_done_prog;
	progs[3] = h->skel->progs.tp_frame_sde_underrun_prog;
	progs[4] = h->skel->progs.tp_frame_sde_calc_crtc_prog;
	for (int i = 0; i < 5; i++) {
		if (!progs[i])
			continue;
		h->links[i] = bpf_program__attach(progs[i]);
		if (h->links[i])
			attached++;
	}
	if (pin_maps) {
		unlink(CHAOS_PIN_FRAME_HDR);
		bpf_map__pin(h->skel->maps.frame_hdr, CHAOS_PIN_FRAME_HDR);
		unlink(CHAOS_PIN_FRAME_RING);
		bpf_map__pin(h->skel->maps.frame_ring, CHAOS_PIN_FRAME_RING);
	}
	if (attached_out)
		*attached_out = attached;
	return h;
}

void chaos_ffi_frame_detach(void *handle)
{
	struct chaos_frame_obs_handle *h = handle;

	if (!h)
		return;
	for (int i = 0; i < 5; i++)
		if (h->links[i])
			bpf_link__destroy(h->links[i]);
	if (h->skel)
		frame_obs_bpf__destroy(h->skel);
	free(h);
}

int chaos_ffi_frame_read_hdr(void *handle, struct chaos_frame_hdr *out)
{
	struct chaos_frame_obs_handle *h = handle;
	__u32 zero = 0;

	if (!h || !h->skel || !out)
		return -1;
	return bpf_map__lookup_elem(h->skel->maps.frame_hdr, &zero, sizeof(zero),
				    out, sizeof(*out), 0);
}

int chaos_ffi_frame_read_slot(void *handle, __u32 idx, struct chaos_frame_sample *out)
{
	struct chaos_frame_obs_handle *h = handle;
	__u32 k = idx & (CHAOS_FRAME_RING_SIZE - 1U);

	if (!h || !h->skel || !out)
		return -1;
	return bpf_map__lookup_elem(h->skel->maps.frame_ring, &k, sizeof(k),
				    out, sizeof(*out), 0);
}
