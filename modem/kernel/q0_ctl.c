// SPDX-License-Identifier: GPL-2.0-only
/*
 * Generic queue-0 control, system channel dispatcher, and exception overview
 * parser for A22x CCCI, adapted from Titan 2 mtk_ccci_ctl.c, mtk_ccci_hif.c,
 * and mtk_ccci_ee.c.
 *
 * Copyright (C) 2016, 2019 MediaTek Inc.
 * Copyright (C) 2026 serlk
 */
#include "q0_ctl.h"

#ifdef __KERNEL__
#include <linux/kernel.h>
#include <linux/stdarg.h>
#else
#include <stdarg.h>
#include <stdio.h>
#endif

#define EE_OVERVIEW_VER		0xab000006U
#define EE_CORES		5U
#define EE_CORE_NAME_LEN	11U
#define EE_VPE_NUM		15U

enum {
	EE_CLASS_ASSERT = 0,
	EE_CLASS_FATAL = 1,
	EE_CLASS_CUSTOM = 2,
};

struct a22x_ee_assert {
	char file[256];
	s0_u8 line[4];
	s0_u8 param[3][4];
	s0_u8 lr[4];
} __attribute__((packed));

struct a22x_ee_fatal {
	s0_u8 code[3][4];
	char offender[8];
	s0_u8 cadefa;
	s0_u8 has_file;
	s0_u8 section;
	s0_u8 dispatch_valid;
	s0_u8 pad[4];
	s0_u8 status[4];
	s0_u8 sp[4];
	s0_u8 pc[4];
	s0_u8 lr[4];
	s0_u8 addr[4];
	s0_u8 cause[4];
	char file[];
} __attribute__((packed));

struct a22x_ee_overview {
	s0_u8 version[4];
	s0_u8 cores[4];
	struct {
		char name[EE_CORE_NAME_LEN];
		s0_u8 offender;
	} __attribute__((packed)) core[EE_CORES];
	s0_u8 type[2];
	s0_u8 type_format;
	s0_u8 cls;
	s0_u8 elm_status;
	s0_u8 vpe;
	s0_u8 tc;
	s0_u8 pad0;
	union {
		struct a22x_ee_assert assert;
		struct a22x_ee_fatal fatal;
	} __attribute__((packed)) info;
	s0_u8 vpes[4];
	struct {
		s0_u8 step[4];
		s0_u8 time[4];
	} __attribute__((packed)) steps[EE_VPE_NUM];
	s0_u8 rest[116];
} __attribute__((packed));

_Static_assert(sizeof(struct a22x_ee_overview) == 592, "ee overview size");

static s0_u32 q0_get16(const void *p)
{
	const s0_u8 *b = p;
	return (s0_u32)b[0] | ((s0_u32)b[1] << 8);
}

static void q0_append(char *buf, size_t cap, size_t *pos, const char *fmt, ...)
{
	va_list ap;
	int n;

	if (!buf || !cap || *pos >= cap)
		return;
	va_start(ap, fmt);
	n = vsnprintf(buf + *pos, cap - *pos, fmt, ap);
	va_end(ap);
	if (n <= 0)
		return;
	if ((size_t)n >= cap - *pos)
		*pos = cap - 1U;
	else
		*pos += (size_t)n;
}

static const char *q0_ee_type_name(s0_u32 type)
{
	switch (type) {
	case 0x50U: return "assert";
	case 0x51U: return "assert (extended record)";
	case 0x52U: return "assert (native)";
	case 0x53U:
	case 0x54U:
	case 0x55U: return "assert (custom)";
	case 0x30U: return "stack access";
	case 0x31U: return "fatal error (task)";
	case 0x32U: return "fatal error (buffer)";
	case 0x60U ... 0x67U: return "cross core";
	case 0x70U: return "EMI MPU violation";
	case 0x00U ... 0x2fU: return "CPU exception";
	default: return "unknown";
	}
}

