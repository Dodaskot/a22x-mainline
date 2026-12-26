// SPDX-License-Identifier: GPL-2.0-only
#include "a22x_ccci_clear_plan.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/module.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif

/* Flags are not supplied by the caller: protected IDs cannot be cleared by
 * changing an input flag. The external secure tail is outside NC usable size.
 */
static const u32 ids[2][21] = {
	{10, 27, 31, 36, 29, 12, 13, 18, 14, 15, 33, 0, 16, 4, 7, 8, 9, 19, 20, 34, 35},
	{22, 32, 1, 28, 24},
};
static const u32 entries[] = {21, 5};
static const u32 ap_base[] = {0x8e000000, 0x8a000000};
static const u32 limit[] = {0x1b0000, 0x2960000};
static int preserve(u32 bank, u32 id)
{
	return bank ? id == 22 || id == 24 :
		id == 36 || id == 29 || id == 4 || id == 9;
}
static void put_le32(unsigned char *p, u32 x)
{
	p[0] = x; p[1] = x >> 8; p[2] = x >> 16; p[3] = x >> 24;
}

int a22x_ccci_plan_first_boot(const struct a22x_smem_region *regions,
			    size_t count, struct a22x_clear_plan *out)
{
	struct a22x_clear_plan plan = {0};
	u64 seen[2] = {0};
	size_t i, j;

	if (!regions || !out || count != A22X_SMEM_REGIONS)
		return -EINVAL;
	/* Validate ALL rows, including preserved/empty ones, before output. */
	for (i = 0; i < count; i++) {
		const struct a22x_smem_region *r = &regions[i];
		if (r->bank > 1 || r->id >= 64)
			return -EINVAL;
		for (j = 0; j < entries[r->bank]; j++)
			if (r->id == ids[r->bank][j])
				break;
		if (j == entries[r->bank] || (seen[r->bank] & ((u64)1 << r->id)))
			return -EINVAL;
		seen[r->bank] |= (u64)1 << r->id;
		if (r->offset > limit[r->bank] || r->size > limit[r->bank] - r->offset)
			return -ERANGE;
		if ((r->offset | r->size) & 3)
			return -EINVAL;
		for (j = 0; j < i; j++) {
			const struct a22x_smem_region *s = &regions[j];
			if (r->bank == s->bank && r->size && s->size &&
			    r->offset < s->offset + s->size &&
			    s->offset < r->offset + r->size)
				return -EINVAL;
		}
		if (!r->bank && r->id == 13) {
			if (r->size < 72)
				return -ERANGE;
			plan.mdss_md_address = 0x40000000 + r->offset;
			plan.mdss_size = r->size;
		}
	}
	/* Exact count + uniqueness + allowed IDs implies the complete ID set. */
	if (!plan.mdss_size)
		return -EINVAL;
	for (i = 0; i < count; i++) {
		const struct a22x_smem_region *r = &regions[i];
		struct a22x_clear_span *s;
		if (!r->size || preserve(r->bank, r->id))
			continue;
		s = &plan.spans[plan.count++];
		s->bank = r->bank;
		s->id = r->id;
		s->ap_address = ap_base[r->bank] + r->offset;
		s->size = r->size;
		plan.total_bytes += r->size; /* bounded by two disjoint apertures */
	}
	put_le32(plan.ap_sram + 500, 0x7274626e);
	put_le32(plan.ap_sram + 504, plan.mdss_md_address);
	put_le32(plan.ap_sram + 508, plan.mdss_size);
	memcpy(out, &plan, sizeof(plan));
	return 0;
}
#ifdef __KERNEL__
#endif
