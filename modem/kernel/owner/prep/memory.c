// SPDX-License-Identifier: GPL-2.0-only
/* First-boot shared DRAM initialization. No MD image, protected-region reads,
 * NV partitions, IRQs or boot release. Mappings acquired before any writes.
 * Successful/partially written state requires reboot, not a pretend rollback.
 */
#include "memory.h"
#include "a22x_ccci_ring_layout.h"
#include "rings.h"
#include <linux/io.h>
#include <linux/ioport.h>
#include <linux/jiffies.h>
#include <linux/mm.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/sched.h>
#include <linux/slab.h>
#include <linux/vmalloc.h>

static const struct a22x_clear_plan *layout;
static void __iomem *maps[A22X_SMEM_REGIONS];
static bool claimed[A22X_SMEM_REGIONS];
static void *normal, *exception, *scratch;
static size_t normal_used, exception_used;
static unsigned int cleared, published, verified_passes;
static u32 verified_bytes, bad_span = ~0U, bad_offset = ~0U;
static const u32 normal_capacity = 0xb4400, exception_capacity = 0x1e400;
static bool warm_restart;
static unsigned int restart_count;

/* Caller has stopped all AP consumers and verified MD1 reset/isolation.
 * Match vendor ccci_ringbuf_reset: reset indices, preserve payload and all
 * other shared memory (including modem NVRAM cache). Validate BOTH ring sets
 * before changing either. The first-boot zeroing path must not be reused.
 */
static int restart_rings(bool write_indices, bool verify_indices)
{
	unsigned int i, q;

	for (i = 0; i < layout->count; i++) {
		const struct a22x_clear_span *s = &layout->spans[i];
		const struct a22x_ccci_ring_size *sizes;
		u32 off = 0;

		if (s->bank || (s->id != 19 && s->id != 20))
			continue;
		sizes = s->id == 19 ? normal_sizes : exception_sizes;
		for (q = 0; q < A22X_CCCI_RING_COUNT; q++) {
			u32 length = 40 + sizes[q].rx + sizes[q].tx;
			void __iomem *ring = maps[i] + off;
			static const u32 indices[] = {8, 12, 20, 24};
			unsigned int k;

			if (off > s->size || length > s->size - off)
				return -ERANGE;
			if (readl(ring) != 0xee0000ee || readl(ring + 4) != 0xee0000ee ||
			    readl(ring + 16) != sizes[q].rx || readl(ring + 28) != sizes[q].tx ||
			    readl(ring + length - 8) != 0xff0000ff ||
			    readl(ring + length - 4) != 0xff0000ff)
				return -EIO;
			for (k = 0; k < ARRAY_SIZE(indices); k++) {
				if (write_indices)
					writel(0, ring + indices[k]);
				if (verify_indices && readl(ring + indices[k]))
					return -EIO;
			}
			off += length;
		}
	}
	return 0;
}

int a22x_smem_restart(void)
{
	int ret = restart_rings(false, false);

	if (ret)
		return ret;
	warm_restart = true;
	ret = restart_rings(true, false);
	wmb();
	if (!ret)
		ret = restart_rings(false, true);
	if (!ret)
		restart_count++;
	return ret;
}

static int bank_check(const char *suffix, resource_size_t base, resource_size_t size)
{
	struct device_node *parent, *child;
	struct resource res;
	unsigned int matches = 0;
	int ret = -ENODEV;

	parent = of_find_node_by_path("/reserved-memory");
	if (!parent)
		return -ENODEV;
	for_each_child_of_node(parent, child) {
		if (!strstr(child->name, suffix))
			continue;
		matches++;
		ret = of_address_to_resource(child, 0, &res);
		if (ret || res.start != base || resource_size(&res) != size ||
		    !of_property_read_bool(child, "no-map")) {
			ret = ret ? ret : -EINVAL;
			break;
		}
	}
	if (child)
		of_node_put(child);
	of_node_put(parent);
	return matches == 1 ? ret : -EINVAL;
}

void a22x_smem_cleanup(void)
{
	unsigned int i;

	for (i = 0; i < A22X_SMEM_REGIONS; i++) {
		if (maps[i]) {
			iounmap(maps[i]);
			maps[i] = NULL;
		}
		if (claimed[i]) {
			release_mem_region(layout->spans[i].ap_address, layout->spans[i].size);
			claimed[i] = false;
		}
	}
	vfree(normal);
	vfree(exception);
	kfree(scratch);
	normal = exception = scratch = NULL;
}