bool a22x_ee_parse_overview(const void *buf, size_t len, const char *from,
			    char *out, size_t out_size)
{
	const struct a22x_ee_overview *ov = buf;
	s0_u32 ver, cores, type, i;
	size_t pos = 0;

	if (!buf || !out || !out_size)
		return false;
	out[0] = '\0';
	if (len < sizeof(*ov))
		return false;
	ver = s0_get(ov->version);
	cores = s0_get(ov->cores);
	if (ver != EE_OVERVIEW_VER || cores > EE_CORES)
		return false;

	type = q0_get16(ov->type);
	q0_append(out, out_size, &pos, "from %s: type 0x%x (%s), class %u",
		  from ? from : "?", type, q0_ee_type_name(type), ov->cls);
	for (i = 0; i < cores; i++) {
		if (ov->core[i].offender) {
			q0_append(out, out_size, &pos, ", core %.*s",
				  (int)EE_CORE_NAME_LEN, ov->core[i].name);
			break;
		}
	}
	q0_append(out, out_size, &pos, " (vpe %u tc %u)\n", ov->vpe, ov->tc);

	switch (ov->cls) {
	case EE_CLASS_ASSERT: {
		const struct a22x_ee_assert *a = &ov->info.assert;

		q0_append(out, out_size, &pos,
			  "assert %.*s:%u params 0x%x 0x%x 0x%x lr 0x%x\n",
			  (int)sizeof(a->file), a->file, s0_get(a->line),
			  s0_get(a->param[0]), s0_get(a->param[1]),
			  s0_get(a->param[2]), s0_get(a->lr));
		break;
	}
	case EE_CLASS_FATAL:
	case EE_CLASS_CUSTOM: {
		const struct a22x_ee_fatal *f = &ov->info.fatal;
		size_t flen = sizeof(ov->info) - sizeof(*f);
		int olen = (f->offender[0] == (char)0xcc) ? 0 : (int)sizeof(f->offender);

		q0_append(out, out_size, &pos,
			  "fatal 0x%x 0x%x 0x%x offender %.*s section %u pc 0x%x lr 0x%x addr 0x%x cause 0x%x\n",
			  s0_get(f->code[0]), s0_get(f->code[1]),
			  s0_get(f->code[2]), olen, f->offender, f->section,
			  s0_get(f->pc), s0_get(f->lr),
			  s0_get(f->addr), s0_get(f->cause));
		if (f->has_file == 1)
			q0_append(out, out_size, &pos, "file %.*s\n",
				  (int)flen, f->file);
		break;
	}
	default:
		break;
	}
	return true;
}

static void q0_ring_copy_from(const struct s0_io *io, s0_u32 base, s0_u32 size,
			      s0_u32 pos, void *out, size_t n)
{
	size_t first = size - pos;

	if (first > n)
		first = n;
	io->copy_from(io->ctx, base + pos, out, first);
	if (first < n)
		io->copy_from(io->ctx, base, (s0_u8 *)out + first, n - first);
}

static void q0_ring_copy_to(const struct s0_io *io, s0_u32 base, s0_u32 size,
			    s0_u32 pos, const void *in, size_t n)
{
	size_t first = size - pos;

	if (first > n)
		first = n;
	io->copy_to(io->ctx, base + pos, in, first);
	if (first < n)
		io->copy_to(io->ctx, base, (const s0_u8 *)in + first, n - first);
}

static int q0_check_header(const struct s0_io *io, s0_u32 mask,
			   s0_u32 expect_rx, s0_u32 expect_tx, int check_cursors,
			   s0_u32 *rd_out, s0_u32 *wr_out,
			   s0_u32 *tx_rd_out, s0_u32 *tx_wr_out,
			   s0_u32 *pending_out, s0_u32 *busy_out)
{
	s0_u32 h[10], pending, busy;
	unsigned int i;

	pending = io->read(io->ctx, S0_CCIF, 0x10U);
	busy = io->read(io->ctx, S0_CCIF, 4U);
	if (!(mask & 1U) || (mask & ~0xffffU) || (pending & ~mask) || (busy & ~mask))
		return -EPROTO;

	io->order(io->ctx);
	for (i = 0; i < 8U; i++)
		h[i] = io->read(io->ctx, S0_RING, 4U * i);
	h[8] = io->read(io->ctx, S0_RING, Q0_TAIL);
	h[9] = io->read(io->ctx, S0_RING, Q0_TAIL + 4U);

	if (h[0] != 0xee0000eeU || h[1] != 0xee0000eeU ||
	    h[8] != 0xff0000ffU || h[9] != 0xff0000ffU ||
	    h[4] != Q0_RX_SIZE || h[7] != Q0_TX_SIZE)
		return -EPROTO;
	if (h[2] >= Q0_RX_SIZE || h[3] >= Q0_RX_SIZE || ((h[2] | h[3]) & 7U) ||
	    h[5] >= Q0_TX_SIZE || h[6] >= Q0_TX_SIZE || ((h[5] | h[6]) & 3U))
		return -EPROTO;
	if (check_cursors && (h[2] != expect_rx || h[6] != expect_tx))
		return -ESTALE;

	*rd_out = h[2];
	*wr_out = h[3];
	*tx_rd_out = h[5];
	*tx_wr_out = h[6];
	*pending_out = pending;
	*busy_out = busy;
	return 0;
}

