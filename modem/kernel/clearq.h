/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CLEARQ_CORE_H
#define A22X_CLEARQ_CORE_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stdint.h>
typedef uint32_t u32;
typedef uint64_t u64;
#endif
#define CQ_CLEARQ_ACK (1U<<17)
#define CQ_ALLQ_RESET (1U<<19)
#define CQ_TOTAL_NS 8500000000ULL
#define CQ_POLL_NS 5000000000ULL
struct cq_reset_summary {
 u32 attempted,generation,write_attempts,readbacks,post_copies,verified;
};
struct cq_io {
 void *ctx;
 u32 generation;
 u64 completed_init_epoch; /* Trusted immutable native INIT completion. */
 int (*guard_fn)(void *);
 int (*read_pending)(void *,u32 *);
 int (*read_busy)(void *,u32 *);
 int (*reset_exp)(void *,struct cq_reset_summary *);
 int (*set_busy)(void *,u32);
 int (*trigger)(void *,u32);
 int (*ack_pending)(void *,u32);
 void (*order_fn)(void *);
 int (*capture)(void *,u32);
 u64 (*now_ns)(void *);
 void (*sleep_ms)(void *,u32);
};
struct cq_state {
 u32 attempted,phase,initial_pending,last_pending,initial_busy,last_busy;
 u32 reset_attempts,reset_verified,busy_attempts,trigger_attempts,ack_attempts;
 u32 capture_attempts[2],polls,allq_seen;
 int error;
 u64 start_ns,end_ns,poll_start_ns,allq_observed_ns;
 struct cq_reset_summary reset;
};
/* Source sequence: INIT already completed its2s flush, capture, fixed owned
 * ring reset, BUSY17/TCHNUM17, observe and ACK19, passive final capture.
 * The adapter owns post_lock and the unchanged same-generation claim.
 * Phases0/new,1/admit,2/pre,3/reset,4/send,5/poll,6/post,7/check,8/complete.
 */
int cq_export(const struct cq_io *,struct cq_state *);
#endif
