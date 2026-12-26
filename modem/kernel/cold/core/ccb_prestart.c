// SPDX-License-Identifier: GPL-2.0-only
#include "ccb_prestart.h"
/* Builder/table extracted unchanged from ccb_builder.c; source SHA256:
 * 1568efdb6c9c9b73d2a5341204e440074c7d0a6fbdb2ad1ba0b806ce233e198a
 * Only the surrounding include list is adapted for this independent core. */
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif

/* n104 (W06 step 2): the builder a22x_ccb_control_image() and its table are
 * those of ccb_kernel.c (the same function, instruction for instruction, and the
 * same 20 rows: the CCB rows of gear 4, ccb_gear.h). One copy in the module. */

static int callback_error(int error)
{
    return error > 0 ? -EIO : error;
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

static int exact_length_error(size_t length)
{
    if (length > A22X_CCB_CONTROL_SIZE)
        return -EOVERFLOW;
    return length == A22X_CCB_CONTROL_SIZE ? 0 : -EMSGSIZE;
}

static u32 get_le32(const u8 *p)
{
    return (u32)p[0] | ((u32)p[1] << 8) | ((u32)p[2] << 16) | ((u32)p[3] << 24);
}

enum ccb_preimage a22x_ccb_classify(const u8 *before, const u8 *image,
                                   size_t size)
{
    static const u8 dd_guard[4] = {0xaa, 0xcc, 0xbb, 0xdd};
    size_t i;
    bool exact_retained = true;

    if (!before || !image || size != A22X_CCB_CONTROL_SIZE)
        return CCB_PREIMAGE_REJECTED;
    if (!memcmp(before, image, A22X_CCB_CONTROL_SIZE))
        return CCB_PREIMAGE_CPU_INITIAL;
    for (i = 0; i < A22X_CCB_CONTROL_SIZE; ++i) {
        size_t in_half = i % 32;
        u8 expected = in_half < 4 ? dd_guard[in_half] : image[i];
        if (before[i] != expected)
            exact_retained = false;
    }
    if (exact_retained)
        return CCB_PREIMAGE_RETAINED_DD;

    /* Reset-only recognition, never permission to overwrite live CCB.
     * DZC3 MD normal initializer0xeac50c accepts both tail guards for all
     *20rows and installs AA starts; callback0xeaca46 advances AA to DD.
     * Geometry is the exact source-built AP geometry, not a capture digest.
     * Four stale indices are opaque u32 values. They are discarded, never
     * dereferenced or resumed. Their zero replacement avoids MD reclaim.
     * Caller must hold exclusive ownership and verified physical reset/off
     * throughout, as ccb_prestart_run and the unchanged adapter enforce.
     */
    for (i = 0; i < A22X_CCB_CONTROL_SIZE; i += 32) {
        u32 start = get_le32(before + i);
        u32 end = get_le32(before + i + 28);

        if ((start != 0xaabbccdd && start != 0xddbbccaa) ||
            (end != 0xeeff0011 && end != 0x1100ffee) ||
            memcmp(before + i + 20, image + i + 20, 8))
            return CCB_PREIMAGE_REJECTED;
    }
    return CCB_PREIMAGE_RESETTABLE_MD;
}

int ccb_prestart_run(struct ccb_prestart_state *s,
                     const struct ccb_prestart_ops *ops, void *ctx)
{
    int rc = 0;

    if (!s)
        return -EINVAL;
    if (!claim_attempt(&s->attempt_claim))
        return -EALREADY;
    /* A consumed attempt stays consumed even if the arguments are invalid. */
    if (!ops || !ops->acquire || !ops->check_off || !ops->read1280 ||
        !ops->write1280 || !ops->barrier || !ops->release) {
        s->argument_error = -EINVAL;
        s->result = -EINVAL;
        return s->result;
    }
    s->builder_error = a22x_ccb_control_image(s->image, sizeof(s->image));
    if (s->builder_error) {
        s->result = s->builder_error;
        return s->result;
    }
    s->acquire_attempted = true;
    s->acquire_error = ops->acquire(ctx);
    rc = callback_error(s->acquire_error);
    if (rc)
        goto release;
    s->resources_acquired = true;

    /* This sample MUST precede the first shared-memory read. */
    s->initial_off_attempted = true;
    s->initial_off_error = ops->check_off(ctx);
    rc = callback_error(s->initial_off_error);
    if (rc)
        goto release;
    s->before_attempted = true;
    s->before_valid_bytes = 0;
    s->before_read_error = ops->read1280(ctx, s->before, sizeof(s->before),
                                        &s->before_valid_bytes);
    s->before_length_error = exact_length_error(s->before_valid_bytes);
    rc = callback_error(s->before_read_error);
    if (!rc)
        rc = s->before_length_error;
    if (rc)
        goto release;
    s->preimage = a22x_ccb_classify(s->before, s->image, sizeof(s->before));
    if (s->preimage == CCB_PREIMAGE_REJECTED) {
        s->preimage_error = -EUCLEAN;
        rc = s->preimage_error;
        goto release;
    }

    s->noop = s->preimage == CCB_PREIMAGE_CPU_INITIAL;
    if (!s->noop) {
        s->prewrite_off_attempted = true;
        s->prewrite_off_error = ops->check_off(ctx);
        rc = callback_error(s->prewrite_off_error);
        if (rc)
            goto release;
        /* Set before entering the adapter: even zero/unknown completion may
         * have changed memory. No error path retries or restores the preimage.
         */
        s->write_attempted = true;
        s->write_attempts = 1;
        s->recovery_required = true;
        s->write_done_bytes = 0;
        s->write_error = ops->write1280(ctx, s->image, sizeof(s->image),
                                       &s->write_done_bytes);
        s->write_length_error = exact_length_error(s->write_done_bytes);
        rc = callback_error(s->write_error);
        if (!rc)
            rc = s->write_length_error;
        if (rc)
            goto release;
        s->barrier_attempted = true;
        s->barrier_error = (ops->barrier)(ctx);
        rc = callback_error(s->barrier_error);
        if (rc)
            goto release;
    }

    /* No-op still needs a fresh full read and final off sample. */
    s->readback_attempted = true;
    s->readback_valid_bytes = 0;
    s->readback_read_error = ops->read1280(ctx, s->readback,
                                          sizeof(s->readback),
                                          &s->readback_valid_bytes);
    s->readback_length_error = exact_length_error(s->readback_valid_bytes);
    s->postread_off_attempted = true;
    s->postread_off_error = ops->check_off(ctx);
    rc = callback_error(s->readback_read_error);
    if (!rc)
        rc = s->readback_length_error;
    if (!rc && memcmp(s->readback, s->image, sizeof(s->image))) {
        s->readback_compare_error = -EUCLEAN;
        rc = s->readback_compare_error;
    }
    if (!rc)
        rc = callback_error(s->postread_off_error);

release:
    s->release_attempted = true;
    s->release_error = ops->release(ctx);
    if (!rc)
        rc = callback_error(s->release_error);
    s->completed = rc == 0;
    if (s->completed)
        s->recovery_required = false;
    s->result = rc;
    return rc;
}

