/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCISM_PROFILE_H
#define A22X_CCISM_PROFILE_H
#include "runtime.h"
#define A22X_CCISM_MD_BASE (a22x_mem.ccism_md)
#define A22X_CCISM_AP_PHYS (a22x_mem.ccism_ap)
#define A22X_CCISM_BYTES 0x8000U
/* Requires the baseline profile to be installed first (ID14 still 1/0/0). */
int a22x_diag_ccism_profile(const struct a22x_hs1 *md, struct a22x_runtime_cap caps[64]);
#endif
