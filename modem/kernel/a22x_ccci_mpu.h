/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCCI_MPU_H
#define A22X_CCCI_MPU_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stdint.h>
typedef uint32_t u32;
#endif

struct a22x_ccci_nc_mpu {
	u32 md_start;
	u32 advertised_size;
	u32 ap_usable_size;
	u32 secure_ap_start;
	u32 secure_size;
};

/* Inputs must be fresh same-boot DT/LK and ATF metadata-register snapshots.
 * smc_ret is intentionally NOT an input: ATF request10 returns SCP status.
 * Secure tail is included in MPU description but never AP-mapped/cleared.
 * Pure calculation, no hardware or memory access. Error preserves output.
 */
int a22x_ccci_nc_mpu_layout(u32 ap_base, u32 md_base, u32 lk_usable,
			  u32 dt_reservation, u32 secure_md_start,
			  u32 secure_size, struct a22x_ccci_nc_mpu *out);
#endif
