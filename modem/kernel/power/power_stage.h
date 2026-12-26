/* SPDX-License-Identifier: GPL-2.0-only */
/* n105 (W06 step 3): the restore of the MT6315 saved selectors of the former
 * power-restore.ko (a22x_mt6315_restore) is a part of a22x_ccci_modem.
 * stages.inc calls it where the starter inserted that module: first of all,
 * in the module's init. Its debugfs files (a22x_mt6315_restore/status,
 * c18_edge, control) are the same, the starter's power pair uses them as
 * before. */
#ifndef A22X_POWER_STAGE_H
#define A22X_POWER_STAGE_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stdbool.h>
#endif
/* the module's init only: the former init of a22x_mt6315_restore, unchanged but the
 * module notifier it registered */
int a22x_power_stage(void);
/* The former module notifier, now told by the stage control (stages.inc):
 * stage (enum a22x_stage) is about to run (coming) or has failed (!coming),
 * as the module of that stage was COMING before its init and GOING after a
 * failed init. */
void a22x_power_stage_event(int stage, bool coming);
#endif
