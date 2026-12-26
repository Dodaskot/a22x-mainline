/* SPDX-License-Identifier: GPL-2.0-only */
/* n103 (W06 step 1): the owner of the first start (the former modules
 * a22x_ccci_memory_prep and a22x_ccci_first_hs1) is a part of this module.
 * Its two stages are called by stages.inc, at the places where the starter
 * inserted those two modules. */
#ifndef A22X_OWNER_STAGES_H
#define A22X_OWNER_STAGES_H
#include <linux/types.h>
extern bool a22x_owner_run_test;
/* once, on the write "prep" (n105; up to n104 in module_init): the former
 * init of a22x_ccci_memory_prep */
int a22x_owner_prep_stage(void);
/* once, after the module's init: the former init of a22x_ccci_first_hs1 */
int a22x_owner_hs1_stage(void);
/* the CCIF data interrupt action is the one requested by the stage above */
bool a22x_owner_hs1_irq_ours(unsigned int irq, const void *cookie);
#endif
