/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_MD_EX_CORE_H
#define A22X_MD_EX_CORE_H
#include "xc_protocol.h"
#define MC_TOTAL_NS 12500000000ULL
#define MC_POLL_NS 10000000000ULL
#define MC_FRESH_NS 5000000000ULL
struct mc_publish_summary {
 u32 attempted,generation,write_attempts,readbacks,post_copies,verified,rx_channel_seq;
};
struct mc_state {
 u32 attempted,phase,initial_pending,last_pending,initial_busy,last_busy;
 u32 publish_attempts,publish_verified,ack_attempts,busy_attempts,trigger_attempts;
 u32 capture_attempts[2],polls,recok_seen;
 u32 early_checks,early_recok_seen;
 int error;
 u64 start_ns,end_ns,poll_start_ns,recok_observed_ns;
 struct mc_publish_summary publish;
 struct xc_packet recok;
 struct xc_packet early_recok;
};
struct mc_io {
 void *ctx;u32 generation;u64 completed_cq_epoch;
 int(*guard_fn)(void *);
 int(*read_pending)(void *,u32 *);
 int(*read_busy)(void *,u32 *);
 int(*publish_exp)(void *,struct mc_publish_summary *);
 int(*ack_pending)(void *,u32);
 int(*set_busy)(void *,u32);
 int(*trigger)(void *,u32);
 int(*observe_recok)(void *,struct xc_packet *);
 int(*capture)(void *,u32);
 void(*order_fn)(void *);
 u64(*now_ns)(void *);
 void(*sleep_ms)(void *,u32);
};
/* Phases0/new,1/admit,2/pre,3/ACK0,4/publish,5/send,6/poll,
 * 7/post,8/check,9/RECOK export complete. No RECOK consume or second ACK. */
int mc_export(const struct mc_io *,struct mc_state *);
/* Admit a fresh source-qualified REC_OK while the one AP send is pending.
 * No receive ACK or cursor advance is performed by this CPU predicate. */
int mc_pre_send_recok(struct mc_state *,const struct xc_packet *);
#endif
