// SPDX-License-Identifier: GPL-2.0
/*
 * libVkLayer_chaos_vrs.so (M14): Frame-Closed-Loop Hardware VRS Vulkan Layer.
 *
 * Transparently injects VK_KHR_fragment_shading_rate into unmodified Vulkan 3D
 * apps on Adreno 830 and dynamically modulates per-draw hardware fragment
 * shading rate (1x1 / 2x1 / 2x2) from chaos guard's lockless 64B SHM.
 *
 * Safety invariants:
 *  - Only 3D color+depth graphics pipelines (depthTestEnable || depthWriteEnable,
 *    color attachments >= 1, rasterizerDiscardEnable == false) receive dynamic VRS.
 *  - 2D UI, HUD, text, shadow-map (depth-only), and app-managed VRS pipelines
 *    stay untouched at native 1x1 full-pixel precision.
 *  - Zero swapchain resize, zero render-target mutation, zero external deps.
 */
#define _GNU_SOURCE
#define VK_NO_PROTOTYPES 1
#include <vulkan/vulkan.h>
#include <vulkan/vk_layer.h>

#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#include "chaos_vrs_shm.h"

#define LAYER_NAME	"VK_LAYER_CHAOS_vrs"
#define LAYER_DESC	"Chaos M14 v3 VRS + Persistent PSO Cache + SPIR-V FP16 Layer"
#define MAX_INST	16
#define MAX_DEV		16
#define PIPE_TBL_SIZE	16384U /* power of 2; accommodates UE4/UE5 PSO counts */
#define PIPE_TBL_MASK	(PIPE_TBL_SIZE - 1U)
#define PIPE_PROBE_MAX	32U
#define PIPE_TOMBSTONE	(~0ULL)
#define PSO_CACHE_MAX_BYTES	(64U * 1024U * 1024U)
#define PSO_FLUSH_FRAME_STRIDE	600U
#define SPV_MAGIC_NUM		0x07230203U
#define SPV_MAX_BOUND		65536U

#define VK_EXPORT __attribute__((visibility("default")))

/* Dispatch key shared by every dispatchable handle under an instance or device. */
static inline void *disp_key(void *handle)
{
	return handle ? *(void **)handle : NULL;
}

struct pipe_entry {
	_Atomic uint64_t handle;
	_Atomic uint8_t is_3d_vrs;
};

struct inst_slot {
	void *key;
	PFN_vkGetInstanceProcAddr gipa;
	PFN_vkDestroyInstance DestroyInstance;
	PFN_vkEnumerateDeviceExtensionProperties EnumDevExts;
	PFN_vkGetPhysicalDeviceFeatures2 GetPhysDevFeatures2;
	PFN_vkGetPhysicalDeviceProperties2 GetPhysDevProps2;
};

struct dev_slot {
	void *key;
	VkDevice device_handle;
	bool vrs_ready;
	bool pso_cache_ready;
	bool fp16_enabled;
	pthread_mutex_t pipe_lock;
	pthread_rwlock_t cache_rwlock;
	PFN_vkGetDeviceProcAddr gdpa;
	PFN_vkDestroyDevice DestroyDevice;
	PFN_vkCreateShaderModule CreateShaderModule;
	PFN_vkCreateGraphicsPipelines CreateGraphicsPipelines;
	PFN_vkDestroyPipeline DestroyPipeline;
	PFN_vkCmdBindPipeline CmdBindPipeline;
	PFN_vkQueuePresentKHR QueuePresentKHR;
	PFN_vkCmdSetFragmentShadingRateKHR CmdSetFragmentShadingRateKHR;
	PFN_vkCreatePipelineCache CreatePipelineCache;
	PFN_vkDestroyPipelineCache DestroyPipelineCache;
	PFN_vkGetPipelineCacheData GetPipelineCacheData;
	VkPipelineCache auto_cache;
	char cache_path[256];
	_Atomic uint32_t cache_dirty_pipes;
	_Atomic uint32_t present_frames;
	struct pipe_entry pipes[PIPE_TBL_SIZE];
};

static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;
static struct inst_slot g_insts[MAX_INST];
static struct dev_slot *g_devs[MAX_DEV];

/* Lockless mmap SHM state (falls back cleanly to PROT_READ under strict SELinux). */
static struct chaos_vrs_shm *g_shm;
static bool g_shm_writable;
static bool g_shm_tried;

static void init_shm_once(void)
{
	if (g_shm_tried)
		return;
	g_shm_tried = true;

	const char *path = getenv("CHAOS_VRS_SHM");
	if (!path || !path[0])
		path = CHAOS_VRS_SHM_PATH;

	int fd = open(path, O_RDWR);
	int prot = PROT_READ | PROT_WRITE;
	bool writable = true;
	if (fd < 0) {
		fd = open(path, O_RDONLY);
		prot = PROT_READ;
		writable = false;
	}
	if (fd < 0)
		return;

	struct stat st;
	if (fstat(fd, &st) != 0 || st.st_size < (off_t)sizeof(struct chaos_vrs_shm)) {
		close(fd);
		return;
	}

	void *p = mmap(NULL, sizeof(struct chaos_vrs_shm), prot, MAP_SHARED, fd, 0);
	close(fd);
	if (p == MAP_FAILED)
		return;

	g_shm = (struct chaos_vrs_shm *)p;
	g_shm_writable = writable;
}

static inline uint32_t read_live_vrs_mode(void)
{
	const char *env_override = getenv("CHAOS_VRS_FORCE");
	if (env_override && env_override[0]) {
		if (strcmp(env_override, "2x2") == 0)
			return CHAOS_VRS_MODE_2X2;
		if (strcmp(env_override, "2x1") == 0)
			return CHAOS_VRS_MODE_2X1;
		if (strcmp(env_override, "1x1") == 0)
			return CHAOS_VRS_MODE_1X1;
	}

	struct chaos_vrs_shm *s = g_shm;
	if (!s)
		return CHAOS_VRS_MODE_1X1;

	uint32_t magic = __atomic_load_n(&s->magic, __ATOMIC_RELAXED);
	uint32_t flags = __atomic_load_n(&s->flags, __ATOMIC_RELAXED);
	if (magic != CHAOS_VRS_MAGIC || !(flags & CHAOS_VRS_F_ENABLE))
		return CHAOS_VRS_MODE_1X1;

	uint32_t mode = __atomic_load_n(&s->target_mode, __ATOMIC_ACQUIRE);
	return mode <= CHAOS_VRS_MODE_2X2 ? mode : CHAOS_VRS_MODE_1X1;
}

static inline void shm_inc_u64(uint64_t *field)
{
	if (g_shm && g_shm_writable)
		__atomic_fetch_add(field, 1ULL, __ATOMIC_RELAXED);
}

static struct inst_slot *find_inst(void *key)
{
	for (int i = 0; i < MAX_INST; i++) {
		if (g_insts[i].key == key)
			return &g_insts[i];
	}
	return NULL;
}

static struct dev_slot *find_dev(void *key)
{
	for (int i = 0; i < MAX_DEV; i++) {
		struct dev_slot *d = __atomic_load_n(&g_devs[i], __ATOMIC_ACQUIRE);
		if (d && d->key == key)
			return d;
	}
	return NULL;
}

static inline uint32_t hash_u64(uint64_t h)
{
	h ^= h >> 33;
	h *= 0xff51afd7ed558ccdULL;
	h ^= h >> 33;
	return (uint32_t)h & PIPE_TBL_MASK;
}

