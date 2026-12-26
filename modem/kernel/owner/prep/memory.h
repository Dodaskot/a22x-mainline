/* SPDX-License-Identifier: GPL-2.0-only */
#include "a22x_ccci_clear_plan.h"
#include <linux/seq_file.h>
#include "../exp_reset_api.h"
#include "../ccb_access.h"
int a22x_smem_prepare(const struct a22x_clear_plan *plan);
int a22x_smem_initialize(void);
int a22x_smem_verify(void);
int a22x_smem_restart(void);
void a22x_smem_report(struct seq_file *m);
void a22x_smem_cleanup(void);
int a22x_smem_exp_copy(void *out, size_t bytes);