int a22x_q0_consume_hs2(const struct s0_io *io, s0_u32 mask,
			s0_u8 *scratch, size_t scratch_size,
			struct a22x_hs2_ack_result *out, s0_u32 *next_rx_out)
{
	s0_u8 head[8], tail[8];
	s0_u32 rd, wr, tx_rd, tx_wr, pending, busy;
	s0_u32 rd2, wr2, tx_rd2, tx_wr2, pending2, busy2;
	s0_u32 avail, len, extent, next_rx;
	struct a22x_packet_info info;
	int ret;

	if (!io || !out || !scratch || scratch_size < Q0_MAX_PACKET ||
	    !io->read || !io->write || !io->copy_from || !io->order || !io->fault)
		return -EINVAL;
	if (out->attempted)
		return -EALREADY;

	ret = io->fault(io->ctx);
	if (ret)
		return ret;
	ret = q0_check_header(io, mask, 0U, 0U, 0, &rd, &wr, &tx_rd, &tx_wr,
			      &pending, &busy);
	if (ret)
		return ret;

	avail = (wr >= rd) ? (wr - rd) : (Q0_RX_SIZE - rd + wr);
	if (avail < 32U)
		return -EPROTO;

	q0_ring_copy_from(io, Q0_RX_BASE, Q0_RX_SIZE, rd, head, sizeof(head));
	if (s0_get(head) != 0xaabbaabbU)
		return -EPROTO;
	len = s0_get(head + 4U);
	if (len < 16U || len > Q0_MAX_PACKET)
		return -EPROTO;
	extent = (len + 16U + 7U) & ~7U;
	if (extent > avail)
		return -EPROTO;

	q0_ring_copy_from(io, Q0_RX_BASE, Q0_RX_SIZE, (rd + 8U) % Q0_RX_SIZE,
			  scratch, len);
	q0_ring_copy_from(io, Q0_RX_BASE, Q0_RX_SIZE,
			  (rd + extent - 8U) % Q0_RX_SIZE, tail, sizeof(tail));
	if (s0_get(tail) != 0xccddeeffU || s0_get(tail + 4U) != 0xccddeeffU)
		return -EPROTO;

	ret = a22x_classify_packet(scratch, len, &info);
	if (ret)
		return ret;
	if (info.kind != A22X_PACKET_HS2_CANDIDATE)
		return -EPROTO;

	next_rx = (rd + extent) % Q0_RX_SIZE;

	ret = io->fault(io->ctx);
	if (ret)
		return ret;
	ret = q0_check_header(io, mask, rd, tx_wr, 1, &rd2, &wr2, &tx_rd2,
			      &tx_wr2, &pending2, &busy2);
	if (ret)
		return ret;

	/* Native ISR ACK precedes ring RX advance. */
	out->attempted = 1;
	if (pending2 & 1U) {
		io->write(io->ctx, S0_CCIF, 0x14U, 1U);
		out->acked = 1;
		io->order(io->ctx);
	}
	if (io->read(io->ctx, S0_RING, 8U) != rd)
		return -EPROTO;
	io->write(io->ctx, S0_RING, 8U, next_rx);
	out->rx_written = 1;
	io->order(io->ctx);
	if (io->read(io->ctx, S0_RING, 8U) != next_rx)
		return -EIO;

	ret = io->fault(io->ctx);
	if (ret)
		return ret;
	out->verified = 1;
	if (next_rx_out)
		*next_rx_out = next_rx;
	return 0;
}

void a22x_q0_init(struct q0_state *q)
{
	if (!q)
		return;
	memset(q, 0, sizeof(*q));
	q->initialized = 1;
}

