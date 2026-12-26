/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_SCP_SVC_API_H
#define A22X_SCP_SVC_API_H
/* Narrow same-boot contract between the retained SCP owner (provider) and the
 * modem runtime (optional consumer, bound with symbol_get at use time).
 * The provider alone touches SCP mailboxes, awake and IRQ routes. The consumer
 * can only queue one fixed 8-byte APCCCI message {md_id=0, op, data} and read
 * a counter view. Byte-identical copies of this file live in both trees. */
#include <linux/types.h>

#define A22X_SCP_SVC_VERSION 1U
#define A22X_SCP_SVC_OP_MD_STATE 1U
#define A22X_SCP_SVC_OP_SHM_INIT 2U

struct a22x_scp_svc_view {
	u32 version;
	u32 running;		/* released, READY seen, not stopping */
	u32 ipi_ready;		/* firmware IPI task alive (logger INIT answered) */
	u32 posted, started, done;	/* APCCCI TX3 requests */
	s32 last_rc;		/* 0: SET published and consumed by the firmware */
	u32 last_op, last_data;
	u32 rx7_count;		/* every journaled+ACKed RX7 */
	u32 scp_state_count;	/* RX7 with md_id 0, op CCCI_OP_SCP_STATE */
	u32 scp_state;		/* last such data: 0 INVALID, 1 BOOTING, 2 RBREADY */
	u32 last_rx7[2];
	u64 release_ns, ready_ns, ipi_ready_ns;
	u64 last_post_ns, last_set_ns, last_done_ns, last_rx7_ns;
};

/* Non-blocking, any process context. 0: queued for the owner thread.
 * -EAGAIN: owner not running; -EBUSY: queue full; -EINVAL: op not allowed. */
int a22x_scp_svc_apccci_post(u32 op, u32 data);
/* 0 and a consistent copy, or -EAGAIN when no owner is installed. */
int a22x_scp_svc_apccci_view(struct a22x_scp_svc_view *view);
#endif