int a22x_smem_prepare(const struct a22x_clear_plan *plan)
{
	unsigned int i, ring_count = 0;
	int ret;

	/* Fail closed if this board's checked-in profile has drifted. */
	if (!plan || plan->count != 18 || plan->total_bytes != 0x289aa80)
		return -EINVAL;
	layout = plan;
	ret = bank_check("ap_md_nc_smem", 0x8e000000, 0x1c0000);
	if (!ret)
		ret = bank_check("ap_md_c_smem", 0x8a000000, 0x2960000);
	if (ret)
		return ret;
	normal = vzalloc(normal_capacity);
	exception = vzalloc(exception_capacity);
	scratch = kmalloc(4096, GFP_KERNEL);
	if (!normal || !exception || !scratch) {
		ret = -ENOMEM;
		goto fail;
	}
	ret = a22x_ccci_build_rings(normal, normal_capacity, normal_sizes, 16, &normal_used);
	if (!ret)
		ret = a22x_ccci_build_rings(exception, exception_capacity, exception_sizes, 16, &exception_used);
	if (ret)
		goto fail;
	if (normal_used != 0xb4280 || exception_used != 0x1e280) {
		ret = -EINVAL;
		goto fail;
	}
	for (i = 0; i < layout->count; i++) {
		const struct a22x_clear_span *s = &layout->spans[i];
		/* Never include the external secure tail, even if DT reserves it. */
		u32 base = s->bank ? 0x8a000000 : 0x8e000000;
		u32 end = s->bank ? 0x8c960000 : 0x8e1b0000;
		if (s->bank > 1 || !s->size || s->ap_address < base ||
		    s->ap_address >= end || s->size > end - s->ap_address) {
			ret = -ERANGE;
			goto fail;
		}
		if (!s->bank && (s->id == 19 || s->id == 20)) {
			u32 size = s->id == 19 ? normal_capacity : exception_capacity;
			u32 address = s->id == 19 ? 0x8e0d6000 : 0x8e18a400;
			if (s->size != size || s->ap_address != address) {
				ret = -EINVAL;
				goto fail;
			}
			ring_count++;
		}
		if (region_intersects(s->ap_address, s->size, IORESOURCE_SYSTEM_RAM,
				      IORES_DESC_NONE) != REGION_DISJOINT) {
			ret = -EBUSY;
			goto fail;
		}
		if (!request_mem_region(s->ap_address, s->size, "a22x-ccci-smem-test")) {
			ret = -EBUSY;
			goto fail;
		}
		claimed[i] = true;
		/* Same write-combine attributes as vendor ccci_map_phy_addr().
		 * Map each allowed span, never the entire bank or secure tail.
		 */
		maps[i] = ioremap_wc(s->ap_address, s->size);
		if (!maps[i]) {
			ret = -ENOMEM;
			goto fail;
		}
	}
	if (ring_count != 2) {
		ret = -EINVAL;
		goto fail;
	}
	return 0;
fail:
	a22x_smem_cleanup();
	return ret;
}

int a22x_smem_verify(void)
{
	unsigned long deadline = jiffies + msecs_to_jiffies(20000);
	unsigned int i;
	int ret;

	if (warm_restart) {
		ret = restart_rings(false, true);
		if (!ret)
			verified_passes++;
		return ret;
	}

	verified_bytes = 0;
	bad_span = bad_offset = ~0U;
	rmb();
	for (i = 0; i < layout->count; i++) {
		const struct a22x_clear_span *s = &layout->spans[i];
		const unsigned char *expected = NULL;
		u32 offset;
		if (!s->bank && s->id == 19)
			expected = normal;
		if (!s->bank && s->id == 20)
			expected = exception;
		for (offset = 0; offset < s->size; offset += 4096) {
			u32 len = min_t(u32, 4096, s->size - offset);
			bool mismatch;
			if (time_after(jiffies, deadline))
				return -ETIMEDOUT;
			memcpy_fromio(scratch, maps[i] + offset, len);
			mismatch = expected ? memcmp(scratch, expected + offset, len) != 0 :
				memchr_inv(scratch, 0, len) != NULL;
			if (mismatch) {
				bad_span = i;
				bad_offset = offset;
				return -EIO;
			}
			verified_bytes += len;
			cond_resched();
		}
	}
	verified_passes++;
	return 0;
}

int a22x_smem_initialize(void)
{
	unsigned long deadline = jiffies + msecs_to_jiffies(20000);
	unsigned int i;

	for (i = 0; i < layout->count; i++) {
		const struct a22x_clear_span *s = &layout->spans[i];
		u32 offset;
		for (offset = 0; offset < s->size; offset += 4096) {
			if (time_after(jiffies, deadline))
				return -ETIMEDOUT;
			memset_io(maps[i] + offset, 0, min_t(u32, 4096, s->size - offset));
			cond_resched();
		}
		cleared++;
	}
	wmb();
	for (i = 0; i < layout->count; i++) {
		const struct a22x_clear_span *s = &layout->spans[i];
		if (!s->bank && (s->id == 19 || s->id == 20)) {
			/* Include each allocation's384byte already-zero slack. */
			memcpy_toio(maps[i], s->id == 19 ? normal : exception, s->size);
			published++;
		}
	}
	wmb();
	return a22x_smem_verify();
}

void a22x_smem_report(struct seq_file *m)
{
	seq_printf(m, "dram_cleared=%u rings_published=%u verified_passes=%u verified_bytes=0x%x bad_span=%u bad_offset=0x%x\n",
		   cleared, published, verified_passes, verified_bytes, bad_span, bad_offset);
	seq_printf(m, "normal_used=0x%zx normal_allocation=0x%x exception_used=0x%zx exception_allocation=0x%x\n",
		   normal_used, normal_capacity, exception_used, exception_capacity);
	seq_printf(m, "warm_restart=%u restart_count=%u\n", warm_restart, restart_count);
}

#include "exp_memory.inc"

#include "exp_reset_memory.inc"

#include "ccb_admission.inc"
#include "ccb_memory.inc"

#include "exp_control_memory.inc"