static void pipe_tbl_put(struct dev_slot *d, uint64_t h, uint8_t is_3d)
{
	if (!h || h == PIPE_TOMBSTONE)
		return;
	pthread_mutex_lock(&d->pipe_lock);
	uint32_t idx = hash_u64(h);
	int first_tomb = -1;
	for (uint32_t probe = 0; probe < PIPE_PROBE_MAX; probe++) {
		uint32_t pos = (idx + probe) & PIPE_TBL_MASK;
		struct pipe_entry *e = &d->pipes[pos];
		uint64_t cur = atomic_load_explicit(&e->handle, memory_order_relaxed);
		if (cur == h) {
			atomic_store_explicit(&e->is_3d_vrs, is_3d, memory_order_relaxed);
			pthread_mutex_unlock(&d->pipe_lock);
			return;
		}
		if (cur == PIPE_TOMBSTONE) {
			if (first_tomb < 0)
				first_tomb = (int)pos;
			continue;
		}
		if (cur == 0) {
			uint32_t dst = first_tomb >= 0 ? (uint32_t)first_tomb : pos;
			atomic_store_explicit(&d->pipes[dst].is_3d_vrs, is_3d, memory_order_relaxed);
			atomic_store_explicit(&d->pipes[dst].handle, h, memory_order_release);
			pthread_mutex_unlock(&d->pipe_lock);
			return;
		}
	}
	uint32_t dst = first_tomb >= 0 ? (uint32_t)first_tomb : idx;
	atomic_store_explicit(&d->pipes[dst].is_3d_vrs, is_3d, memory_order_relaxed);
	atomic_store_explicit(&d->pipes[dst].handle, h, memory_order_release);
	pthread_mutex_unlock(&d->pipe_lock);
}

static void pipe_tbl_del(struct dev_slot *d, uint64_t h)
{
	if (!h || h == PIPE_TOMBSTONE)
		return;
	pthread_mutex_lock(&d->pipe_lock);
	uint32_t idx = hash_u64(h);
	for (uint32_t probe = 0; probe < PIPE_PROBE_MAX; probe++) {
		struct pipe_entry *e = &d->pipes[(idx + probe) & PIPE_TBL_MASK];
		uint64_t cur = atomic_load_explicit(&e->handle, memory_order_relaxed);
		if (cur == h) {
			atomic_store_explicit(&e->handle, PIPE_TOMBSTONE, memory_order_release);
			atomic_store_explicit(&e->is_3d_vrs, 0, memory_order_relaxed);
			pthread_mutex_unlock(&d->pipe_lock);
			return;
		}
		if (cur == 0)
			break;
	}
	pthread_mutex_unlock(&d->pipe_lock);
}

static inline bool pipe_tbl_is_3d(struct dev_slot *d, uint64_t h)
{
	if (!h || h == PIPE_TOMBSTONE)
		return false;
	uint32_t idx = hash_u64(h);
	for (uint32_t probe = 0; probe < PIPE_PROBE_MAX; probe++) {
		struct pipe_entry *e = &d->pipes[(idx + probe) & PIPE_TBL_MASK];
		uint64_t cur = atomic_load_explicit(&e->handle, memory_order_acquire);
		if (cur == h)
			return atomic_load_explicit(&e->is_3d_vrs, memory_order_relaxed) != 0;
		if (cur == 0)
			return false;
	}
	return false;
}

static VkLayerInstanceCreateInfo *find_inst_chain_info(const VkInstanceCreateInfo *ci)
{
	VkLayerInstanceCreateInfo *info = (VkLayerInstanceCreateInfo *)ci->pNext;
	while (info) {
		if (info->sType == VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO &&
		    info->function == VK_LAYER_LINK_INFO)
			return info;
		info = (VkLayerInstanceCreateInfo *)info->pNext;
	}
	return NULL;
}

static VkLayerDeviceCreateInfo *find_dev_chain_info(const VkDeviceCreateInfo *ci)
{
	VkLayerDeviceCreateInfo *info = (VkLayerDeviceCreateInfo *)ci->pNext;
	while (info) {
		if (info->sType == VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO &&
		    info->function == VK_LAYER_LINK_INFO)
			return info;
		info = (VkLayerDeviceCreateInfo *)info->pNext;
	}
	return NULL;
}

static bool pnext_has_stype(const void *pnext, VkStructureType st)
{
	const VkBaseInStructure *cur = (const VkBaseInStructure *)pnext;
	while (cur) {
		if (cur->sType == st)
			return true;
		cur = cur->pNext;
	}
	return false;
}

/* Strict fail-closed process whitelist guard: only packages/binaries listed in
 * /data/local/debug/vulkan/vrs_whitelist.txt (or explicitly opting in via
 * CHAOS_VRS_FORCE) enable VRS injection (zero impact on SF/HWUI/other apps). */
static bool process_allowed_for_vrs(void)
{
	const char *env = getenv("CHAOS_VRS_FORCE");
	if (env && env[0])
		return true;

	FILE *f = fopen("/data/local/debug/vulkan/vrs_whitelist.txt", "r");
	if (!f)
		return false; /* Fail-closed if whitelist is missing or unreadable. */

	char cmdline[256] = { 0 };
	FILE *cf = fopen("/proc/self/cmdline", "r");
	if (cf) {
		size_t n = fread(cmdline, 1, sizeof(cmdline) - 1, cf);
		cmdline[n] = '\0';
		fclose(cf);
	}
	bool match = false;
	char line[256];
	while (fgets(line, sizeof(line), f)) {
		size_t len = strlen(line);
		while (len > 0 && (line[len - 1] == '\n' || line[len - 1] == '\r' || line[len - 1] == ' '))
			line[--len] = '\0';
		if (len > 0 && strstr(cmdline, line) != NULL) {
			match = true;
			break;
		}
	}
	fclose(f);
	return match;
}

static bool resolve_pso_cache_path(char *out, size_t out_sz)
{
	char cmdline[256] = { 0 };
	FILE *cf = fopen("/proc/self/cmdline", "r");
	if (cf) {
		size_t n = fread(cmdline, 1, sizeof(cmdline) - 1, cf);
		cmdline[n] = '\0';
		fclose(cf);
	}
	if (!cmdline[0])
		return false;

	const char *base = strrchr(cmdline, '/');
	base = base ? (base + 1) : cmdline;
	if (!base[0])
		return false;

	char safe[128];
	size_t j = 0;
	for (size_t i = 0; base[i] && j + 1 < sizeof(safe); i++) {
		unsigned char c = (unsigned char)base[i];
		if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
		    (c >= '0' && c <= '9') || c == '.' || c == '_' || c == '-') {
			safe[j++] = (char)c;
		}
	}
	safe[j] = '\0';
	if (!safe[0])
		return false;

	const char *dir = getenv("CHAOS_PSO_CACHE_DIR");
	if (dir && dir[0]) {
		int n = snprintf(out, out_sz, "%s/chaos_pso_%s.bin", dir, safe);
		return n > 0 && (size_t)n < out_sz;
	}
	/* Android app process: use app's own SELinux-writable cache directory. */
	if (strchr(cmdline, '/') == NULL && strchr(safe, '.') != NULL) {
		int n = snprintf(out, out_sz, "/data/user/0/%s/cache/chaos_pso_v1.bin", safe);
		return n > 0 && (size_t)n < out_sz;
	}
	int n = snprintf(out, out_sz, "/data/local/tmp/chaos_pso_%s.bin", safe);
	return n > 0 && (size_t)n < out_sz;
}

