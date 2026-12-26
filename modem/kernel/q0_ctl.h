/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Generic queue-0 control, system channel dispatcher, and exception overview
 * parser for A22x CCCI, adapted from Titan 2 mtk_ccci_ctl.c, mtk_ccci_hif.c,
 * and mtk_ccci_ee.c.
 *
 * Copyright (C) 2016, 2019 MediaTek Inc.
 * Copyright (C) 2026 serlk
 */
#ifndef A22X_Q0_CTL_H
#define A22X_Q0_CTL_H

#include "system0.h"
#include "rings.h"
#include "rx.h"

#ifndef A22X_HS2_ACK_RESULT_DEFINED
#define A22X_HS2_ACK_RESULT_DEFINED
struct a22x_hs2_ack_result { u32 attempted, acked, rx_written, verified; };
#endif

#define Q0_RX_SIZE		A22X_RING_RX(A22X_Q0_RING)
#define Q0_TX_SIZE		A22X_RING_TX(A22X_Q0_RING)
#define Q0_RX_BASE		A22X_RING_HEAD
#define Q0_TX_BASE		A22X_RING_TX_AT(A22X_Q0_RING)
#define Q0_TAIL			A22X_RING_TAIL_AT(A22X_Q0_RING)
#define Q0_MAX_PACKET		4096U
#define Q0_TX_QUEUE_CAP		8U
#define Q0_MAX_PER_TICK		8U
#define Q0_EE_PKT_MAX		1024U
#define Q0_EE_REPORT_MAX	512U
#define Q0_EE_TIMEOUT_NS	10000000000ULL

#define Q0_CH_CTL_RX		0U
#define Q0_CH_CTL_TX		1U
#define Q0_CH_SYS_RX		2U
#define Q0_CH_SYS_TX		3U
#define Q0_CH_AUD_RX		4U
#define Q0_CH_STATUS_RX		67U

#define Q0_CTL_BOOT		0U
#define Q0_CTL_MD_EX		4U
#define Q0_CTL_DRV_VER_ERROR	5U
#define Q0_CTL_MD_EX_REC_OK	6U
#define Q0_CTL_MD_EX_PASS	8U

#define Q0_EE_EXCP		0x45584350U	/* "EXCP" */
#define Q0_EE_EREC		0x45524543U	/* "EREC" */

#define Q0_SYS_A22X_REQ		0x110U
#define Q0_SYS_A22X_R0		0x10eU
#define Q0_SYS_A22X_R1		0x126U
#define Q0_SYS_TEST_MD2AP	0x114U
#define Q0_SYS_TEST_AP2MD	0x115U
#define Q0_SYS_TEST_L1_MD2AP	0x116U
#define Q0_SYS_TEST_L1_AP2MD	0x117U
#define Q0_SYS_CCISM_ACK	0x11aU

struct q0_tx_item {
	s0_u32 channel;
	s0_u32 msg;
	s0_u32 reserved;
};

struct q0_state {
	s0_u32 initialized, prepared, rx, tx, md_read, rx_write;
	s0_u32 pending_last, busy_last;
	s0_u32 seq_ctl, seq_sys;
	s0_u32 frames, sys_110, sys_echo, sys_other, ch4_count, status_count;
	s0_u32 ctl_other, other_count;
	s0_u32 rx_held;		/* ticks which left requests unread: replies waiting */
	s0_u32 tx_sent, tx_coalesced, acks, hs1_ignored, hs2_extra;
	s0_u32 sys_110_seen, sys_110_drained, sys_110_tx_end;
	s0_u32 last_ch, last_msg, last_resv, last_size;
	s0_u32 exception, ee_ctl_seen, ee_rec_ok, ee_pass, ee_drv_ver_err;
	s0_u32 ee_pkt_len;
	s0_u64 ee_first_ns, last_ns;
	int error;
	void (*on_aud_rx)(void *ctx, const s0_u8 *pkt, s0_u32 len, s0_u64 now);
	void *aud_ctx;
	struct q0_tx_item tx_q[Q0_TX_QUEUE_CAP];
	s0_u32 tx_q_head, tx_q_count;
	/* Buffers live in state (BSS), never on kernel stack. */
	s0_u8 pkt[Q0_MAX_PACKET];
	s0_u8 tx_frame[32], tx_verify[32];
	s0_u8 ee_pkt[Q0_EE_PKT_MAX];
	char ee_report[Q0_EE_REPORT_MAX];
};

void a22x_q0_init(struct q0_state *q);
int a22x_q0_prepare(const struct s0_io *io, struct q0_state *q, s0_u32 mask);
int a22x_q0_consume_hs2(const struct s0_io *io, s0_u32 mask,
			s0_u8 *scratch, size_t scratch_size,
			struct a22x_hs2_ack_result *out, s0_u32 *next_rx_out);
int a22x_q0_tick(const struct s0_io *io, struct q0_state *q, s0_u32 mask);
bool a22x_ee_parse_overview(const void *buf, size_t len, const char *from,
			    char *out, size_t out_size);

#endif
