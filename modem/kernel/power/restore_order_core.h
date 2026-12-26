/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_RESTORE_ORDER_CORE_H
#define A22X_RESTORE_ORDER_CORE_H
#include "pmif_read_core.h"
enum restore_stage {
 RESTORE_GATE, RESTORE_BEFORE,
 RESTORE_OFF_BUCK4, RESTORE_BUCK4_WRITE, RESTORE_BUCK4_READBACK,
 RESTORE_OFF_BUCK1, RESTORE_BUCK1_WRITE, RESTORE_BUCK1_READBACK,
 RESTORE_OFF_VPU, RESTORE_VPU_WRITE, RESTORE_VPU_READBACK,
 RESTORE_AFTER, RESTORE_FINAL_OFF, RESTORE_RELEASE,
 RESTORE_STAGE_COUNT
};
struct restore_order_state { bool defaults_ready, quarantined; unsigned int attempts; };
struct restore_order_evidence {
 bool accepted, complete, attempted[RESTORE_STAGE_COUNT];
 int result[RESTORE_STAGE_COUNT], error;
 unsigned int epoch;
};
typedef int (*restore_step_fn)(void *ctx, enum restore_stage stage);
int restore_order_run(struct restore_order_state *state, unsigned int epoch,
                      restore_step_fn step, void *ctx,
                      struct restore_order_evidence *e);
#endif