static void init_auto_pso_cache(struct dev_slot *d, VkDevice device,
				const VkAllocationCallbacks *pAllocator)
{
	if (!d->CreatePipelineCache || !d->DestroyPipelineCache || !d->GetPipelineCacheData)
		return;
	if (!resolve_pso_cache_path(d->cache_path, sizeof(d->cache_path)))
		return;

	void *init_data = NULL;
	size_t init_sz = 0;
	int fd = open(d->cache_path, O_RDONLY);
	if (fd >= 0) {
		struct stat st;
		if (fstat(fd, &st) == 0 && st.st_size >= 16 &&
		    (uint64_t)st.st_size <= PSO_CACHE_MAX_BYTES) {
			init_data = malloc((size_t)st.st_size);
			if (init_data) {
				ssize_t rd = read(fd, init_data, (size_t)st.st_size);
				if (rd == st.st_size) {
					init_sz = (size_t)rd;
				} else {
					free(init_data);
					init_data = NULL;
				}
			}
		}
		close(fd);
	}

	VkPipelineCacheCreateInfo ci = {
		.sType = VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO,
		.initialDataSize = init_sz,
		.pInitialData = init_data,
	};
	VkResult res = d->CreatePipelineCache(device, &ci, pAllocator, &d->auto_cache);
	free(init_data);
	if (res != VK_SUCCESS && init_sz > 0) {
		/* Self-heal if GPU driver upgrade invalidated the cached blob. */
		ci.initialDataSize = 0;
		ci.pInitialData = NULL;
		res = d->CreatePipelineCache(device, &ci, pAllocator, &d->auto_cache);
	}
	if (res == VK_SUCCESS && d->auto_cache != VK_NULL_HANDLE)
		d->pso_cache_ready = true;
}

static void flush_auto_pso_cache_locked(struct dev_slot *d, VkDevice device)
{
	if (!d->pso_cache_ready || d->auto_cache == VK_NULL_HANDLE || !d->cache_path[0])
		return;
	size_t sz = 0;
	if (d->GetPipelineCacheData(device, d->auto_cache, &sz, NULL) != VK_SUCCESS)
		return;
	if (sz < 16 || sz > PSO_CACHE_MAX_BYTES)
		return;
	void *buf = malloc(sz);
	if (!buf)
		return;
	if (d->GetPipelineCacheData(device, d->auto_cache, &sz, buf) != VK_SUCCESS || sz < 16) {
		free(buf);
		return;
	}
	char tmp[280];
	int n = snprintf(tmp, sizeof(tmp), "%s.tmp.%d", d->cache_path, (int)getpid());
	if (n > 0 && (size_t)n < sizeof(tmp)) {
		int fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC, 0600);
		if (fd >= 0) {
			const uint8_t *p = (const uint8_t *)buf;
			size_t rem = sz;
			bool ok = true;
			while (rem > 0) {
				ssize_t w = write(fd, p, rem);
				if (w <= 0) {
					ok = false;
					break;
				}
				p += (size_t)w;
				rem -= (size_t)w;
			}
			close(fd);
			if (ok)
				rename(tmp, d->cache_path);
			else
				unlink(tmp);
		}
	}
	free(buf);
}

/* ---- SPIR-V 1.0..1.6 Fragment-Only RelaxedPrecision (Adreno 830 2x FP16) Rewriter ---- */

static inline bool spv_is_glsl_fp16_safe(uint32_t ext_op)
{
	switch (ext_op) {
	case 4:  /* FAbs */
	case 6:  /* FSign */
	case 8:  /* Floor */
	case 10: /* Fract */
	case 13: /* Sin */
	case 14: /* Cos */
	case 26: /* Pow */
	case 27: /* Exp */
	case 28: /* Log */
	case 29: /* Exp2 */
	case 30: /* Log2 */
	case 31: /* Sqrt */
	case 32: /* InverseSqrt */
	case 37: /* FMin */
	case 40: /* FMax */
	case 43: /* FClamp */
	case 46: /* FMix */
	case 48: /* Step */
	case 49: /* SmoothStep */
	case 50: /* Fma */
	case 66: /* Length */
	case 67: /* Distance */
	case 68: /* Cross */
	case 69: /* Normalize */
	case 71: /* Reflect */
		return true;
	default:
		return false;
	}
}

static inline bool spv_is_pre_type_section(uint16_t op)
{
	switch (op) {
	case 17:   /* OpCapability */
	case 10:   /* OpExtension */
	case 11:   /* OpExtInstImport */
	case 14:   /* OpMemoryModel */
	case 15:   /* OpEntryPoint */
	case 16:   /* OpExecutionMode */
	case 331:  /* OpExecutionModeId */
	case 3:    /* OpSourceContinued */
	case 4:    /* OpSource */
	case 5:    /* OpSourceExtension */
	case 6:    /* OpName */
	case 7:    /* OpString */
	case 330:  /* OpModuleProcessed */
	case 71:   /* OpDecorate */
	case 72:   /* OpMemberDecorate */
	case 73:   /* OpDecorationGroup */
	case 74:   /* OpGroupDecorate */
	case 75:   /* OpGroupMemberDecorate */
	case 332:  /* OpDecorateId */
	case 5632: /* OpDecorateString */
	case 5633: /* OpMemberDecorateString */
		return true;
	default:
		return false;
	}
}

/* Rewrites a Fragment-only SPIR-V module by injecting OpDecorate RelaxedPrecision
 * on safe float32/vec2..4 fragment ALU & function-local loads/vars (leaving all
 * BuiltIns, interface variables, matrix/depth/control-flow intact).
 * Returns newly allocated SPIR-V buffer on success, or NULL to keep original. */
