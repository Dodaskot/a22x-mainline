/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCB_COLD_H
#define A22X_CCB_COLD_H
#include "ccb_prestart.h"
/* Separate cold initializer. The retained classifier remains forensic only;
 * it never grants cold authority and class3 is not renamed class4. */
struct ccb_cold_state {
    struct ccb_prestart_state base;
    bool before_b_attempted, before_stable;
    size_t before_b_valid_bytes;
    int before_b_read_error, before_b_length_error, before_compare_error;
    u8 before_b[A22X_CCB_CONTROL_SIZE];
};
#define CCB_COLD_STATE_INITIALIZER { .base = CCB_PRESTART_STATE_INITIALIZER }
int ccb_cold_run(struct ccb_cold_state *state,
                 const struct ccb_prestart_ops *ops, void *ctx);
#endif