int a22x_q0_prepare(const struct s0_io *io, struct q0_state *q, s0_u32 mask)
{
	s0_u32 rd, wr, tx_rd, tx_wr, pending, busy;
	s0_u64 now;
	int ret;

	if (!s0_io_valid(io) || !q || !q->initialized)
		return -EINVAL;
	if (q->prepared)
		return -EALREADY;

	now = io->clock(io->ctx);
	if (!now)
		return -ERANGE;
	q->last_ns = now;

	ret = q0_check_header(io, mask, 0U, 0U, 0, &rd, &wr, &tx_rd, &tx_wr,
			      &pending, &busy);
	if (ret) {
		q->error = ret;
		return ret;
	}

	q->rx = rd;
	q->tx = tx_wr;
	q->md_read = tx_rd;
	q->rx_write = wr;
	q->pending_last = pending;
	q->busy_last = busy;
	q->prepared = 1;
	return 0;
}

static int q0_enqueue_tx(struct q0_state *q, s0_u32 channel, s0_u32 msg,
		       s0_u32 reserved)
{
	s0_u32 idx;

	if (q->tx_q_count >= Q0_TX_QUEUE_CAP)
		return -ENOSPC;
	idx = (q->tx_q_head + q->tx_q_count) % Q0_TX_QUEUE_CAP;
	q->tx_q[idx].channel = channel;
	q->tx_q[idx].msg = msg;
	q->tx_q[idx].reserved = reserved;
	q->tx_q_count++;
	return 0;
}

static int q0_try_send_one(const struct s0_io *io, struct q0_state *q,
			   s0_u32 mask, const struct q0_tx_item *item)
{
	s0_u32 rd, wr, tx_rd, tx_wr, pending, busy;
	s0_u32 free_space, seq, next_tx;
	int ret;

	free_space = (q->md_read <= q->tx) ? (Q0_TX_SIZE - q->tx + q->md_read)
					   : (q->md_read - q->tx);
	/* Keep strictly more than frame_size free so tx == md_read means empty. */
	if (free_space <= 32U)
		return -EAGAIN;

	seq = (item->channel == Q0_CH_CTL_TX) ? q->seq_ctl : q->seq_sys;
	memset(q->tx_frame, 0, sizeof(q->tx_frame));
	s0_put(q->tx_frame, 0xaabbaabbU);
	s0_put(q->tx_frame + 4U, 16U);
	s0_put(q->tx_frame + 8U, 0xffffffffU);
	s0_put(q->tx_frame + 12U, item->msg);
	s0_put(q->tx_frame + 16U,
	       0x80000000U | ((seq & 0x7fffU) << 16) | (item->channel & 0xffffU));
	s0_put(q->tx_frame + 20U, item->reserved);
	s0_put(q->tx_frame + 24U, 0xccddeeffU);
	s0_put(q->tx_frame + 28U, 0xccddeeffU);

	ret = io->fault(io->ctx);
	if (ret)
		return ret;
	q0_ring_copy_to(io, Q0_TX_BASE, Q0_TX_SIZE, q->tx, q->tx_frame, 32U);
	io->order(io->ctx);
	q0_ring_copy_from(io, Q0_TX_BASE, Q0_TX_SIZE, q->tx, q->tx_verify, 32U);
	if (memcmp(q->tx_verify, q->tx_frame, 32U))
		return -EIO;

	ret = io->fault(io->ctx);
	if (ret)
		return ret;
	ret = q0_check_header(io, mask, q->rx, q->tx, 1, &rd, &wr, &tx_rd,
			      &tx_wr, &pending, &busy);
	if (ret)
		return ret;
	q->md_read = tx_rd;
	q->rx_write = wr;

	next_tx = (q->tx + 32U) % Q0_TX_SIZE;
	io->write(io->ctx, S0_RING, 24U, next_tx);
	io->order(io->ctx);
	if (io->read(io->ctx, S0_RING, 24U) != next_tx)
		return -EIO;

	q->tx = next_tx;
	if (item->channel == Q0_CH_CTL_TX)
		q->seq_ctl = (q->seq_ctl + 1U) & 0x7fffU;
	else
		q->seq_sys = (q->seq_sys + 1U) & 0x7fffU;
	q->tx_sent++;

	ret = io->fault(io->ctx);
	if (ret)
		return ret;
	busy = io->read(io->ctx, S0_CCIF, 4U);
	q->busy_last = busy;
	if (busy & ~mask)
		return -EPROTO;
	if (busy & 1U) {
		q->tx_coalesced++;
	} else {
		io->write(io->ctx, S0_CCIF, 4U, 1U);
		io->write(io->ctx, S0_CCIF, 12U, 0U);
	}
	return 0;
}

