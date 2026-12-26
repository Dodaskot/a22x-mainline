/* SPDX-License-Identifier: GPL-2.0-only */
/* n104 (W06 step 2): the one-time CCB preparation of the former
 * cold-initializer.ko (a22x_ccb_cold_init) is a part of a22x_ccci_modem.
 * stages.inc calls it where the starter inserted and removed that module. */
#ifndef A22X_COLD_STAGE_H
#define A22X_COLD_STAGE_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stdbool.h>
#endif
/* once, write "cold": the former init of a22x_ccb_cold_init, unchanged */
int a22x_cold_stage(void);
/* once, write "cold-exit": the former exit (its debugfs directory goes away) */
void a22x_cold_exit_stage(void);
/* the stage "hs1" (the former a22x_ccci_first_hs1.ko) has been entered */
bool a22x_stage_hs1_entered(void);
#endif
