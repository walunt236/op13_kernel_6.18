/* Thin C FFI bridge between libbpf/chaos_xray.skel.h and Rust userspace. */
#include <errno.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <bpf/bpf.h>
#include <bpf/libbpf.h>

#include "xray.h"
#include "chaos_xray.skel.h"

_Static_assert(sizeof(struct xray_cfg) == 32, "xray_cfg ABI mismatch");
_Static_assert(sizeof(struct xray_event) == 128, "xray_event ABI mismatch");
_Static_assert(sizeof(struct xray_proc_stat) == 64, "xray_proc_stat ABI mismatch");
_Static_assert(sizeof(struct xray_ws_key) == 32, "xray_ws_key ABI mismatch");
_Static_assert(sizeof(struct xray_ws_stat) == 16, "xray_ws_stat ABI mismatch");
_Static_assert(sizeof(struct xray_global_stats) == 136, "xray_global_stats ABI mismatch");

extern int xray_rust_main(int argc, char **argv);

int main(int argc, char **argv)
{
	return xray_rust_main(argc, argv);
}

static int silent_libbpf_print(enum libbpf_print_level level, const char *fmt, va_list args)
{
	if (level == LIBBPF_WARN)
		return vfprintf(stderr, fmt, args);
	return 0;
}

struct xray_handle {
	struct chaos_xray_bpf *skel;
	struct ring_buffer *rb;
	struct bpf_link *links[32];
	int nr_links;
	int attached;
	int total;
	void (*cb)(void *ctx, const struct xray_event *ev);
	void *cb_ctx;
};

static int rb_sample_cb(void *ctx, void *data, size_t size)
{
	struct xray_handle *h = ctx;
	if (h && h->cb && size >= sizeof(struct xray_event))
		h->cb(h->cb_ctx, (const struct xray_event *)data);
	return 0;
}

static const char *const LIBGUI_PATH = "/system/lib64/libgui.so";
static const char *const LIBGUI_SYMS[] = {
	"_ZN7android19BufferQueueProducer11queueBufferEiRKNS_22IGraphicBufferProducer16QueueBufferInputEPNS1_17QueueBufferOutputE",
	"_ZN7android7Surface15queueBufferImplERKNS_2spINS_13GraphicBufferEEERKNS1_INS_5FenceEEEPKNS_23SurfaceQueueBufferInputEPNS_24SurfaceQueueBufferOutputE",
	"_ZN7android7Surface16hook_queueBufferEP13ANativeWindowP19ANativeWindowBufferi",
	"_ZN7android7Surface11queueBufferEP19ANativeWindowBufferi",
};

void xray_ffi_close(struct xray_handle *h);