static uint32_t *spv_rewrite_fragment_fp16(const uint32_t *code, size_t nbytes,
					   size_t *out_nbytes)
{
	if (!code || (nbytes & 3U) != 0 || nbytes < 20U)
		return NULL;
	size_t nwords = nbytes / 4U;
	if (code[0] != SPV_MAGIC_NUM)
		return NULL;
	uint32_t bound = code[3];
	if (bound < 4U || bound > SPV_MAX_BOUND)
		return NULL;

	/* Pass 1: validate instruction framing, confirm sole Fragment entry point,
	 * find Annotation insertion offset, and classify types/decorations. */
	uint32_t entry_count = 0;
	bool is_fragment = false;
	uint32_t glsl_ext_id = 0;
	size_t insert_pos = 0;
	bool found_insert = false;

	uint8_t *is_f32_t = calloc(bound, 1);
	uint8_t *is_f32_vec_t = calloc(bound, 1);
	uint8_t *is_fn_f32_ptr_t = calloc(bound, 1);
	uint8_t *is_fn_f32_var = calloc(bound, 1);
	uint8_t *skip_id = calloc(bound, 1);
	uint8_t *cand_id = calloc(bound, 1);
	if (!is_f32_t || !is_f32_vec_t || !is_fn_f32_ptr_t ||
	    !is_fn_f32_var || !skip_id || !cand_id) {
		free(is_f32_t); free(is_f32_vec_t); free(is_fn_f32_ptr_t);
		free(is_fn_f32_var); free(skip_id); free(cand_id);
		return NULL;
	}

	bool valid = true;
	size_t pos = 5;
	while (pos < nwords) {
		uint32_t hdr = code[pos];
		uint16_t op = (uint16_t)(hdr & 0xffffU);
		uint16_t wc = (uint16_t)(hdr >> 16);
		if (wc == 0 || pos + wc > nwords) {
			valid = false;
			break;
		}
		if (!found_insert && !spv_is_pre_type_section(op)) {
			insert_pos = pos;
			found_insert = true;
		}

		switch (op) {
		case 11: /* OpExtInstImport */
			if (wc >= 6 && code[pos + 1] < bound) {
				const char *s = (const char *)&code[pos + 2];
				if (memcmp(s, "GLSL.std.450", 13) == 0)
					glsl_ext_id = code[pos + 1];
			}
			break;
		case 15: /* OpEntryPoint */
			if (wc >= 4) {
				entry_count++;
				if (code[pos + 1] == 4U) /* ExecutionModel::Fragment */
					is_fragment = true;
			}
			break;
		case 71: /* OpDecorate */
			if (wc >= 3 && code[pos + 1] < bound) {
				uint32_t tid = code[pos + 1];
				uint32_t dec = code[pos + 2];
				/* Never touch already-decorated, BuiltIn, Location, Invariant,
				 * DescriptorSet, Binding, or NoContraction IDs. */
				if (dec == 0 || dec == 11 || dec == 15 ||
				    dec == 30 || dec == 33 || dec == 34 || dec == 42)
					skip_id[tid] = 1;
			}
			break;
		case 22: /* OpTypeFloat */
			if (wc >= 3 && code[pos + 1] < bound && code[pos + 2] == 32U)
				is_f32_t[code[pos + 1]] = 1;
			break;
		case 23: /* OpTypeVector */
			if (wc >= 4 && code[pos + 1] < bound && code[pos + 2] < bound &&
			    is_f32_t[code[pos + 2]] && code[pos + 3] >= 2U && code[pos + 3] <= 4U)
				is_f32_vec_t[code[pos + 1]] = 1;
			break;
		case 32: /* OpTypePointer */
			if (wc >= 4 && code[pos + 1] < bound && code[pos + 3] < bound &&
			    code[pos + 2] == 7U && /* StorageClass::Function */
			    (is_f32_t[code[pos + 3]] || is_f32_vec_t[code[pos + 3]]))
				is_fn_f32_ptr_t[code[pos + 1]] = 1;
			break;
		case 59: /* OpVariable */
			if (wc >= 4 && code[pos + 1] < bound && code[pos + 2] < bound &&
			    code[pos + 3] == 7U && is_fn_f32_ptr_t[code[pos + 1]])
				is_fn_f32_var[code[pos + 2]] = 1;
			break;
		default:
			break;
		}
		pos += wc;
	}

	if (!valid || !found_insert || entry_count != 1U || !is_fragment) {
		free(is_f32_t); free(is_f32_vec_t); free(is_fn_f32_ptr_t);
		free(is_fn_f32_var); free(skip_id); free(cand_id);
		return NULL;
	}

	/* Pass 2: select safe fragment ALU + function-local load/var IDs inside functions. */
	bool in_fn = false;
	uint32_t nr_cands = 0;
	pos = insert_pos;
	while (pos < nwords) {
		uint32_t hdr = code[pos];
		uint16_t op = (uint16_t)(hdr & 0xffffU);
		uint16_t wc = (uint16_t)(hdr >> 16);
		if (op == 54) {
			in_fn = true;
		} else if (op == 56) {
			in_fn = false;
		} else if (in_fn && wc >= 3) {
			uint32_t rtype = code[pos + 1];
			uint32_t rid = code[pos + 2];
			bool f32_res = (rtype < bound) && (is_f32_t[rtype] || is_f32_vec_t[rtype]);
			if (rid < bound && !skip_id[rid] && !cand_id[rid]) {
				bool mark = false;
				if (op == 59 && is_fn_f32_var[rid]) {
					mark = true;
				} else if (f32_res) {
					switch (op) {
					case 61: /* OpLoad from function-local f32/vec var */
						if (wc >= 4 && code[pos + 3] < bound &&
						    is_fn_f32_var[code[pos + 3]])
							mark = true;
						break;
					case 79:  /* OpVectorShuffle */
					case 80:  /* OpCompositeConstruct */
					case 81:  /* OpCompositeExtract */
					case 127: /* OpFNegate */
					case 129: /* OpFAdd */
					case 131: /* OpFSub */
					case 133: /* OpFMul */
					case 136: /* OpFDiv */
					case 142: /* OpVectorTimesScalar */
					case 148: /* OpDot */
					case 169: /* OpSelect */
					case 245: /* OpPhi */
						mark = true;
						break;
					case 12: /* OpExtInst GLSL.std.450 */
						if (wc >= 5 && glsl_ext_id != 0 &&
						    code[pos + 3] == glsl_ext_id &&
						    spv_is_glsl_fp16_safe(code[pos + 4]))
							mark = true;
						break;
					default:
						break;
					}
				}
				if (mark) {
					cand_id[rid] = 1;
					nr_cands++;
				}
			}
		}
		pos += wc;
	}

	if (nr_cands == 0) {
		free(is_f32_t); free(is_f32_vec_t); free(is_fn_f32_ptr_t);
		free(is_fn_f32_var); free(skip_id); free(cand_id);
		return NULL;
	}

	size_t add_words = (size_t)nr_cands * 3U;
	size_t new_nwords = nwords + add_words;
	uint32_t *out = malloc(new_nwords * sizeof(uint32_t));
	if (out) {
		memcpy(out, code, insert_pos * sizeof(uint32_t));
		size_t wp = insert_pos;
		for (uint32_t id = 1; id < bound; id++) {
			if (cand_id[id]) {
				out[wp++] = (3U << 16) | 71U; /* OpDecorate, wordcount=3 */
				out[wp++] = id;
				out[wp++] = 0U; /* Decoration::RelaxedPrecision */
			}
		}
		memcpy(out + wp, code + insert_pos, (nwords - insert_pos) * sizeof(uint32_t));
		*out_nbytes = new_nwords * sizeof(uint32_t);
	}

	free(is_f32_t); free(is_f32_vec_t); free(is_fn_f32_ptr_t);
	free(is_fn_f32_var); free(skip_id); free(cand_id);
	return out;
}

static bool fp16_opt_enabled(void)
{
	const char *env = getenv("CHAOS_FP16");
	if (env && env[0])
		return env[0] != '0';
	/* Default enabled for whitelisted 3D games unless explicitly disabled. */
	return true;
}

static bool phys_dev_supports_vrs(struct inst_slot *inst, VkPhysicalDevice phys)
{
	if (!inst || !inst->EnumDevExts || !inst->GetPhysDevFeatures2 || !inst->GetPhysDevProps2)
		return false;

	uint32_t cnt = 0;
	if (inst->EnumDevExts(phys, NULL, &cnt, NULL) != VK_SUCCESS || cnt == 0)
		return false;

	VkExtensionProperties *exts = calloc(cnt, sizeof(*exts));
	if (!exts)
		return false;
	bool has_ext = false;
	if (inst->EnumDevExts(phys, NULL, &cnt, exts) == VK_SUCCESS) {
		for (uint32_t i = 0; i < cnt; i++) {
			if (strcmp(exts[i].extensionName, VK_KHR_FRAGMENT_SHADING_RATE_EXTENSION_NAME) == 0) {
				has_ext = true;
				break;
			}
		}
	}
	free(exts);
	if (!has_ext)
		return false;

	VkPhysicalDeviceFragmentShadingRateFeaturesKHR vrs_feat = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR,
	};
	VkPhysicalDeviceFeatures2 feat2 = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
		.pNext = &vrs_feat,
	};
	inst->GetPhysDevFeatures2(phys, &feat2);
	if (!vrs_feat.pipelineFragmentShadingRate)
		return false;

	VkPhysicalDeviceFragmentShadingRatePropertiesKHR vrs_props = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_PROPERTIES_KHR,
	};
	VkPhysicalDeviceProperties2 props2 = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
		.pNext = &vrs_props,
	};
	inst->GetPhysDevProps2(phys, &props2);
	return vrs_props.maxFragmentSize.width >= 2 && vrs_props.maxFragmentSize.height >= 2;
}