static int q0_flush_tx(const struct s0_io *io, struct q0_state *q, s0_u32 mask)
{
	int ret;

	while (q->tx_q_count) {
		ret = q0_try_send_one(io, q, mask, &q->tx_q[q->tx_q_head]);
		if (ret == -EAGAIN)
			return 0;
		if (ret)
			return ret;
		q->tx_q_head = (q->tx_q_head + 1U) % Q0_TX_QUEUE_CAP;
		q->tx_q_count--;
	}
	if (q->sys_110_seen && !q->sys_110_tx_end)
		q->sys_110_tx_end = q->tx ? q->tx : Q0_TX_SIZE;
	return 0;
}

static int q0_dispatch_packet(struct q0_state *q, s0_u32 len, s0_u64 now)
{
	s0_u32 data0 = s0_get(q->pkt);
	s0_u32 msg = s0_get(q->pkt + 4U);
	s0_u32 chseq = s0_get(q->pkt + 8U);
	s0_u32 resv = s0_get(q->pkt + 12U);
	s0_u32 ch = chseq & 0xffffU;
	int ret;

	q->last_ch = ch;
	q->last_msg = msg;
	q->last_resv = resv;
	q->last_size = len;

	switch (ch) {
	case Q0_CH_CTL_RX:
		switch (msg) {
		case Q0_CTL_BOOT:
			if (resv == 0x5555ffffU)
				q->hs1_ignored++;
			else
				q->hs2_extra++;
			return 0;
		case Q0_CTL_MD_EX:
			q->ee_ctl_seen |= 1U;
			if (!q->exception) {
				q->exception = 1;
				q->ee_first_ns = now;
			}
			if (resv == Q0_EE_EXCP)
				return q0_enqueue_tx(q, Q0_CH_CTL_TX, Q0_CTL_MD_EX,
						     Q0_EE_EXCP);
			return 0;
		case Q0_CTL_DRV_VER_ERROR:
			q->ee_drv_ver_err = 1;
			if (!q->exception) {
				q->exception = 1;
				q->ee_first_ns = now;
			}
			return -EIO;
		case Q0_CTL_MD_EX_REC_OK:
			q->ee_ctl_seen |= 2U;
			if (!q->exception) {
				q->exception = 1;
				q->ee_first_ns = now;
			}
			if (resv == Q0_EE_EREC && len > 16U) {
				s0_u32 plen = len - 16U;

				if (plen > Q0_EE_PKT_MAX)
					plen = Q0_EE_PKT_MAX;
				memcpy(q->ee_pkt, q->pkt + 16U, plen);
				q->ee_pkt_len = plen;
				q->ee_rec_ok = 1;
				(void)a22x_ee_parse_overview(q->ee_pkt, q->ee_pkt_len,
							     "MD_EX_REC_OK",
							     q->ee_report,
							     sizeof(q->ee_report));
			}
			return 0;
		case Q0_CTL_MD_EX_PASS:
			q->ee_ctl_seen |= 4U;
			q->ee_pass = 1;
			if (!q->exception) {
				q->exception = 1;
				q->ee_first_ns = now;
			}
			return -EIO;
		default:
			q->ctl_other++;
			return 0;
		}
	case Q0_CH_SYS_RX:
		switch (msg) {
		case Q0_SYS_A22X_REQ:
			if (data0 == 0xffffffffU) {
				ret = q0_enqueue_tx(q, Q0_CH_SYS_TX,
						    Q0_SYS_A22X_R0, 0U);
				if (ret)
					return ret;
				ret = q0_enqueue_tx(q, Q0_CH_SYS_TX,
						    Q0_SYS_A22X_R1, 0U);
				if (ret)
					return ret;
				q->sys_110++;
				q->sys_110_seen = 1;
			} else {
				q->sys_other++;
			}
			return 0;
		case Q0_SYS_TEST_MD2AP:
			q->sys_echo++;
			return q0_enqueue_tx(q, Q0_CH_SYS_TX, Q0_SYS_TEST_AP2MD,
					     resv);
		case Q0_SYS_TEST_L1_MD2AP:
			q->sys_echo++;
			return q0_enqueue_tx(q, Q0_CH_SYS_TX, Q0_SYS_TEST_L1_AP2MD,
					     resv);
		default:
			q->sys_other++;
			return 0;
		}
	case Q0_CH_AUD_RX:
		q->ch4_count++;
		if (q->on_aud_rx)
			q->on_aud_rx(q->aud_ctx, q->pkt, len, now);
		return 0;
	case Q0_CH_STATUS_RX:
		q->status_count++;
		return 0;
	default:
		q->other_count++;
		return 0;
	}
}

