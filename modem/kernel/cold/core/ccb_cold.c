// SPDX-License-Identifier: GPL-2.0-only
#include "ccb_cold.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif

static int callback_error(int error) { return error > 0 ? -EIO : error; }
static int exact_length(size_t length)
{
    return length > A22X_CCB_CONTROL_SIZE ? -EOVERFLOW :
           length == A22X_CCB_CONTROL_SIZE ? 0 : -EMSGSIZE;
}
static bool claim_attempt(ccb_attempt_t *claim)
{
#ifdef __KERNEL__
    return atomic_cmpxchg(claim, 0, 1) == 0;
#else
    unsigned int unclaimed = 0;
    return atomic_compare_exchange_strong(claim, &unclaimed, 1);
#endif
}

int ccb_cold_run(struct ccb_cold_state *cold,
                 const struct ccb_prestart_ops *ops, void *ctx)
{
    struct ccb_prestart_state *s;
    int rc;
    if (!cold) return -EINVAL;
    s = &cold->base;
    if (!claim_attempt(&s->attempt_claim)) return -EALREADY;
    if (!ops || !ops->acquire || !ops->check_off || !ops->read1280 ||
        !ops->write1280 || !ops->barrier || !ops->release) {
        s->argument_error = s->result = -EINVAL;
        return s->result;
    }
    s->builder_error = a22x_ccb_control_image(s->image, sizeof(s->image));
    if (s->builder_error) return s->result = s->builder_error;
    s->acquire_attempted = true;
    s->acquire_error = ops->acquire(ctx);
    rc = callback_error(s->acquire_error);
    if (rc) goto release;
    s->resources_acquired = true;
    s->initial_off_attempted = true;
    s->initial_off_error = ops->check_off(ctx);
    rc = callback_error(s->initial_off_error);
    if (rc) goto release;
    s->before_attempted = true;
    s->before_read_error = ops->read1280(ctx, s->before, sizeof(s->before),
                                        &s->before_valid_bytes);
    s->before_length_error = exact_length(s->before_valid_bytes);
    rc = callback_error(s->before_read_error);
    if (!rc) rc = s->before_length_error;
    if (rc) goto release;
    /* Record unchanged retained classification as forensic evidence ONLY. */
    s->preimage = a22x_ccb_classify(s->before, s->image, sizeof(s->before));
    cold->before_b_attempted = true;
    cold->before_b_read_error = ops->read1280(ctx, cold->before_b,
            sizeof(cold->before_b), &cold->before_b_valid_bytes);
    cold->before_b_length_error = exact_length(cold->before_b_valid_bytes);
    rc = callback_error(cold->before_b_read_error);
    if (!rc) rc = cold->before_b_length_error;
    if (rc) goto release;
    if (memcmp(s->before, cold->before_b, sizeof(s->before))) {
        rc = cold->before_compare_error = -EUCLEAN;
        goto release;
    }
    cold->before_stable = true;
    s->prewrite_off_attempted = true;
    s->prewrite_off_error = ops->check_off(ctx);
    rc = callback_error(s->prewrite_off_error);
    if (rc) goto release;
    /* Stock cold init always replaces the fixed source-owned headers. Old
     * bytes are never consumed as destinations, lengths, geometry or indices. */
    s->write_attempted = true;
    s->write_attempts = 1;
    s->recovery_required = true;
    s->write_error = ops->write1280(ctx, s->image, sizeof(s->image),
                                   &s->write_done_bytes);
    s->write_length_error = exact_length(s->write_done_bytes);
    rc = callback_error(s->write_error);
    if (!rc) rc = s->write_length_error;
    if (rc) goto release;
    s->barrier_attempted = true;
    s->barrier_error = (ops->barrier)(ctx);
    rc = callback_error(s->barrier_error);
    if (rc) goto release;
    s->readback_attempted = true;
    s->readback_read_error = ops->read1280(ctx, s->readback, sizeof(s->readback),
                                         &s->readback_valid_bytes);
    s->readback_length_error = exact_length(s->readback_valid_bytes);
    s->postread_off_attempted = true;
    s->postread_off_error = ops->check_off(ctx);
    rc = callback_error(s->readback_read_error);
    if (!rc) rc = s->readback_length_error;
    if (!rc && memcmp(s->readback, s->image, sizeof(s->image)))
        rc = s->readback_compare_error = -EUCLEAN;
    if (!rc) rc = callback_error(s->postread_off_error);
release:
    s->release_attempted = true;
    s->release_error = ops->release(ctx);
    if (!rc) rc = callback_error(s->release_error);
    s->completed = rc == 0;
    if (s->completed) s->recovery_required = false;
    s->result = rc;
    return rc;
}
