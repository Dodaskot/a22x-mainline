/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_EE_INIT_H
#define A22X_EE_INIT_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stdint.h>
typedef uint32_t u32;
typedef uint64_t u64;
#endif
#define EE_INIT (1U << 16)
#define EE_INIT_DONE (1U << 17)
#define EE_CLEARQ_DONE (1U << 18)
#define EE_ALLQ_RESET (1U << 19)
/* Deliberately partial exception protocol: H2D CLEARQ_ACK17 is never sent. */
struct ee_init_io {
 void *ctx;
 int (*guard_fn)(void *); /* Adapter must hold runtime post_lock and same claim. */
 int (*read_pending)(void *,u32 *);
 int (*read_busy)(void *,u32 *);
 int (*ack_pending)(void *,u32); /* APCCIF_ACK, only observed bits16..18. */
 int (*set_busy)(void *,u32); /* Only bit16. */
 int (*trigger)(void *,u32); /* Only channel16. */
 void (*order_fn)(void *);
 int (*capture)(void *,u32); /* Fixed source-qualified shared windows only. */
 u64 (*now_ns)(void *);
 void (*sleep_ms)(void *,u32);
};
struct ee_init_state {
 u32 attempted,phase,initial_pending,last_pending,initial_busy;
 u32 ack_attempts[3],busy_attempts,trigger_attempts,capture_attempts[2];
 u32 polls,init_done_seen,clearq_done_seen;
 int error;
 u64 start_ns,end_ns;
};
/* Phases0/new,1/guard,2/pre-capture,3/init ACK,4/send,5/poll,
 *6/DHL flush interval,7/post-capture,8/known complete partial observation.
 * This function neither changes READY results nor completes vendor EE. */
int ee_init_export(const struct ee_init_io *,struct ee_init_state *);
#endif
