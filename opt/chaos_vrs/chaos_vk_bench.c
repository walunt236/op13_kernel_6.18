// SPDX-License-Identifier: GPL-2.0
/*
 * chaos_vk_bench: Real Adreno 830 Vulkan 3D Fragment-Shader Stress & VRS Verifier.
 *
 * Renders offscreen 1440x3168 RGBA8 + D32_SFLOAT 3D passes (plus a 2D UI pass
 * without depth test) using a 96-iter trig/FMA fragment shader.
 *
 * Modes:
 *   --probe              Query Adreno 830 VRS hardware capabilities and exit.
 *   --direct 1x1|2x1|2x2 App enables VK_KHR_fragment_shading_rate directly.
 *   --layer              Unmodified 3D+UI Vulkan app (ZERO VRS code); loads
 *                        VK_LAYER_CHAOS_vrs transparently to verify M14 live!
 */
#define _GNU_SOURCE
#define VK_NO_PROTOTYPES 1
#include <vulkan/vulkan.h>

#include <dlfcn.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include "bench_spv.h"

#define DIE(msg, res) do { \
	fprintf(stderr, "chaos_vk_bench: %s failed (res=%d)\n", (msg), (int)(res)); \
	return 1; \
} while (0)

static double now_ms(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double)ts.tv_sec * 1000.0 + (double)ts.tv_nsec / 1e6;
}

static uint32_t find_mem_type(const VkPhysicalDeviceMemoryProperties *mp,
			      uint32_t type_bits, VkMemoryPropertyFlags req)
{
	for (uint32_t i = 0; i < mp->memoryTypeCount; i++) {
		if ((type_bits & (1U << i)) && (mp->memoryTypes[i].propertyFlags & req) == req)
			return i;
	}
	return 0;
}

