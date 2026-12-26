/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCCI_CLEAR_PLAN_H
#define A22X_CCCI_CLEAR_PLAN_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stddef.h>
#include <stdint.h>
typedef uint32_t u32;
typedef uint64_t u64;
#endif
#define A22X_SMEM_REGIONS 26
#define A22X_CCIF_SRAM_BYTES 512
struct a22x_smem_region { u32 bank, id, offset, size; };
struct a22x_clear_span { u32 bank, id, ap_address, size; };
struct a22x_clear_plan {
	u32 count, total_bytes, mdss_md_address, mdss_size;
	struct a22x_clear_span spans[A22X_SMEM_REGIONS];
	unsigned char ap_sram[A22X_CCIF_SRAM_BYTES];
};
/* Fixed A22 bank apertures and explicit ID-based first-boot policy.
 * Inputs MUST be independently decoded/validated fresh same-boot LK + vendor
 * layout, with DT/no-map reservations and ownership checked by caller.
 * Output is only a CPU-owned plan/template; NO hardware access or publication.
 * Errors preserve *out. Caller exclusively owns nonaliasing inputs/output.
 * Cached CCB aliases must be represented by their single LK aggregate (id1).
 */
int a22x_ccci_plan_first_boot(const struct a22x_smem_region *regions,
			    size_t count, struct a22x_clear_plan *out);
#endif
