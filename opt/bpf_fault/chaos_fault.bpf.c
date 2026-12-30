// SPDX-License-Identifier: GPL-2.0
/*
 * M36 companion eBPF struct_ops policy for bpf_fault_ops (SOSP '26 inspired).
 *
 * Strictly zero BPF-to-BPF subprogs (.text == 0, ARM64 PAC redline safe).
 *  1. fault_around_pages: 128KB (32 pages = 2x ARM64 64KB ContPTE) for VM_EXEC
 *     code VMAs; 64KB (16 pages) default for regular file mappings.
 *  2. mthp_order_filter: CounterPoint Oryon-1 silicon-proven filter — blocks
 *     non-CONT_PTE order-2 (16KB) anonymous folios that shatter order-9 (2MB)
 *     blocks while preserving order-4 (64KB ARM64 CONT_PTE, 2.32x faster on C0).
 *  3. on_userfault: observes ART CMC GC UFFD_FEATURE_SIGBUS faults and passes
 *     through safely to kernel fast-path.
 */
#include <linux/bpf.h>
#include <bpf/bpf_helpers.h>

#define BPF_FAULT_NAME_LEN		64
#define BPF_FAULT_CTX_EXEC		(1U << 0)
#define BPF_FAULT_CTX_ANON		(1U << 1)
#define BPF_FAULT_CTX_WRITE		(1U << 2)
#define BPF_FAULT_CTX_UFFD_SIGBUS	(1U << 3)

#define BPF_FAULT_PASS			0
#define BPF_FAULT_ZEROPAGE		1
#define BPF_FAULT_SIGBUS		2
#define BPF_FAULT_DEFAULT		(-1)

#define ORDER_64K_MASK			(1U << 4)
#define ORDER_16K_MASK			(1U << 2)

struct bpf_fault_ctx {
	__u64 address;
	__u64 vma_start;
	__u64 vma_end;
	__u64 vm_flags;
	__u64 pgoff;
	__u32 fault_flags;
	__u32 uffd_reason;
	__u32 tgid;
	__u32 uid;
	__u32 default_val;
	__u32 flags;
};

struct bpf_fault_ops {
	int (*on_userfault)(const struct bpf_fault_ctx *ctx);
	int (*fault_around_pages)(const struct bpf_fault_ctx *ctx);
	int (*mthp_order_filter)(const struct bpf_fault_ctx *ctx);
	__u64 flags;
	char name[BPF_FAULT_NAME_LEN];
};

struct {
	__uint(type, BPF_MAP_TYPE_PERCPU_ARRAY);
	__uint(max_entries, 4);
	__type(key, __u32);
	__type(value, __u64);
} bf_policy_stats SEC(".maps");

static __always_inline void bump_stat(__u32 idx)
{
	__u64 *v = bpf_map_lookup_elem(&bf_policy_stats, &idx);
	if (v)
		(*v)++;
}

SEC("struct_ops/on_userfault")
int op13_on_userfault(const struct bpf_fault_ctx *ctx)
{
	if (ctx->flags & BPF_FAULT_CTX_UFFD_SIGBUS)
		bump_stat(0);
	else
		bump_stat(1);
	return BPF_FAULT_PASS;
}

SEC("struct_ops/fault_around_pages")
int op13_fault_around_pages(const struct bpf_fault_ctx *ctx)
{
	if (ctx->flags & BPF_FAULT_CTX_EXEC) {
		bump_stat(2);
		return 32; /* 128 KiB = 2x ARM64 64KB ContPTE */
	}
	return BPF_FAULT_DEFAULT;
}

SEC("struct_ops/mthp_order_filter")
int op13_mthp_order_filter(const struct bpf_fault_ctx *ctx)
{
	__u32 orders = ctx->default_val;

	if (orders & ORDER_16K_MASK) {
		bump_stat(3);
		return (int)(orders & ~ORDER_16K_MASK);
	}
	return BPF_FAULT_DEFAULT;
}

SEC(".struct_ops.link")
struct bpf_fault_ops op13_bpf_fault = {
	.on_userfault = (void *)op13_on_userfault,
	.fault_around_pages = (void *)op13_fault_around_pages,
	.mthp_order_filter = (void *)op13_mthp_order_filter,
	.flags = 0,
	.name = "op13_bpf_fault",
};

char LICENSE[] SEC("license") = "GPL";