int a22x_q0_tick(const struct s0_io *io, struct q0_state *q, s0_u32 mask)
{
	s0_u64 now;
	s0_u32 i;
	int ret;

	if (!s0_io_valid(io) || !q || !q->initialized || !q->prepared)
		return -EINVAL;
	if (q->error)
		return q->error;

	now = io->clock(io->ctx);
	if (!now || now < q->last_ns) {
		q->error = -ERANGE;
		return q->error;
	}
	q->last_ns = now;

	for (i = 0; i < Q0_MAX_PER_TICK; i++) {
		s0_u32 rd, wr, tx_rd, tx_wr, pending, busy;
		s0_u32 avail, len, extent, next_rx;
		s0_u8 head[8], tail[8];

		ret = io->fault(io->ctx);
		if (ret) {
			q->error = ret;
			return ret;
		}
		ret = q0_check_header(io, mask, q->rx, q->tx, 1,
				      &rd, &wr, &tx_rd, &tx_wr, &pending, &busy);
		if (ret) {
			q->error = ret;
			return ret;
		}
		q->md_read = tx_rd;
		q->rx_write = wr;
		q->pending_last = pending;
		q->busy_last = busy;

		ret = q0_flush_tx(io, q, mask);
		if (ret) {
			q->error = ret;
			return ret;
		}
		/* Back-pressure: while replies wait for room in the TX ring, no new
		 * request is read; it stays in the RX ring until they are sent. A
		 * packet queues at most two replies, so the queue never overflows. */
		if (q->tx_q_count) {
			q->rx_held++;
			break;
		}

		avail = (wr >= rd) ? (wr - rd) : (Q0_RX_SIZE - rd + wr);
		if (avail < 32U)
			break;

		q0_ring_copy_from(io, Q0_RX_BASE, Q0_RX_SIZE, rd, head, sizeof(head));
		if (s0_get(head) != 0xaabbaabbU) {
			q->error = -EPROTO;
			return q->error;
		}
		len = s0_get(head + 4U);
		if (len < 16U || len > Q0_MAX_PACKET) {
			q->error = -EMSGSIZE;
			return q->error;
		}
		extent = (len + 16U + 7U) & ~7U;
		if (avail < extent)
			break;

		q0_ring_copy_from(io, Q0_RX_BASE, Q0_RX_SIZE,
				  (rd + 8U) % Q0_RX_SIZE, q->pkt, len);
		q0_ring_copy_from(io, Q0_RX_BASE, Q0_RX_SIZE,
				  (rd + extent - 8U) % Q0_RX_SIZE, tail, sizeof(tail));
		if (s0_get(tail) != 0xccddeeffU || s0_get(tail + 4U) != 0xccddeeffU) {
			q->error = -EPROTO;
			return q->error;
		}

		ret = io->fault(io->ctx);
		if (ret) {
			q->error = ret;
			return ret;
		}

		/* Native order: CCIF bit-0 ACK before AP RX read cursor advance. */
		if (pending & 1U) {
			io->write(io->ctx, S0_CCIF, 0x14U, 1U);
			q->acks++;
			io->order(io->ctx);
		}
		next_rx = (rd + extent) % Q0_RX_SIZE;
		io->write(io->ctx, S0_RING, 8U, next_rx);
		io->order(io->ctx);
		if (io->read(io->ctx, S0_RING, 8U) != next_rx) {
			q->error = -EIO;
			return q->error;
		}
		q->rx = next_rx;
		q->frames++;

		ret = q0_dispatch_packet(q, len, now);
		if (ret) {
			q->error = ret;
			return ret;
		}

		ret = q0_flush_tx(io, q, mask);
		if (ret) {
			q->error = ret;
			return ret;
		}
	}

	if (q->sys_110_seen && !q->sys_110_drained && !q->tx_q_count &&
	    q->md_read == q->tx)
		q->sys_110_drained = 1;

	if (q->exception && now > q->ee_first_ns &&
	    now - q->ee_first_ns >= Q0_EE_TIMEOUT_NS) {
		q->error = -EIO;
		return q->error;
	}

	return 0;
}
