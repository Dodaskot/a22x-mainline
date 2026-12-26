/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCCI_CYCLE_API_H
#define A22X_CCCI_CYCLE_API_H
#include <linux/types.h>
int a22x_ccci_reprepare(void);
int a22x_ccci_prep_verify(void);
int a22x_ccci_cycle_claim(void);
void a22x_ccci_cycle_release(void);
int a22x_ccci_cycle_exp_copy(void *out, size_t bytes);
#endif