struct xray_handle *xray_ffi_open(const struct xray_cfg *cfg,
				  void (*cb)(void *, const struct xray_event *),
				  void *cb_ctx, int *out_attached, int *out_total,
				  int *out_uprobe)
{
	libbpf_set_print(silent_libbpf_print);
	struct xray_handle *h = calloc(1, sizeof(*h));
	if (!h)
		return NULL;
	h->cb = cb;
	h->cb_ctx = cb_ctx;

	h->skel = chaos_xray_bpf__open_and_load();
	if (!h->skel) {
		free(h);
		return NULL;
	}

	uint32_t zero = 0;
	if (cfg)
		bpf_map_update_elem(bpf_map__fd(h->skel->maps.cfg_map), &zero, cfg, BPF_ANY);

	/* Seed current GPU clock so early events never show gpu=0MHz before first pwrlevel change. */
	FILE *gf = fopen("/sys/class/kgsl/kgsl-3d0/clock_mhz", "r");
	if (gf) {
		unsigned int mhz = 0;
		if (fscanf(gf, "%u", &mhz) == 1 && mhz > 0) {
			struct xray_global_stats init_st = {};
			init_st.gpu_freq_mhz = mhz;
			bpf_map_update_elem(bpf_map__fd(h->skel->maps.stats_map), &zero, &init_st, BPF_ANY);
		}
		fclose(gf);
	}

	struct bpf_program *prog;
	int attached = 0, total = 0, uprobe_ok = 0;
	bpf_object__for_each_program(prog, h->skel->obj) {
		if (prog == h->skel->progs.uprobe_queue_buffer_prog) {
			for (size_t i = 0; i < sizeof(LIBGUI_SYMS) / sizeof(LIBGUI_SYMS[0]); i++) {
				LIBBPF_OPTS(bpf_uprobe_opts, opts,
					.func_name = LIBGUI_SYMS[i],
					.retprobe = false,
				);
				struct bpf_link *lnk = bpf_program__attach_uprobe_opts(
					prog, -1, LIBGUI_PATH, 0, &opts);
				if (!libbpf_get_error(lnk)) {
					if (h->nr_links < 32)
						h->links[h->nr_links++] = lnk;
					uprobe_ok = 1;
					break;
				}
			}
			continue;
		}
		total++;
		struct bpf_link *lnk = bpf_program__attach(prog);
		if (!libbpf_get_error(lnk)) {
			if (h->nr_links < 32)
				h->links[h->nr_links++] = lnk;
			attached++;
		}
	}
	h->attached = attached;
	h->total = total;
	if (out_attached)
		*out_attached = attached;
	if (out_total)
		*out_total = total;
	if (out_uprobe)
		*out_uprobe = uprobe_ok;

	h->rb = ring_buffer__new(bpf_map__fd(h->skel->maps.rb), rb_sample_cb, h, NULL);
	if (!h->rb) {
		xray_ffi_close(h);
		return NULL;
	}
	return h;
}

int xray_ffi_poll(struct xray_handle *h, int timeout_ms)
{
	if (!h || !h->rb)
		return -EINVAL;
	return ring_buffer__poll(h->rb, timeout_ms);
}

int xray_ffi_read_stats(struct xray_handle *h, struct xray_global_stats *out)
{
	if (!h || !h->skel || !out)
		return -EINVAL;
	uint32_t zero = 0;
	return bpf_map_lookup_elem(bpf_map__fd(h->skel->maps.stats_map), &zero, out);
}

int xray_ffi_iter_procs(struct xray_handle *h,
			void (*cb)(void *, uint32_t tgid, const struct xray_proc_stat *),
			void *ctx)
{
	if (!h || !h->skel || !cb)
		return -EINVAL;
	int fd = bpf_map__fd(h->skel->maps.proc_map);
	uint32_t key = 0, next = 0;
	const uint32_t *cur = NULL;
	int n = 0;
	while (bpf_map_get_next_key(fd, cur, &next) == 0) {
		struct xray_proc_stat val = {};
		if (bpf_map_lookup_elem(fd, &next, &val) == 0) {
			cb(ctx, next, &val);
			n++;
		}
		key = next;
		cur = &key;
	}
	return n;
}

int xray_ffi_iter_ws(struct xray_handle *h,
		     void (*cb)(void *, const struct xray_ws_key *, const struct xray_ws_stat *),
		     void *ctx)
{
	if (!h || !h->skel || !cb)
		return -EINVAL;
	int fd = bpf_map__fd(h->skel->maps.ws_map);
	struct xray_ws_key key = {}, next = {};
	const struct xray_ws_key *cur = NULL;
	int n = 0;
	while (bpf_map_get_next_key(fd, cur, &next) == 0) {
		struct xray_ws_stat val = {};
		if (bpf_map_lookup_elem(fd, &next, &val) == 0) {
			cb(ctx, &next, &val);
			n++;
		}
		key = next;
		cur = &key;
	}
	return n;
}

void xray_ffi_close(struct xray_handle *h)
{
	if (!h)
		return;
	if (h->rb)
		ring_buffer__free(h->rb);
	for (int i = 0; i < h->nr_links; i++)
		bpf_link__destroy(h->links[i]);
	if (h->skel)
		chaos_xray_bpf__destroy(h->skel);
	free(h);
}
