/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef CCB_PRESTART_H
#define CCB_PRESTART_H

#ifdef __KERNEL__
#include <linux/types.h>
#include <linux/atomic.h>
typedef atomic_t ccb_attempt_t;
#define CCB_ATTEMPT_INIT ATOMIC_INIT(0)
#else
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdatomic.h>
typedef uint8_t u8;
typedef uint32_t u32;
typedef atomic_uint ccb_attempt_t;
#define CCB_ATTEMPT_INIT ATOMIC_VAR_INIT(0)
#endif
#define A22X_CCB_CONTROL_SIZE 1280u
#define CCB_PRESTART_STATE_INITIALIZER { .attempt_claim = CCB_ATTEMPT_INIT }

enum ccb_preimage {
    CCB_PREIMAGE_UNAVAILABLE = 0,
    CCB_PREIMAGE_CPU_INITIAL,
    CCB_PREIMAGE_RETAINED_DD,
    CCB_PREIMAGE_REJECTED,
    CCB_PREIMAGE_RESETTABLE_MD
};

/* PROPOSED, HOST-TESTABLE CORE ONLY: no hardware adapter is admitted.
 * check_off() is a sample, NOT an atomic ownership/exclusion proof.
 * acquire() must provide independent lifecycle admission and exclusive owner
 * protection for the entire operation. Neither that protection nor actual
 * hardware-off semantics is established by these fake-I/O tests.
 *
 * Callbacks return 0 on success, a negative errno on failure. Positive/unknown
 * return values are failures. read1280/write1280 must respect the exact 1280
 * byte range and always report the valid/completed byte count (including error
 * paths). Missing counts default to zero. No padding or payload is accessible.
 * release() is called exactly once if acquire() was called, even on acquire
 * failure; it must handle partial acquisition and must not start the modem.
 */
struct ccb_prestart_ops {
    int (*acquire)(void *ctx);
    int (*check_off)(void *ctx);
    int (*read1280)(void *ctx, u8 *dst, size_t capacity, size_t *valid_bytes);
    int (*write1280)(void *ctx, const u8 *src, size_t length, size_t *done_bytes);
    int (*barrier)(void *ctx);
    int (*release)(void *ctx);
};

struct ccb_prestart_state {
    /* Initialize once with the macro; there is intentionally no reset API.
     * Concurrent duplicate calls return -EALREADY without changing evidence;
     * callers must await the original call before reading its result fields.
     */
    ccb_attempt_t attempt_claim;
    int result;
    enum ccb_preimage preimage;
    bool acquire_attempted, resources_acquired, release_attempted;
    bool initial_off_attempted, prewrite_off_attempted, postread_off_attempted;
    bool before_attempted, write_attempted, barrier_attempted, readback_attempted;
    bool recovery_required, completed, noop;
    unsigned int write_attempts;
    size_t before_valid_bytes, write_done_bytes, readback_valid_bytes;
    int argument_error, builder_error, acquire_error, release_error;
    int initial_off_error, prewrite_off_error, postread_off_error;
    int before_read_error, before_length_error, preimage_error;
    int write_error, write_length_error, barrier_error;
    int readback_read_error, readback_length_error, readback_compare_error;
    u8 image[A22X_CCB_CONTROL_SIZE];
    u8 before[A22X_CCB_CONTROL_SIZE];
    u8 readback[A22X_CCB_CONTROL_SIZE];
};

int a22x_ccb_control_image(void *out, size_t size);
enum ccb_preimage a22x_ccb_classify(const u8 *before, const u8 *image,
                                   size_t size);
int ccb_prestart_run(struct ccb_prestart_state *state,
                     const struct ccb_prestart_ops *ops, void *ctx);

#endif