static VKAPI_ATTR VkResult VKAPI_CALL chaos_CreateInstance(
	const VkInstanceCreateInfo *pCreateInfo,
	const VkAllocationCallbacks *pAllocator,
	VkInstance *pInstance)
{
	VkLayerInstanceCreateInfo *chain = find_inst_chain_info(pCreateInfo);
	if (!chain || !chain->u.pLayerInfo)
		return VK_ERROR_INITIALIZATION_FAILED;

	PFN_vkGetInstanceProcAddr gipa = chain->u.pLayerInfo->pfnNextGetInstanceProcAddr;
	chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;

	PFN_vkCreateInstance next_create = (PFN_vkCreateInstance)gipa(NULL, "vkCreateInstance");
	if (!next_create)
		return VK_ERROR_INITIALIZATION_FAILED;

	VkResult res = next_create(pCreateInfo, pAllocator, pInstance);
	if (res != VK_SUCCESS)
		return res;

	pthread_mutex_lock(&g_lock);
	init_shm_once();
	for (int i = 0; i < MAX_INST; i++) {
		if (!g_insts[i].key) {
			g_insts[i].key = disp_key(*pInstance);
			g_insts[i].gipa = gipa;
			g_insts[i].DestroyInstance = (PFN_vkDestroyInstance)gipa(*pInstance, "vkDestroyInstance");
			g_insts[i].EnumDevExts = (PFN_vkEnumerateDeviceExtensionProperties)
				gipa(*pInstance, "vkEnumerateDeviceExtensionProperties");
			g_insts[i].GetPhysDevFeatures2 = (PFN_vkGetPhysicalDeviceFeatures2)
				gipa(*pInstance, "vkGetPhysicalDeviceFeatures2");
			if (!g_insts[i].GetPhysDevFeatures2)
				g_insts[i].GetPhysDevFeatures2 = (PFN_vkGetPhysicalDeviceFeatures2)
					gipa(*pInstance, "vkGetPhysicalDeviceFeatures2KHR");
			g_insts[i].GetPhysDevProps2 = (PFN_vkGetPhysicalDeviceProperties2)
				gipa(*pInstance, "vkGetPhysicalDeviceProperties2");
			if (!g_insts[i].GetPhysDevProps2)
				g_insts[i].GetPhysDevProps2 = (PFN_vkGetPhysicalDeviceProperties2)
					gipa(*pInstance, "vkGetPhysicalDeviceProperties2KHR");
			break;
		}
	}
	pthread_mutex_unlock(&g_lock);
	return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL chaos_DestroyInstance(
	VkInstance instance,
	const VkAllocationCallbacks *pAllocator)
{
	void *k = disp_key(instance);
	PFN_vkDestroyInstance next_fn = NULL;

	pthread_mutex_lock(&g_lock);
	struct inst_slot *slot = find_inst(k);
	if (slot) {
		next_fn = slot->DestroyInstance;
		memset(slot, 0, sizeof(*slot));
	}
	pthread_mutex_unlock(&g_lock);

	if (next_fn)
		next_fn(instance, pAllocator);
}

static VKAPI_ATTR VkResult VKAPI_CALL chaos_CreateDevice(
	VkPhysicalDevice physicalDevice,
	const VkDeviceCreateInfo *pCreateInfo,
	const VkAllocationCallbacks *pAllocator,
	VkDevice *pDevice)
{
	VkLayerDeviceCreateInfo *chain = find_dev_chain_info(pCreateInfo);
	if (!chain || !chain->u.pLayerInfo)
		return VK_ERROR_INITIALIZATION_FAILED;

	PFN_vkGetInstanceProcAddr gipa = chain->u.pLayerInfo->pfnNextGetInstanceProcAddr;
	PFN_vkGetDeviceProcAddr gdpa = chain->u.pLayerInfo->pfnNextGetDeviceProcAddr;
	chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;

	PFN_vkCreateDevice next_create = (PFN_vkCreateDevice)gipa(NULL, "vkCreateDevice");
	if (!next_create)
		return VK_ERROR_INITIALIZATION_FAILED;

	pthread_mutex_lock(&g_lock);
	struct inst_slot *inst = find_inst(disp_key(physicalDevice));
	bool can_vrs = process_allowed_for_vrs() && phys_dev_supports_vrs(inst, physicalDevice);
	pthread_mutex_unlock(&g_lock);

	/* If app explicitly provided VkPhysicalDeviceFragmentShadingRateFeaturesKHR with
	 * pipelineFragmentShadingRate == VK_FALSE, respect it cleanly without mutating app memory. */
	if (can_vrs) {
		const VkBaseInStructure *cur = (const VkBaseInStructure *)pCreateInfo->pNext;
		while (cur) {
			if (cur->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR) {
				const VkPhysicalDeviceFragmentShadingRateFeaturesKHR *af =
					(const VkPhysicalDeviceFragmentShadingRateFeaturesKHR *)cur;
				if (!af->pipelineFragmentShadingRate)
					can_vrs = false;
				break;
			}
			cur = cur->pNext;
		}
	}

	VkDeviceCreateInfo mod_ci = *pCreateInfo;
	const char **mod_exts = NULL;
	VkPhysicalDeviceFragmentShadingRateFeaturesKHR vrs_feat = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR,
		.pNext = (void *)pCreateInfo->pNext,
		.pipelineFragmentShadingRate = VK_TRUE,
		.primitiveFragmentShadingRate = VK_FALSE,
		.attachmentFragmentShadingRate = VK_FALSE,
	};

	bool injected_vrs = false;
	if (can_vrs) {
		bool has_vrs_ext = false;
		for (uint32_t i = 0; i < pCreateInfo->enabledExtensionCount; i++) {
			if (strcmp(pCreateInfo->ppEnabledExtensionNames[i],
				   VK_KHR_FRAGMENT_SHADING_RATE_EXTENSION_NAME) == 0) {
				has_vrs_ext = true;
				break;
			}
		}
		if (!has_vrs_ext) {
			mod_exts = malloc((pCreateInfo->enabledExtensionCount + 1U) * sizeof(const char *));
			if (mod_exts) {
				if (pCreateInfo->enabledExtensionCount > 0)
					memcpy(mod_exts, pCreateInfo->ppEnabledExtensionNames,
					       pCreateInfo->enabledExtensionCount * sizeof(const char *));
				mod_exts[pCreateInfo->enabledExtensionCount] =
					VK_KHR_FRAGMENT_SHADING_RATE_EXTENSION_NAME;
				mod_ci.ppEnabledExtensionNames = mod_exts;
				mod_ci.enabledExtensionCount = pCreateInfo->enabledExtensionCount + 1U;
			}
		}
		if (!pnext_has_stype(pCreateInfo->pNext,
				     VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR)) {
			mod_ci.pNext = &vrs_feat;
		}
		injected_vrs = true;
	}

	VkResult res = next_create(physicalDevice, &mod_ci, pAllocator, pDevice);
	if (res != VK_SUCCESS && injected_vrs) {
		/* Fail-safe retry with completely unmodified create info. */
		injected_vrs = false;
		res = next_create(physicalDevice, pCreateInfo, pAllocator, pDevice);
	}
	free(mod_exts);
	if (res != VK_SUCCESS)
		return res;

	struct dev_slot *d = calloc(1, sizeof(*d));
	if (d) {
		pthread_mutex_init(&d->pipe_lock, NULL);
		pthread_rwlock_init(&d->cache_rwlock, NULL);
		d->key = disp_key(*pDevice);
		d->device_handle = *pDevice;
		d->gdpa = gdpa;
		d->DestroyDevice = (PFN_vkDestroyDevice)gdpa(*pDevice, "vkDestroyDevice");
		d->CreateShaderModule = (PFN_vkCreateShaderModule)
			gdpa(*pDevice, "vkCreateShaderModule");
		d->CreateGraphicsPipelines = (PFN_vkCreateGraphicsPipelines)
			gdpa(*pDevice, "vkCreateGraphicsPipelines");
		d->DestroyPipeline = (PFN_vkDestroyPipeline)gdpa(*pDevice, "vkDestroyPipeline");
		d->CmdBindPipeline = (PFN_vkCmdBindPipeline)gdpa(*pDevice, "vkCmdBindPipeline");
		d->QueuePresentKHR = (PFN_vkQueuePresentKHR)gdpa(*pDevice, "vkQueuePresentKHR");
		d->CreatePipelineCache = (PFN_vkCreatePipelineCache)
			gdpa(*pDevice, "vkCreatePipelineCache");
		d->DestroyPipelineCache = (PFN_vkDestroyPipelineCache)
			gdpa(*pDevice, "vkDestroyPipelineCache");
		d->GetPipelineCacheData = (PFN_vkGetPipelineCacheData)
			gdpa(*pDevice, "vkGetPipelineCacheData");
		if (injected_vrs) {
			d->CmdSetFragmentShadingRateKHR = (PFN_vkCmdSetFragmentShadingRateKHR)
				gdpa(*pDevice, "vkCmdSetFragmentShadingRateKHR");
			d->vrs_ready = (d->CmdSetFragmentShadingRateKHR != NULL);
			d->fp16_enabled = fp16_opt_enabled();
			init_auto_pso_cache(d, *pDevice, pAllocator);
		}
		pthread_mutex_lock(&g_lock);
		for (int i = 0; i < MAX_DEV; i++) {
			if (!g_devs[i]) {
				__atomic_store_n(&g_devs[i], d, __ATOMIC_RELEASE);
				d = NULL;
				break;
			}
		}
		pthread_mutex_unlock(&g_lock);
		if (d) {
			if (d->pso_cache_ready && d->auto_cache != VK_NULL_HANDLE)
				d->DestroyPipelineCache(*pDevice, d->auto_cache, pAllocator);
			pthread_rwlock_destroy(&d->cache_rwlock);
			pthread_mutex_destroy(&d->pipe_lock);
			free(d);
		}
	}
	return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL chaos_DestroyDevice(
	VkDevice device,
	const VkAllocationCallbacks *pAllocator)
{
	void *k = disp_key(device);
	struct dev_slot *victim = NULL;

	pthread_mutex_lock(&g_lock);
	for (int i = 0; i < MAX_DEV; i++) {
		if (g_devs[i] && g_devs[i]->key == k) {
			victim = g_devs[i];
			__atomic_store_n(&g_devs[i], NULL, __ATOMIC_RELEASE);
			break;
		}
	}
	pthread_mutex_unlock(&g_lock);

	if (victim) {
		if (victim->pso_cache_ready && victim->auto_cache != VK_NULL_HANDLE) {
			pthread_rwlock_wrlock(&victim->cache_rwlock);
			if (atomic_load_explicit(&victim->cache_dirty_pipes, memory_order_relaxed) > 0)
				flush_auto_pso_cache_locked(victim, device);
			victim->DestroyPipelineCache(device, victim->auto_cache, pAllocator);
			victim->auto_cache = VK_NULL_HANDLE;
			victim->pso_cache_ready = false;
			pthread_rwlock_unlock(&victim->cache_rwlock);
		}
		if (victim->DestroyDevice)
			victim->DestroyDevice(device, pAllocator);
		pthread_rwlock_destroy(&victim->cache_rwlock);
		pthread_mutex_destroy(&victim->pipe_lock);
	}
	free(victim);
}

/* Classify 3D color+depth pipelines eligible for dynamic VRS (protects 2D UI/text & shadow maps). */
static bool is_3d_vrs_candidate(const VkGraphicsPipelineCreateInfo *ci)
{
	if (!ci || !ci->pDepthStencilState)
		return false;
	if (!ci->pDepthStencilState->depthTestEnable && !ci->pDepthStencilState->depthWriteEnable)
		return false;
	if (ci->pRasterizationState && ci->pRasterizationState->rasterizerDiscardEnable)
		return false;
	if (!ci->pColorBlendState || ci->pColorBlendState->attachmentCount == 0)
		return false;
	/* Respect apps that already configure their own explicit VRS state. */
	if (pnext_has_stype(ci->pNext, VK_STRUCTURE_TYPE_PIPELINE_FRAGMENT_SHADING_RATE_STATE_CREATE_INFO_KHR))
		return false;
	return true;
}

static VKAPI_ATTR VkResult VKAPI_CALL chaos_CreateShaderModule(
	VkDevice device,
	const VkShaderModuleCreateInfo *pCreateInfo,
	const VkAllocationCallbacks *pAllocator,
	VkShaderModule *pShaderModule)
{
	struct dev_slot *d = find_dev(disp_key(device));
	if (!d || !d->CreateShaderModule)
		return VK_ERROR_INITIALIZATION_FAILED;

	if (d->fp16_enabled && pCreateInfo && pCreateInfo->pCode && pCreateInfo->codeSize >= 20U) {
		size_t new_sz = 0;
		uint32_t *rewritten = spv_rewrite_fragment_fp16(
			pCreateInfo->pCode, pCreateInfo->codeSize, &new_sz);
		if (rewritten) {
			VkShaderModuleCreateInfo mod_ci = *pCreateInfo;
			mod_ci.codeSize = new_sz;
			mod_ci.pCode = rewritten;
			VkResult res = d->CreateShaderModule(device, &mod_ci, pAllocator, pShaderModule);
			free(rewritten);
			if (res == VK_SUCCESS)
				return VK_SUCCESS;
			/* Fail-safe: retry unmodified original SPIR-V if driver rejects rewrite. */
		}
	}
	return d->CreateShaderModule(device, pCreateInfo, pAllocator, pShaderModule);
}

static VKAPI_ATTR VkResult VKAPI_CALL chaos_CreateGraphicsPipelines(
	VkDevice device,
	VkPipelineCache pipelineCache,
	uint32_t createInfoCount,
	const VkGraphicsPipelineCreateInfo *pCreateInfos,
	const VkAllocationCallbacks *pAllocator,
	VkPipeline *pPipelines)
{
	struct dev_slot *d = find_dev(disp_key(device));
	if (!d || !d->CreateGraphicsPipelines)
		return VK_ERROR_INITIALIZATION_FAILED;

	bool use_auto_cache = (pipelineCache == VK_NULL_HANDLE) &&
			      d->pso_cache_ready &&
			      (d->auto_cache != VK_NULL_HANDLE);
	VkPipelineCache eff_cache = use_auto_cache ? d->auto_cache : pipelineCache;

	if (!d->vrs_ready || createInfoCount == 0 || !pCreateInfos) {
		if (use_auto_cache)
			pthread_rwlock_rdlock(&d->cache_rwlock);
		VkResult r = d->CreateGraphicsPipelines(device, eff_cache, createInfoCount,
							pCreateInfos, pAllocator, pPipelines);
		if (use_auto_cache) {
			pthread_rwlock_unlock(&d->cache_rwlock);
			if (r == VK_SUCCESS)
				atomic_fetch_add_explicit(&d->cache_dirty_pipes, createInfoCount,
							  memory_order_relaxed);
		}
		return r;
	}

	VkGraphicsPipelineCreateInfo *mod_cis = calloc(createInfoCount, sizeof(*mod_cis));
	VkPipelineDynamicStateCreateInfo *mod_dyn = calloc(createInfoCount, sizeof(*mod_dyn));
	VkDynamicState **mod_states = calloc(createInfoCount, sizeof(*mod_states));
	uint8_t *cand = calloc(createInfoCount, sizeof(*cand));
	if (!mod_cis || !mod_dyn || !mod_states || !cand) {
		free(mod_cis);
		free(mod_dyn);
		free(mod_states);
		free(cand);
		if (use_auto_cache)
			pthread_rwlock_rdlock(&d->cache_rwlock);
		VkResult r = d->CreateGraphicsPipelines(device, eff_cache, createInfoCount,
							pCreateInfos, pAllocator, pPipelines);
		if (use_auto_cache) {
			pthread_rwlock_unlock(&d->cache_rwlock);
			if (r == VK_SUCCESS)
				atomic_fetch_add_explicit(&d->cache_dirty_pipes, createInfoCount,
							  memory_order_relaxed);
		}
		return r;
	}

	for (uint32_t i = 0; i < createInfoCount; i++) {
		mod_cis[i] = pCreateInfos[i];
		if (!is_3d_vrs_candidate(&pCreateInfos[i]))
			continue;

		const VkPipelineDynamicStateCreateInfo *orig = pCreateInfos[i].pDynamicState;
		uint32_t n = orig ? orig->dynamicStateCount : 0;
		bool already = false;
		for (uint32_t j = 0; j < n; j++) {
			if (orig->pDynamicStates[j] == VK_DYNAMIC_STATE_FRAGMENT_SHADING_RATE_KHR) {
				already = true;
				break;
			}
		}
		if (!already) {
			mod_states[i] = malloc((n + 1U) * sizeof(VkDynamicState));
			if (!mod_states[i])
				continue;
			if (n > 0)
				memcpy(mod_states[i], orig->pDynamicStates, n * sizeof(VkDynamicState));
			mod_states[i][n] = VK_DYNAMIC_STATE_FRAGMENT_SHADING_RATE_KHR;
			mod_dyn[i].sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO;
			mod_dyn[i].pNext = orig ? orig->pNext : NULL;
			mod_dyn[i].flags = orig ? orig->flags : 0;
			mod_dyn[i].dynamicStateCount = n + 1U;
			mod_dyn[i].pDynamicStates = mod_states[i];
			mod_cis[i].pDynamicState = &mod_dyn[i];
		}
		cand[i] = 1;
	}

	if (use_auto_cache)
		pthread_rwlock_rdlock(&d->cache_rwlock);
	VkResult res = d->CreateGraphicsPipelines(device, eff_cache, createInfoCount,
						  mod_cis, pAllocator, pPipelines);
	if (use_auto_cache)
		pthread_rwlock_unlock(&d->cache_rwlock);
	if (res == VK_SUCCESS || res == VK_PIPELINE_COMPILE_REQUIRED) {
		if (use_auto_cache && res == VK_SUCCESS)
			atomic_fetch_add_explicit(&d->cache_dirty_pipes, createInfoCount,
						  memory_order_relaxed);
		for (uint32_t i = 0; i < createInfoCount; i++) {
			if (pPipelines[i] != VK_NULL_HANDLE)
				pipe_tbl_put(d, (uint64_t)pPipelines[i], cand[i]);
		}
	}

	for (uint32_t i = 0; i < createInfoCount; i++)
		free(mod_states[i]);
	free(mod_states);
	free(mod_dyn);
	free(mod_cis);
	free(cand);
	return res;
}

static VKAPI_ATTR void VKAPI_CALL chaos_DestroyPipeline(
	VkDevice device,
	VkPipeline pipeline,
	const VkAllocationCallbacks *pAllocator)
{
	struct dev_slot *d = find_dev(disp_key(device));
	if (!d)
		return;
	pipe_tbl_del(d, (uint64_t)pipeline);
	if (d->DestroyPipeline)
		d->DestroyPipeline(device, pipeline, pAllocator);
}

static VKAPI_ATTR void VKAPI_CALL chaos_CmdBindPipeline(
	VkCommandBuffer commandBuffer,
	VkPipelineBindPoint pipelineBindPoint,
	VkPipeline pipeline)
{
	struct dev_slot *d = find_dev(disp_key(commandBuffer));
	if (!d || !d->CmdBindPipeline)
		return;

	d->CmdBindPipeline(commandBuffer, pipelineBindPoint, pipeline);

	if (pipelineBindPoint != VK_PIPELINE_BIND_POINT_GRAPHICS || !d->vrs_ready)
		return;

	if (pipe_tbl_is_3d(d, (uint64_t)pipeline)) {
		uint32_t mode = read_live_vrs_mode();
		VkExtent2D frag_size = { 1, 1 };
		if (mode == CHAOS_VRS_MODE_2X1) {
			frag_size.width = 2;
			frag_size.height = 1;
			shm_inc_u64(&g_shm->layer_vrs_binds);
		} else if (mode == CHAOS_VRS_MODE_2X2) {
			frag_size.width = 2;
			frag_size.height = 2;
			shm_inc_u64(&g_shm->layer_vrs_binds);
		} else {
			shm_inc_u64(&g_shm->layer_ui_1x1);
		}
		static const VkFragmentShadingRateCombinerOpKHR ops[2] = {
			VK_FRAGMENT_SHADING_RATE_COMBINER_OP_KEEP_KHR,
			VK_FRAGMENT_SHADING_RATE_COMBINER_OP_KEEP_KHR,
		};
		d->CmdSetFragmentShadingRateKHR(commandBuffer, &frag_size, ops);
	} else {
		shm_inc_u64(&g_shm->layer_ui_1x1);
	}
}

static VKAPI_ATTR VkResult VKAPI_CALL chaos_QueuePresentKHR(
	VkQueue queue,
	const VkPresentInfoKHR *pPresentInfo)
{
	struct dev_slot *d = find_dev(disp_key(queue));
	if (!d || !d->QueuePresentKHR)
		return VK_ERROR_DEVICE_LOST;
	shm_inc_u64(&g_shm->layer_frames);
	if (d->pso_cache_ready) {
		uint32_t f = atomic_fetch_add_explicit(&d->present_frames, 1U, memory_order_relaxed) + 1U;
		if ((f % PSO_FLUSH_FRAME_STRIDE) == 0 &&
		    atomic_load_explicit(&d->cache_dirty_pipes, memory_order_relaxed) > 0 &&
		    pthread_rwlock_trywrlock(&d->cache_rwlock) == 0) {
			uint32_t dirty = atomic_exchange_explicit(&d->cache_dirty_pipes, 0U,
								  memory_order_relaxed);
			if (dirty > 0)
				flush_auto_pso_cache_locked(d, d->device_handle);
			pthread_rwlock_unlock(&d->cache_rwlock);
		}
	}
	return d->QueuePresentKHR(queue, pPresentInfo);
}

static void fill_layer_props(VkLayerProperties *p)
{
	memset(p, 0, sizeof(*p));
	strncpy(p->layerName, LAYER_NAME, VK_MAX_EXTENSION_NAME_SIZE - 1);
	p->specVersion = VK_MAKE_API_VERSION(0, 1, 3, 0);
	p->implementationVersion = 1;
	strncpy(p->description, LAYER_DESC, VK_MAX_DESCRIPTION_SIZE - 1);
}

VK_EXPORT VKAPI_ATTR VkResult VKAPI_CALL vkEnumerateInstanceLayerProperties(
	uint32_t *pPropertyCount, VkLayerProperties *pProperties)
{
	if (!pProperties) {
		*pPropertyCount = 1;
		return VK_SUCCESS;
	}
	if (*pPropertyCount < 1) {
		*pPropertyCount = 0;
		return VK_INCOMPLETE;
	}
	fill_layer_props(&pProperties[0]);
	*pPropertyCount = 1;
	return VK_SUCCESS;
}

VK_EXPORT VKAPI_ATTR VkResult VKAPI_CALL vkEnumerateDeviceLayerProperties(
	VkPhysicalDevice physicalDevice, uint32_t *pPropertyCount, VkLayerProperties *pProperties)
{
	(void)physicalDevice;
	return vkEnumerateInstanceLayerProperties(pPropertyCount, pProperties);
}

VK_EXPORT VKAPI_ATTR VkResult VKAPI_CALL vkEnumerateInstanceExtensionProperties(
	const char *pLayerName, uint32_t *pPropertyCount, VkExtensionProperties *pProperties)
{
	(void)pProperties;
	if (pLayerName && strcmp(pLayerName, LAYER_NAME) == 0) {
		*pPropertyCount = 0;
		return VK_SUCCESS;
	}
	return VK_ERROR_LAYER_NOT_PRESENT;
}

VK_EXPORT VKAPI_ATTR VkResult VKAPI_CALL vkEnumerateDeviceExtensionProperties(
	VkPhysicalDevice physicalDevice, const char *pLayerName,
	uint32_t *pPropertyCount, VkExtensionProperties *pProperties)
{
	if (pLayerName && strcmp(pLayerName, LAYER_NAME) == 0) {
		*pPropertyCount = 0;
		return VK_SUCCESS;
	}
	pthread_mutex_lock(&g_lock);
	struct inst_slot *inst = find_inst(disp_key(physicalDevice));
	PFN_vkEnumerateDeviceExtensionProperties fn = inst ? inst->EnumDevExts : NULL;
	pthread_mutex_unlock(&g_lock);
	return fn ? fn(physicalDevice, pLayerName, pPropertyCount, pProperties)
		  : VK_ERROR_LAYER_NOT_PRESENT;
}

VK_EXPORT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(
	VkDevice device, const char *pName)
{
	if (!pName)
		return NULL;
	if (strcmp(pName, "vkGetDeviceProcAddr") == 0)
		return (PFN_vkVoidFunction)vkGetDeviceProcAddr;
	if (strcmp(pName, "vkDestroyDevice") == 0)
		return (PFN_vkVoidFunction)chaos_DestroyDevice;
	if (strcmp(pName, "vkCreateShaderModule") == 0)
		return (PFN_vkVoidFunction)chaos_CreateShaderModule;
	if (strcmp(pName, "vkCreateGraphicsPipelines") == 0)
		return (PFN_vkVoidFunction)chaos_CreateGraphicsPipelines;
	if (strcmp(pName, "vkDestroyPipeline") == 0)
		return (PFN_vkVoidFunction)chaos_DestroyPipeline;
	if (strcmp(pName, "vkCmdBindPipeline") == 0)
		return (PFN_vkVoidFunction)chaos_CmdBindPipeline;
	if (strcmp(pName, "vkQueuePresentKHR") == 0)
		return (PFN_vkVoidFunction)chaos_QueuePresentKHR;

	struct dev_slot *d = find_dev(disp_key(device));
	return (d && d->gdpa) ? d->gdpa(device, pName) : NULL;
}

VK_EXPORT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(
	VkInstance instance, const char *pName)
{
	if (!pName)
		return NULL;
	if (strcmp(pName, "vkGetInstanceProcAddr") == 0)
		return (PFN_vkVoidFunction)vkGetInstanceProcAddr;
	if (strcmp(pName, "vkGetDeviceProcAddr") == 0)
		return (PFN_vkVoidFunction)vkGetDeviceProcAddr;
	if (strcmp(pName, "vkCreateInstance") == 0)
		return (PFN_vkVoidFunction)chaos_CreateInstance;
	if (strcmp(pName, "vkDestroyInstance") == 0)
		return (PFN_vkVoidFunction)chaos_DestroyInstance;
	if (strcmp(pName, "vkCreateDevice") == 0)
		return (PFN_vkVoidFunction)chaos_CreateDevice;
	if (strcmp(pName, "vkEnumerateInstanceLayerProperties") == 0)
		return (PFN_vkVoidFunction)vkEnumerateInstanceLayerProperties;
	if (strcmp(pName, "vkEnumerateDeviceLayerProperties") == 0)
		return (PFN_vkVoidFunction)vkEnumerateDeviceLayerProperties;
	if (strcmp(pName, "vkEnumerateInstanceExtensionProperties") == 0)
		return (PFN_vkVoidFunction)vkEnumerateInstanceExtensionProperties;
	if (strcmp(pName, "vkEnumerateDeviceExtensionProperties") == 0)
		return (PFN_vkVoidFunction)vkEnumerateDeviceExtensionProperties;

	pthread_mutex_lock(&g_lock);
	struct inst_slot *inst = find_inst(disp_key(instance));
	PFN_vkGetInstanceProcAddr gipa = inst ? inst->gipa : NULL;
	pthread_mutex_unlock(&g_lock);
	return gipa ? gipa(instance, pName) : NULL;
}

VK_EXPORT VKAPI_ATTR VkResult VKAPI_CALL vkNegotiateLoaderLayerInterfaceVersion(
	VkNegotiateLayerInterface *pVersionStruct)
{
	if (!pVersionStruct || pVersionStruct->sType != LAYER_NEGOTIATE_INTERFACE_STRUCT)
		return VK_ERROR_INITIALIZATION_FAILED;
	if (pVersionStruct->loaderLayerInterfaceVersion > 2)
		pVersionStruct->loaderLayerInterfaceVersion = 2;
	pVersionStruct->pfnGetInstanceProcAddr = vkGetInstanceProcAddr;
	pVersionStruct->pfnGetDeviceProcAddr = vkGetDeviceProcAddr;
	pVersionStruct->pfnGetPhysicalDeviceProcAddr = NULL;
	return VK_SUCCESS;
}