int main(int argc, char **argv)
{
	bool probe_only = false;
	bool use_layer = false;
	uint32_t direct_w = 1, direct_h = 1;
	bool use_direct_vrs = false;
	int secs = 4;
	uint32_t width = 1440, height = 3168;
	int draws_per_frame = 4;
	int target_fps = 0;

	for (int i = 1; i < argc; i++) {
		if (strcmp(argv[i], "--probe") == 0) {
			probe_only = true;
		} else if (strcmp(argv[i], "--layer") == 0) {
			use_layer = true;
		} else if (strcmp(argv[i], "--direct") == 0 && i + 1 < argc) {
			use_direct_vrs = true;
			const char *m = argv[++i];
			if (strcmp(m, "2x2") == 0) { direct_w = 2; direct_h = 2; }
			else if (strcmp(m, "2x1") == 0) { direct_w = 2; direct_h = 1; }
			else { direct_w = 1; direct_h = 1; }
		} else if (strcmp(argv[i], "--secs") == 0 && i + 1 < argc) {
			secs = atoi(argv[++i]);
		} else if (strcmp(argv[i], "--draws") == 0 && i + 1 < argc) {
			draws_per_frame = atoi(argv[++i]);
		} else if (strcmp(argv[i], "--target-fps") == 0 && i + 1 < argc) {
			target_fps = atoi(argv[++i]);
		}
	}

	void *vk_so = dlopen("/system/lib64/libvulkan.so", RTLD_NOW);
	if (!vk_so) {
		fprintf(stderr, "dlopen libvulkan.so failed: %s\n", dlerror());
		return 1;
	}
	PFN_vkGetInstanceProcAddr gipa = (PFN_vkGetInstanceProcAddr)dlsym(vk_so, "vkGetInstanceProcAddr");
	if (!gipa)
		DIE("dlsym vkGetInstanceProcAddr", -1);

	PFN_vkCreateInstance CreateInstance = (PFN_vkCreateInstance)gipa(NULL, "vkCreateInstance");
	VkApplicationInfo app = {
		.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
		.pApplicationName = "chaos_vk_bench",
		.apiVersion = VK_API_VERSION_1_3,
	};
	const char *layers[] = { "VK_LAYER_CHAOS_vrs" };
	VkInstanceCreateInfo ici = {
		.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
		.pApplicationInfo = &app,
		.enabledLayerCount = use_layer ? 1 : 0,
		.ppEnabledLayerNames = use_layer ? layers : NULL,
	};
	VkInstance inst = VK_NULL_HANDLE;
	VkResult res = CreateInstance(&ici, NULL, &inst);
	if (res != VK_SUCCESS)
		DIE("vkCreateInstance", res);

#define LOAD_I(n) PFN_vk##n n = (PFN_vk##n)gipa(inst, "vk" #n)
	LOAD_I(DestroyInstance);
	LOAD_I(EnumeratePhysicalDevices);
	LOAD_I(GetPhysicalDeviceProperties);
	LOAD_I(GetPhysicalDeviceProperties2);
	LOAD_I(GetPhysicalDeviceFeatures2);
	LOAD_I(GetPhysicalDeviceMemoryProperties);
	LOAD_I(GetPhysicalDeviceQueueFamilyProperties);
	LOAD_I(CreateDevice);
	LOAD_I(GetDeviceProcAddr);

	uint32_t pd_cnt = 1;
	VkPhysicalDevice phys = VK_NULL_HANDLE;
	res = EnumeratePhysicalDevices(inst, &pd_cnt, &phys);
	if ((res != VK_SUCCESS && res != VK_INCOMPLETE) || !phys)
		DIE("vkEnumeratePhysicalDevices", res);

	VkPhysicalDeviceProperties props;
	GetPhysicalDeviceProperties(phys, &props);

	VkPhysicalDeviceFragmentShadingRateFeaturesKHR vrs_feat = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR,
	};
	VkPhysicalDeviceFeatures2 feat2 = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
		.pNext = &vrs_feat,
	};
	GetPhysicalDeviceFeatures2(phys, &feat2);

	VkPhysicalDeviceFragmentShadingRatePropertiesKHR vrs_props = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_PROPERTIES_KHR,
	};
	VkPhysicalDeviceProperties2 props2 = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
		.pNext = &vrs_props,
	};
	GetPhysicalDeviceProperties2(phys, &props2);

	printf("gpu=%s api=%u.%u.%u vrs_pipe=%u vrs_prim=%u vrs_att=%u max_frag=%ux%u\n",
	       props.deviceName,
	       VK_VERSION_MAJOR(props.apiVersion),
	       VK_VERSION_MINOR(props.apiVersion),
	       VK_VERSION_PATCH(props.apiVersion),
	       vrs_feat.pipelineFragmentShadingRate,
	       vrs_feat.primitiveFragmentShadingRate,
	       vrs_feat.attachmentFragmentShadingRate,
	       vrs_props.maxFragmentSize.width,
	       vrs_props.maxFragmentSize.height);
	if (probe_only) {
		DestroyInstance(inst, NULL);
		return 0;
	}

	uint32_t qf_cnt = 0;
	GetPhysicalDeviceQueueFamilyProperties(phys, &qf_cnt, NULL);
	VkQueueFamilyProperties *qfs = calloc(qf_cnt, sizeof(*qfs));
	GetPhysicalDeviceQueueFamilyProperties(phys, &qf_cnt, qfs);
	uint32_t qf = 0;
	for (uint32_t i = 0; i < qf_cnt; i++) {
		if (qfs[i].queueFlags & VK_QUEUE_GRAPHICS_BIT) { qf = i; break; }
	}
	free(qfs);

	float prio = 1.0f;
	VkDeviceQueueCreateInfo qci = {
		.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
		.queueFamilyIndex = qf,
		.queueCount = 1,
		.pQueuePriorities = &prio,
	};
	const char *dev_exts[] = { VK_KHR_FRAGMENT_SHADING_RATE_EXTENSION_NAME };
	VkPhysicalDeviceFragmentShadingRateFeaturesKHR en_vrs = {
		.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR,
		.pipelineFragmentShadingRate = VK_TRUE,
	};
	VkDeviceCreateInfo dci = {
		.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
		.pNext = use_direct_vrs ? &en_vrs : NULL,
		.queueCreateInfoCount = 1,
		.pQueueCreateInfos = &qci,
		.enabledExtensionCount = use_direct_vrs ? 1 : 0,
		.ppEnabledExtensionNames = use_direct_vrs ? dev_exts : NULL,
	};
	VkDevice dev = VK_NULL_HANDLE;
	res = CreateDevice(phys, &dci, NULL, &dev);
	if (res != VK_SUCCESS)
		DIE("vkCreateDevice", res);

