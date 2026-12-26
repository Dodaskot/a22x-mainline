// SPDX-License-Identifier: GPL-2.0-only
#include "a22x_ccci_mpu.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/module.h>
#else
#include <errno.h>
#endif

int a22x_ccci_nc_mpu_layout(u32 ap_base, u32 md_base, u32 lk_usable,
			  u32 dt_reservation, u32 secure_md_start,
			  u32 secure_size, struct a22x_ccci_nc_mpu *out)
{
	struct a22x_ccci_nc_mpu layout;

	if (!out || !ap_base || !md_base || !lk_usable || !secure_size)
		return -EINVAL;
	/* This A22 handoff uses 64KiB-granular bank and secure-tail bounds. */
	if ((ap_base | md_base | lk_usable | dt_reservation |
	     secure_md_start | secure_size) & 0xffff)
		return -EINVAL;
	if (dt_reservation > (u32)~0U - ap_base ||
	    dt_reservation > (u32)~0U - md_base)
		return -EOVERFLOW;
	if (lk_usable >= dt_reservation ||
	    secure_size != dt_reservation - lk_usable)
		return -ERANGE;
	/* Exactly adjacent, covers DT tail, no gap or overlap with AP buffers. */
	if (secure_md_start != md_base + lk_usable)
		return -ERANGE;
	layout.md_start = md_base;
	layout.advertised_size = dt_reservation;
	layout.ap_usable_size = lk_usable;
	layout.secure_ap_start = ap_base + lk_usable;
	layout.secure_size = secure_size;
	*out = layout;
	return 0;
}

#ifdef __KERNEL__
EXPORT_SYMBOL_GPL(a22x_ccci_nc_mpu_layout);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("A22x bounded noncached CCCI MPU descriptor calculation");
#endif