#define LOAD_D(n) PFN_vk##n n = (PFN_vk##n)GetDeviceProcAddr(dev, "vk" #n)
	LOAD_D(DestroyDevice);
	LOAD_D(GetDeviceQueue);
	LOAD_D(CreateImage);
	LOAD_D(GetImageMemoryRequirements);
	LOAD_D(AllocateMemory);
	LOAD_D(BindImageMemory);
	LOAD_D(CreateImageView);
	LOAD_D(CreateRenderPass);
	LOAD_D(CreateFramebuffer);
	LOAD_D(CreateShaderModule);
	LOAD_D(CreatePipelineLayout);
	LOAD_D(CreateGraphicsPipelines);
	LOAD_D(CreateCommandPool);
	LOAD_D(AllocateCommandBuffers);
	LOAD_D(BeginCommandBuffer);
	LOAD_D(EndCommandBuffer);
	LOAD_D(CmdBeginRenderPass);
	LOAD_D(CmdEndRenderPass);
	LOAD_D(CmdBindPipeline);
	LOAD_D(CmdDraw);
	LOAD_D(CreateFence);
	LOAD_D(WaitForFences);
	LOAD_D(ResetFences);
	LOAD_D(ResetCommandBuffer);
	LOAD_D(QueueSubmit);
	LOAD_D(QueueWaitIdle);
	PFN_vkCmdSetFragmentShadingRateKHR CmdSetVRS = use_direct_vrs
		? (PFN_vkCmdSetFragmentShadingRateKHR)GetDeviceProcAddr(dev, "vkCmdSetFragmentShadingRateKHR")
		: NULL;

	VkQueue queue = VK_NULL_HANDLE;
	GetDeviceQueue(dev, qf, 0, &queue);

	VkPhysicalDeviceMemoryProperties mp;
	GetPhysicalDeviceMemoryProperties(phys, &mp);

	/* Color RGBA8 + Depth D32_SFLOAT offscreen targets (1440x3168). */
	VkImage color_img, depth_img;
	VkImageCreateInfo ici_col = {
		.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
		.imageType = VK_IMAGE_TYPE_2D,
		.format = VK_FORMAT_R8G8B8A8_UNORM,
		.extent = { width, height, 1 },
		.mipLevels = 1, .arrayLayers = 1,
		.samples = VK_SAMPLE_COUNT_1_BIT,
		.tiling = VK_IMAGE_TILING_OPTIMAL,
		.usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
	};
	if ((res = CreateImage(dev, &ici_col, NULL, &color_img)) != VK_SUCCESS)
		DIE("CreateImage color", res);

	VkImageCreateInfo ici_dep = ici_col;
	ici_dep.format = VK_FORMAT_D32_SFLOAT;
	ici_dep.usage = VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT;
	if ((res = CreateImage(dev, &ici_dep, NULL, &depth_img)) != VK_SUCCESS)
		DIE("CreateImage depth", res);

	VkMemoryRequirements mr_c, mr_d;
	GetImageMemoryRequirements(dev, color_img, &mr_c);
	GetImageMemoryRequirements(dev, depth_img, &mr_d);
	VkDeviceMemory mem_c, mem_d;
	VkMemoryAllocateInfo mai_c = {
		.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
		.allocationSize = mr_c.size,
		.memoryTypeIndex = find_mem_type(&mp, mr_c.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT),
	};
	VkMemoryAllocateInfo mai_d = {
		.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
		.allocationSize = mr_d.size,
		.memoryTypeIndex = find_mem_type(&mp, mr_d.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT),
	};
	if ((res = AllocateMemory(dev, &mai_c, NULL, &mem_c)) != VK_SUCCESS) DIE("Alloc color", res);
	if ((res = AllocateMemory(dev, &mai_d, NULL, &mem_d)) != VK_SUCCESS) DIE("Alloc depth", res);
	BindImageMemory(dev, color_img, mem_c, 0);
	BindImageMemory(dev, depth_img, mem_d, 0);

	VkImageView color_view, depth_view;
	VkImageViewCreateInfo ivc = {
		.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
		.image = color_img,
		.viewType = VK_IMAGE_VIEW_TYPE_2D,
		.format = VK_FORMAT_R8G8B8A8_UNORM,
		.subresourceRange = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 },
	};
	if ((res = CreateImageView(dev, &ivc, NULL, &color_view)) != VK_SUCCESS) DIE("View color", res);
	ivc.image = depth_img;
	ivc.format = VK_FORMAT_D32_SFLOAT;
	ivc.subresourceRange.aspectMask = VK_IMAGE_ASPECT_DEPTH_BIT;
	if ((res = CreateImageView(dev, &ivc, NULL, &depth_view)) != VK_SUCCESS) DIE("View depth", res);

	VkAttachmentDescription atts[2] = {
		{
			.format = VK_FORMAT_R8G8B8A8_UNORM,
			.samples = VK_SAMPLE_COUNT_1_BIT,
			.loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
			.storeOp = VK_ATTACHMENT_STORE_OP_STORE,
			.stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
			.stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
			.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
			.finalLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
		},
		{
			.format = VK_FORMAT_D32_SFLOAT,
			.samples = VK_SAMPLE_COUNT_1_BIT,
			.loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
			.storeOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
			.stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
			.stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
			.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
			.finalLayout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
		},
	};
	VkAttachmentReference col_ref = { 0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
	VkAttachmentReference dep_ref = { 1, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL };
	VkSubpassDescription sp = {
		.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
		.colorAttachmentCount = 1,
		.pColorAttachments = &col_ref,
		.pDepthStencilAttachment = &dep_ref,
	};
	VkRenderPassCreateInfo rpci = {
		.sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
		.attachmentCount = 2,
		.pAttachments = atts,
		.subpassCount = 1,
		.pSubpasses = &sp,
	};
	VkRenderPass rp;
	if ((res = CreateRenderPass(dev, &rpci, NULL, &rp)) != VK_SUCCESS) DIE("CreateRenderPass", res);

	VkImageView fb_views[2] = { color_view, depth_view };
	VkFramebufferCreateInfo fbci = {
		.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
		.renderPass = rp,
		.attachmentCount = 2,
		.pAttachments = fb_views,
		.width = width, .height = height, .layers = 1,
	};
	VkFramebuffer fb;
	if ((res = CreateFramebuffer(dev, &fbci, NULL, &fb)) != VK_SUCCESS) DIE("CreateFramebuffer", res);

	VkShaderModule vs, fs;
	VkShaderModuleCreateInfo smci = {
		.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
		.codeSize = sizeof(CHAOS_VERT_SPV),
		.pCode = CHAOS_VERT_SPV,
	};
	if ((res = CreateShaderModule(dev, &smci, NULL, &vs)) != VK_SUCCESS) DIE("CreateShader VS", res);
	smci.codeSize = sizeof(CHAOS_FRAG_SPV);
	smci.pCode = CHAOS_FRAG_SPV;
	if ((res = CreateShaderModule(dev, &smci, NULL, &fs)) != VK_SUCCESS) DIE("CreateShader FS", res);

	VkPipelineLayoutCreateInfo plci = { .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO };
	VkPipelineLayout pl;
	if ((res = CreatePipelineLayout(dev, &plci, NULL, &pl)) != VK_SUCCESS) DIE("PipelineLayout", res);

	VkPipelineShaderStageCreateInfo stages[2] = {
		{ .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = vs, .pName = "main" },
		{ .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = fs, .pName = "main" },
	};
	VkPipelineVertexInputStateCreateInfo vi = { .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO };
	VkPipelineInputAssemblyStateCreateInfo ia = {
		.sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
		.topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
	};
	VkViewport vp = { 0, 0, (float)width, (float)height, 0.0f, 1.0f };
	VkRect2D sc = { { 0, 0 }, { width, height } };
	VkPipelineViewportStateCreateInfo vps = {
		.sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
		.viewportCount = 1, .pViewports = &vp,
		.scissorCount = 1, .pScissors = &sc,
	};
	VkPipelineRasterizationStateCreateInfo rs = {
		.sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
		.polygonMode = VK_POLYGON_MODE_FILL,
		.cullMode = VK_CULL_MODE_NONE,
		.frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE,
		.lineWidth = 1.0f,
	};
	VkPipelineMultisampleStateCreateInfo ms = {
		.sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
		.rasterizationSamples = VK_SAMPLE_COUNT_1_BIT,
	};
	VkPipelineDepthStencilStateCreateInfo ds_3d = {
		.sType = VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO,
		.depthTestEnable = VK_TRUE,
		.depthWriteEnable = VK_TRUE,
		.depthCompareOp = VK_COMPARE_OP_ALWAYS,
	};
	VkPipelineDepthStencilStateCreateInfo ds_ui = {
		.sType = VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO,
		.depthTestEnable = VK_FALSE,
		.depthWriteEnable = VK_FALSE,
	};
	VkPipelineColorBlendAttachmentState cba = {
		.colorWriteMask = VK_COLOR_COMPONENT_R_BIT | VK_COLOR_COMPONENT_G_BIT |
				  VK_COLOR_COMPONENT_B_BIT | VK_COLOR_COMPONENT_A_BIT,
	};
	VkPipelineColorBlendStateCreateInfo cb = {
		.sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
		.attachmentCount = 1,
		.pAttachments = &cba,
	};
	VkDynamicState dyn_vrs = VK_DYNAMIC_STATE_FRAGMENT_SHADING_RATE_KHR;
	VkPipelineDynamicStateCreateInfo dyn_direct = {
		.sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
		.dynamicStateCount = 1,
		.pDynamicStates = &dyn_vrs,
	};

	VkGraphicsPipelineCreateInfo gpcis[2] = {
		{
			/* Pipeline 0: 3D geometry pass (depthTest=TRUE -> M14 VRS target!) */
			.sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
			.stageCount = 2, .pStages = stages,
			.pVertexInputState = &vi, .pInputAssemblyState = &ia,
			.pViewportState = &vps, .pRasterizationState = &rs,
			.pMultisampleState = &ms, .pDepthStencilState = &ds_3d,
			.pColorBlendState = &cb,
			.pDynamicState = use_direct_vrs ? &dyn_direct : NULL,
			.layout = pl, .renderPass = rp, .subpass = 0,
		},
		{
			/* Pipeline 1: 2D UI overlay pass (depthTest=FALSE -> preserved at 1x1!) */
			.sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
			.stageCount = 2, .pStages = stages,
			.pVertexInputState = &vi, .pInputAssemblyState = &ia,
			.pViewportState = &vps, .pRasterizationState = &rs,
			.pMultisampleState = &ms, .pDepthStencilState = &ds_ui,
			.pColorBlendState = &cb,
			.layout = pl, .renderPass = rp, .subpass = 0,
		},
	};
	VkPipeline pipes[2];
	if ((res = CreateGraphicsPipelines(dev, VK_NULL_HANDLE, 2, gpcis, NULL, pipes)) != VK_SUCCESS)
		DIE("CreateGraphicsPipelines", res);

	VkCommandPoolCreateInfo cpci = {
		.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
		.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
		.queueFamilyIndex = qf,
	};
	VkCommandPool cpool;
	if ((res = CreateCommandPool(dev, &cpci, NULL, &cpool)) != VK_SUCCESS) DIE("CreateCommandPool", res);

	VkCommandBufferAllocateInfo cbai = {
		.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
		.commandPool = cpool,
		.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
		.commandBufferCount = 1,
	};
	VkCommandBuffer cmd;
	if ((res = AllocateCommandBuffers(dev, &cbai, &cmd)) != VK_SUCCESS) DIE("AllocCmdBuf", res);

	VkFenceCreateInfo fci = { .sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO };
	VkFence fence;
	if ((res = CreateFence(dev, &fci, NULL, &fence)) != VK_SUCCESS) DIE("CreateFence", res);

	VkClearValue clears[2] = {
		{ .color = { { 0.0f, 0.0f, 0.0f, 1.0f } } },
		{ .depthStencil = { 1.0f, 0 } },
	};

	/* Warmup 3 frames, then timed loop for `secs` seconds. */
	double t_start = 0.0;
	double gpu_ms_sum = 0.0;
	int frames = 0;
	for (int iter = -3; ; iter++) {
		double f0 = now_ms();
		if (iter == 0)
			t_start = f0;
		ResetCommandBuffer(cmd, 0);
		VkCommandBufferBeginInfo bi = {
			.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
			.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
		};
		BeginCommandBuffer(cmd, &bi);
		VkRenderPassBeginInfo rpbi = {
			.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
			.renderPass = rp, .framebuffer = fb,
			.renderArea = { { 0, 0 }, { width, height } },
			.clearValueCount = 2, .pClearValues = clears,
		};
		CmdBeginRenderPass(cmd, &rpbi, VK_SUBPASS_CONTENTS_INLINE);

		/* 3D geometry draws (depth enabled). */
		CmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipes[0]);
		if (use_direct_vrs && CmdSetVRS) {
			VkExtent2D ext = { direct_w, direct_h };
			VkFragmentShadingRateCombinerOpKHR ops[2] = {
				VK_FRAGMENT_SHADING_RATE_COMBINER_OP_KEEP_KHR,
				VK_FRAGMENT_SHADING_RATE_COMBINER_OP_KEEP_KHR,
			};
			CmdSetVRS(cmd, &ext, ops);
		}
		for (int d = 0; d < draws_per_frame; d++)
			CmdDraw(cmd, 3, 1, 0, 0);

		/* 2D UI draw (depth disabled -> must stay 1x1). */
		CmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipes[1]);
		CmdDraw(cmd, 3, 1, 0, 0);

		CmdEndRenderPass(cmd);
		EndCommandBuffer(cmd);

		VkSubmitInfo si = {
			.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
			.commandBufferCount = 1,
			.pCommandBuffers = &cmd,
		};
		if ((res = QueueSubmit(queue, 1, &si, fence)) != VK_SUCCESS)
			DIE("QueueSubmit", res);
		WaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX);
		ResetFences(dev, 1, &fence);

		if (iter >= 0) {
			double gpu_ms = now_ms() - f0;
			gpu_ms_sum += gpu_ms;
			frames++;
			if (target_fps > 0) {
				double next_t = t_start + (double)frames * (1000.0 / (double)target_fps);
				double rem = next_t - now_ms();
				if (rem > 0.2)
					usleep((useconds_t)(rem * 1000.0));
			}
			double elapsed = now_ms() - t_start;
			if (elapsed >= (double)secs * 1000.0) {
				printf("result: mode=%s frames=%d elapsed_ms=%.1f avg_gpu_ms=%.2f avg_frame_ms=%.2f fps=%.1f\n",
				       use_layer ? "layer(VK_LAYER_CHAOS_vrs)" :
				       (use_direct_vrs ? (direct_w == 2 && direct_h == 2 ? "direct_2x2" :
							  direct_w == 2 ? "direct_2x1" : "direct_1x1")
						       : "baseline_1x1"),
				       frames, elapsed, gpu_ms_sum / frames, elapsed / frames,
				       (double)frames * 1000.0 / elapsed);
				break;
			}
		}
	}

	QueueWaitIdle(queue);
	DestroyDevice(dev, NULL);
	DestroyInstance(inst, NULL);
	dlclose(vk_so);
	return 0;
}
