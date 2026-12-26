/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCISM0_H
#define A22X_CCISM0_H
/* T03: Q0 continuation after the unchanged SYSTEM0 pair.
 *
 * Stock order (eccci/fsm/ccci_fsm_scp.c, MD_GENERATION >= 6297):
 *   MD READY and SCP ready  -> AP  SYSTEM 0x119 CCISM_SHM_INIT (resv 0)
 *   MD SYSTEM 0x11a ACK      -> AP  memset_io(CCISM smem), APCCCI SHM_INIT(AP phys)
 *   SCP SCP_STATE RBREADY    -> AP  SYSTEM 0x11b CCISM_SHM_INIT_DONE, APCCCI MD_STATE
 * Stock never sends 0x119 while its SCP is not ready, so without a running SCP
 * provider this observer stays in C0_WAIT_SCP and Q0 keeps its SYSTEM0 state.
 *
 * Once active it owns both AP cursors of Q0. Frames that are not the ACK are
 * journaled and dequeued exactly like frames of a port nobody opened: nothing
 * is answered on their behalf. The working Android trace and every Linux run
 * have a 58-byte channel-4 frame between request 0x110 and the ACK position.
 * A failure makes the observer inert; it never fails the READY loop. Cursor
 * progress is not proof of a firmware handler, of RF state or of SIM state. */
#include "system0.h"

#define C0_WIRE 4096U
#define C0_JOURNAL 24U
#define C0_KEEP 72U		/* 8 envelope bytes + at most 64 packet bytes */
#define C0_ENTRY 104U
#define C0_MAX_PACKET 3584U
#define C0_RX_BUDGET 8192U	/* nonwrapping prefix of the 0x14000 RX ring */
#define C0_TX_BUDGET 1024U
#define C0_TAKE_PER_TICK 4U
#define C0_MSG_INIT 0x119U
#define C0_MSG_ACK 0x11aU
#define C0_MSG_DONE 0x11bU
#define C0_OP_MD_STATE 1U
#define C0_OP_SHM_INIT 2U
#define C0_MD_STATE_READY 2U	/* enum MD_STATE_FOR_USER */
#define C0_SCP_RBREADY 2U

enum { C0_IDLE, C0_WAIT_SCP, C0_ACTIVE, C0_INERT, C0_FAILED };
enum { C0_K_ACK = 1, C0_K_SYSTEM, C0_K_CH4, C0_K_OTHER };

#define C0_F_INIT_STAGED	0x0001U
#define C0_F_INIT_PUBLISHED	0x0002U
#define C0_F_INIT_DRAINED	0x0004U
#define C0_F_ACK_SEEN		0x0008U
#define C0_F_ZEROED		0x0010U
#define C0_F_SCP_POSTED		0x0020U
#define C0_F_SCP_QUEUED		0x0040U
#define C0_F_RBREADY		0x0080U
#define C0_F_DONE_STAGED	0x0100U
#define C0_F_DONE_PUBLISHED	0x0200U
#define C0_F_DONE_DRAINED	0x0400U
#define C0_F_MDSTATE_POSTED	0x0800U
#define C0_F_SATURATED		0x1000U
#define C0_F_FAULT		0x2000U

struct c0_scp_view {
 s0_u32 valid, running, ipi_ready, posted, started, done;
 int last_rc;
 s0_u32 last_op, last_data, rx7_count, scp_state_count, scp_state, last_rx7[2];
 s0_u64 release_ns, ready_ns, ipi_ready_ns, last_post_ns, last_set_ns, last_done_ns, last_rx7_ns;
};
struct c0_ops {
 void *ctx;
 s0_u32 ap_phys, bytes;
 int (*zero)(void *);				/* clear and verify the CCISM region */
 int (*scp_post)(void *, s0_u32 op, s0_u32 data);	/* queue one APCCCI TX3 */
 void (*scp_view)(void *, struct c0_scp_view *);	/* valid=0: no provider */
};
struct c0_frame {
 s0_u64 t_ns;
 s0_u32 rx_before, rx_after, size, klass, pending, rx_write;
 s0_u8 keep[C0_KEEP];
};
struct c0_state {
 s0_u8 wire[C0_WIRE];
 s0_u32 initialized, phase, flags, frames, rx, tx, md_read, rx_write;
 s0_u32 pending_last, busy_last, ticks, acks, tx_triggered, tx_coalesced, tx_retrigger;
 s0_u32 notify_owed, init_tx_end, done_tx_end, s0_phase_at_arm, error_step, wait_ticks;
 s0_u32 ap_phys, bytes;
 int error, zero_rc, scp_post_rc, scp_md_post_rc;
 s0_u64 armed_ns, init_staged_ns, init_published_ns, init_drained_ns, ack_ns;
 s0_u64 zero_start_ns, zero_done_ns, scp_post_ns, rbready_ns, done_published_ns;
 s0_u64 done_drained_ns, md_state_post_ns, failed_ns, last_ns, wait_first_ns;
 s0_u32 start_header[10], last_header[10];
 s0_u8 init_frame[32], done_frame[32];
 struct c0_scp_view view;
 struct c0_frame journal[C0_JOURNAL];
};

static inline void c0_encode(struct c0_state *c)
{
 s0_u8 *w = c->wire; unsigned i;
 const struct c0_scp_view *v = &c->view;
 memset(w, 0, C0_WIRE); memcpy(w, "A22XC001", 8); s0_put(w + 8, 1); s0_put(w + 12, C0_WIRE);
 s0_put(w + 16, c->phase); s0_put(w + 20, c->flags); s0_put(w + 24, (s0_u32)c->error); s0_put(w + 28, c->error_step);
 s0_put(w + 32, c->frames); s0_put(w + 36, c->rx); s0_put(w + 40, c->tx); s0_put(w + 44, c->md_read);
 s0_put(w + 48, c->rx_write); s0_put(w + 52, c->pending_last); s0_put(w + 56, c->busy_last); s0_put(w + 60, c->ticks);
 s0_put(w + 64, c->acks); s0_put(w + 68, c->tx_triggered); s0_put(w + 72, c->tx_coalesced); s0_put(w + 76, c->tx_retrigger);
 s0_put(w + 80, (s0_u32)c->zero_rc); s0_put(w + 84, (s0_u32)c->scp_post_rc); s0_put(w + 88, (s0_u32)c->scp_md_post_rc);
 s0_put(w + 92, c->wait_ticks); s0_put(w + 96, c->init_tx_end); s0_put(w + 100, c->done_tx_end);
 s0_put(w + 104, c->ap_phys); s0_put(w + 108, c->bytes);
 s0_put(w + 112, c->s0_phase_at_arm); s0_put(w + 116, c->notify_owed);
 s0_put64(w + 120, c->wait_first_ns);
 s0_put64(w + 128, c->armed_ns); s0_put64(w + 136, c->init_staged_ns); s0_put64(w + 144, c->init_published_ns);
 s0_put64(w + 152, c->init_drained_ns); s0_put64(w + 160, c->ack_ns); s0_put64(w + 168, c->zero_start_ns);
 s0_put64(w + 176, c->zero_done_ns); s0_put64(w + 184, c->scp_post_ns); s0_put64(w + 192, c->rbready_ns);
 s0_put64(w + 200, c->done_published_ns); s0_put64(w + 208, c->done_drained_ns); s0_put64(w + 216, c->md_state_post_ns);
 s0_put64(w + 224, c->failed_ns); s0_put64(w + 232, c->last_ns);
 for (i = 0; i < 10; i++) { s0_put(w + 240 + 4 * i, c->start_header[i]); s0_put(w + 280 + 4 * i, c->last_header[i]); }
 memcpy(w + 320, c->init_frame, 32); memcpy(w + 352, c->done_frame, 32);
 s0_put(w + 384, v->valid); s0_put(w + 388, v->running); s0_put(w + 392, v->ipi_ready); s0_put(w + 396, v->posted);
 s0_put(w + 400, v->started); s0_put(w + 404, v->done); s0_put(w + 408, (s0_u32)v->last_rc); s0_put(w + 412, v->last_op);
 s0_put(w + 416, v->last_data); s0_put(w + 420, v->rx7_count); s0_put(w + 424, v->scp_state_count); s0_put(w + 428, v->scp_state);
 s0_put(w + 432, v->last_rx7[0]); s0_put(w + 436, v->last_rx7[1]);
 s0_put64(w + 440, v->release_ns); s0_put64(w + 448, v->ready_ns); s0_put64(w + 456, v->ipi_ready_ns);
 s0_put64(w + 464, v->last_post_ns); s0_put64(w + 472, v->last_set_ns); s0_put64(w + 480, v->last_done_ns);
 s0_put64(w + 488, v->last_rx7_ns);
 for (i = 0; i < C0_JOURNAL; i++) {
  const struct c0_frame *f = &c->journal[i]; s0_u8 *e = w + 512 + C0_ENTRY * i;
  s0_put64(e, f->t_ns); s0_put(e + 8, f->rx_before); s0_put(e + 12, f->rx_after); s0_put(e + 16, f->size);
  s0_put(e + 20, f->klass); s0_put(e + 24, f->pending); s0_put(e + 28, f->rx_write); memcpy(e + 32, f->keep, C0_KEEP);
 }
}
static inline void c0_init(struct c0_state *c, const struct c0_ops *ops)
{
 memset(c, 0, sizeof(*c)); c->initialized = 1;
 if (ops) { c->ap_phys = ops->ap_phys; c->bytes = ops->bytes; }
 c0_encode(c);
}
static inline int c0_ops_valid(const struct c0_ops *o)
{ return o && o->zero && o->scp_post && o->scp_view && o->bytes && !(o->bytes & 3U); }
static inline int c0_stamp(const struct s0_io *io, struct c0_state *c, s0_u64 *out)
{
 s0_u64 now = io->clock(io->ctx);
 if (!now || now < c->last_ns) return -ERANGE;
 c->last_ns = now; if (out) *out = now; return 0;
}
/* Fresh cursor/IRQ view. The prefix never wraps: both AP cursors stay far
 * below the ring sizes, so a smaller peer cursor is a protocol violation. */
static inline int c0_guard(const struct s0_io *io, struct c0_state *c, s0_u32 mask)
{
 s0_u32 *h = c->last_header;
 c->pending_last = io->read(io->ctx, S0_CCIF, 16); c->busy_last = io->read(io->ctx, S0_CCIF, 4);
 if (!(mask & 1U) || (mask & ~0xffffU) || (c->pending_last & ~mask) || (c->busy_last & ~mask)) return -EPROTO;
 s0_header(io, h);
 if (h[0] != 0xee0000eeU || h[1] != 0xee0000eeU || h[8] != 0xff0000ffU || h[9] != 0xff0000ffU || h[4] != S0_RX || h[7] != S0_TX) return -EPROTO;
 if (h[2] != c->rx || h[6] != c->tx) return -ESTALE;
 if (h[3] >= S0_RX || (h[3] & 7U) || h[5] >= S0_TX || (h[5] & 3U)) return -EPROTO;
 if (h[3] < c->rx || h[5] > c->tx || h[5] < c->md_read) return -EPROTO;
 c->rx_write = h[3]; c->md_read = h[5]; return 0;
}
static inline void c0_make_frame(s0_u8 f[32], s0_u32 msg, s0_u32 seq)
{
 memset(f, 0, 32);
 s0_put(f, 0xaabbaabbU); s0_put(f + 4, 16); s0_put(f + 8, 0xffffffffU); s0_put(f + 12, msg);
 s0_put(f + 16, 0x80000003U + (seq << 16)); s0_put(f + 20, 0);
 s0_put(f + 24, 0xccddeeffU); s0_put(f + 28, 0xccddeeffU);
}
/* 1: one frame journaled and dequeued (*klass set); 0: nothing complete. */
static inline int c0_take(const struct s0_io *io, struct c0_state *c, s0_u32 mask, s0_u32 *klass)
{
 s0_u8 head[8], tail[8], again[C0_KEEP]; struct c0_frame *f;
 s0_u32 avail = c->rx_write - c->rx, size, extent, keep, ch, d0, d1; int ret;
 if (avail < 32U) return 0;
 if (c->frames >= C0_JOURNAL) { c->flags |= C0_F_SATURATED; return 0; }
 io->copy_from(io->ctx, 32U + c->rx, head, 8);
 if (s0_get(head) != 0xaabbaabbU) return -EPROTO;
 size = s0_get(head + 4);
 if (size < 16U || size > C0_MAX_PACKET) return -EMSGSIZE;
 extent = 8U + ((size + 7U) & ~7U) + 8U;
 if (avail < extent) return 0;
 if (c->rx + extent > C0_RX_BUDGET) { c->flags |= C0_F_SATURATED; return 0; }
 f = &c->journal[c->frames]; memset(f, 0, sizeof(*f));
 keep = 8U + size; if (keep > C0_KEEP) keep = C0_KEEP;
 io->copy_from(io->ctx, 32U + c->rx, f->keep, keep);
 io->copy_from(io->ctx, 32U + c->rx + extent - 8U, tail, 8);
 if (s0_get(tail) != 0xccddeeffU || s0_get(tail + 4) != 0xccddeeffU) return -EPROTO;
 ret = io->fault(io->ctx); if (ret) return ret;
 ret = c0_guard(io, c, mask); if (ret) return ret;
 io->copy_from(io->ctx, 32U + c->rx, again, keep);
 if (memcmp(again, f->keep, keep) || memcmp(f->keep, head, 8)) return -ESTALE;
 d0 = s0_get(f->keep + 8); d1 = s0_get(f->keep + 12); ch = s0_get(f->keep + 16) & 0xffffU;
 if (size == 16U && ch == 2U && d0 == 0xffffffffU) *klass = d1 == C0_MSG_ACK ? C0_K_ACK : C0_K_SYSTEM;
 else *klass = ch == 4U ? C0_K_CH4 : C0_K_OTHER;
 f->rx_before = c->rx; f->rx_after = c->rx + extent; f->size = size; f->klass = *klass;
 f->pending = c->pending_last; f->rx_write = c->rx_write;
 ret = c0_stamp(io, c, &f->t_ns); if (ret) return ret;
 /* Same order as SYSTEM0: channel-0 IRQ ACK, then the AP read cursor. */
 if (c->pending_last & 1U) { io->write(io->ctx, S0_CCIF, 20, 1); c->acks++; io->order(io->ctx); }
 io->write(io->ctx, S0_RING, 8, f->rx_after); io->order(io->ctx);
 if (io->read(io->ctx, S0_RING, 8) != f->rx_after) return -EIO;
 c->rx = f->rx_after; c->frames++;
 return 1;
}
static inline void c0_notify(const struct s0_io *io, struct c0_state *c, s0_u32 busy)
{
 if (busy & 1U) { c->notify_owed = 1; c->tx_coalesced++; return; }
 io->write(io->ctx, S0_CCIF, 4, 1); io->write(io->ctx, S0_CCIF, 12, 0);
 c->notify_owed = 0; c->tx_triggered++;
}
/* 1: published; 0: previous AP frame not consumed yet. The caller holds a
 * fresh guard. One 32-byte SYSTEM frame, staged, verified, then published. */
static inline int c0_send(const struct s0_io *io, struct c0_state *c, s0_u32 mask, s0_u32 msg,
			  s0_u8 frame[32], s0_u32 staged, s0_u32 published, s0_u64 *staged_ns, s0_u64 *published_ns, s0_u32 *end)
{
 s0_u8 verify[32]; s0_u32 seq, busy; int ret;
 if (c->md_read != c->tx) return 0;
 if (c->tx + 32U > C0_TX_BUDGET || (c->tx & 31U)) return -ENOSPC;
 seq = c->tx / 32U;	/* SYSTEM0 used sequences 0 and 1 for its pair */
 c0_make_frame(frame, msg, seq);
 ret = io->fault(io->ctx); if (ret) return ret;
 io->copy_to(io->ctx, S0_TX_BASE + c->tx, frame, 32); c->flags |= staged; io->order(io->ctx);
 ret = c0_stamp(io, c, staged_ns); if (ret) return ret;
 io->copy_from(io->ctx, S0_TX_BASE + c->tx, verify, 32); if (memcmp(verify, frame, 32)) return -EIO;
 ret = io->fault(io->ctx); if (ret) return ret;
 ret = c0_guard(io, c, mask); if (ret) return ret;
 if (c->md_read != c->tx) return -ESTALE;
 io->write(io->ctx, S0_RING, 24, c->tx + 32U); io->order(io->ctx);
 if (io->read(io->ctx, S0_RING, 24) != c->tx + 32U) return -EIO;
 c->tx += 32U; *end = c->tx; c->flags |= published;
 ret = c0_stamp(io, c, published_ns); if (ret) return ret;
 busy = io->read(io->ctx, S0_CCIF, 4); c->busy_last = busy;
 if (busy & ~mask) return -EPROTO;
 c0_notify(io, c, busy);
 return 1;
}
static inline int c0_tick(const struct s0_io *io, const struct c0_ops *ops, struct c0_state *c,
			  s0_u32 mask, s0_u32 s0_phase)
{
 s0_u32 i, klass; int ret = 0;
 if (!c || !c->initialized || !s0_io_valid(io) || !c0_ops_valid(ops)) return 0;
 if (c->phase == C0_INERT || c->phase == C0_FAILED) return 0;
 c->ticks++;
 c->error_step = 1; ret = c0_stamp(io, c, NULL); if (ret) goto fail;
 if (c->phase == C0_IDLE) {
  if (s0_phase == S0_UNMODELED || s0_phase == S0_FAILED) { c->phase = C0_INERT; c->error = -ECANCELED; c0_encode(c); return 0; }
  if (s0_phase != S0_DRAINED) return 0;
  c->phase = C0_WAIT_SCP; c->s0_phase_at_arm = s0_phase; c->wait_first_ns = c->last_ns;
 }
 if (c->phase == C0_WAIT_SCP) {
  /* Stock sends 0x119 only when its SCP state is BOOTING or RBREADY. */
  c->wait_ticks++;
  ops->scp_view(ops->ctx, &c->view);
  if (!c->view.valid || !c->view.running) { c0_encode(c); return 0; }
  s0_header(io, c->start_header);
  c->rx = c->start_header[2]; c->tx = c->start_header[6]; c->md_read = c->start_header[5];
  c->error_step = 2; ret = io->fault(io->ctx); if (ret) goto fault;
  ret = c0_guard(io, c, mask); if (ret) goto fail;
  ret = c0_stamp(io, c, &c->armed_ns); if (ret) goto fail;
  c->phase = C0_ACTIVE;
 }
 c->error_step = 3; ret = io->fault(io->ctx); if (ret) goto fault;
 ret = c0_guard(io, c, mask); if (ret) goto fail;
 c->error_step = 4;
 for (i = 0; i < C0_TAKE_PER_TICK; i++) {
  ret = c0_take(io, c, mask, &klass); if (ret < 0) goto fail; if (!ret) break;
  if (klass == C0_K_ACK && (c->flags & C0_F_INIT_PUBLISHED) && !(c->flags & C0_F_ACK_SEEN)) {
   c->flags |= C0_F_ACK_SEEN; c->ack_ns = c->journal[c->frames - 1].t_ns;
  }
  ret = c0_guard(io, c, mask); if (ret) goto fail;
 }
 c->error_step = 5;
 if ((c->flags & C0_F_INIT_PUBLISHED) && !(c->flags & C0_F_INIT_DRAINED) && c->md_read >= c->init_tx_end) {
  c->flags |= C0_F_INIT_DRAINED; ret = c0_stamp(io, c, &c->init_drained_ns); if (ret) goto fail;
 }
 if ((c->flags & C0_F_DONE_PUBLISHED) && !(c->flags & C0_F_DONE_DRAINED) && c->md_read >= c->done_tx_end) {
  c->flags |= C0_F_DONE_DRAINED; ret = c0_stamp(io, c, &c->done_drained_ns); if (ret) goto fail;
 }
 if (c->notify_owed) {
  /* Stock retries a busy channel; a coalesced publication needs the IRQ
   * only while the modem has not consumed it through the earlier one. */
  if (c->md_read == c->tx) c->notify_owed = 0;
  else if (!(c->busy_last & 1U)) { io->write(io->ctx, S0_CCIF, 4, 1); io->write(io->ctx, S0_CCIF, 12, 0); c->notify_owed = 0; c->tx_retrigger++; }
 }
 c->error_step = 6;
 if (!(c->flags & C0_F_INIT_PUBLISHED)) {
  ret = c0_send(io, c, mask, C0_MSG_INIT, c->init_frame, C0_F_INIT_STAGED, C0_F_INIT_PUBLISHED,
		&c->init_staged_ns, &c->init_published_ns, &c->init_tx_end);
  if (ret < 0) goto fail;
 }
 c->error_step = 7;
 if ((c->flags & C0_F_ACK_SEEN) && !(c->flags & C0_F_ZEROED)) {
  ret = c0_stamp(io, c, &c->zero_start_ns); if (ret) goto fail;
  c->zero_rc = ops->zero(ops->ctx);
  ret = c0_stamp(io, c, &c->zero_done_ns); if (ret) goto fail;
  if (c->zero_rc) { ret = c->zero_rc; goto fail; }
  c->flags |= C0_F_ZEROED;
 }
 c->error_step = 8;
 if ((c->flags & C0_F_ZEROED) && !(c->flags & C0_F_SCP_POSTED)) {
  ret = c0_stamp(io, c, &c->scp_post_ns); if (ret) goto fail;
  c->scp_post_rc = ops->scp_post(ops->ctx, C0_OP_SHM_INIT, ops->ap_phys);
  c->flags |= C0_F_SCP_POSTED; if (!c->scp_post_rc) c->flags |= C0_F_SCP_QUEUED;
 }
 c->error_step = 9;
 ops->scp_view(ops->ctx, &c->view);
 if ((c->flags & C0_F_SCP_QUEUED) && !(c->flags & C0_F_RBREADY) && c->view.valid &&
     c->view.scp_state_count && c->view.scp_state == C0_SCP_RBREADY && c->view.last_rx7_ns >= c->scp_post_ns) {
  c->flags |= C0_F_RBREADY; ret = c0_stamp(io, c, &c->rbready_ns); if (ret) goto fail;
 }
 c->error_step = 10;
 if ((c->flags & C0_F_RBREADY) && !(c->flags & C0_F_DONE_PUBLISHED)) {
  ret = c0_send(io, c, mask, C0_MSG_DONE, c->done_frame, C0_F_DONE_STAGED, C0_F_DONE_PUBLISHED,
		&c->done_published_ns, &c->done_published_ns, &c->done_tx_end);
  if (ret < 0) goto fail;
 }
 if ((c->flags & C0_F_DONE_PUBLISHED) && !(c->flags & C0_F_MDSTATE_POSTED)) {
  ret = c0_stamp(io, c, &c->md_state_post_ns); if (ret) goto fail;
  c->scp_md_post_rc = ops->scp_post(ops->ctx, C0_OP_MD_STATE, C0_MD_STATE_READY);
  c->flags |= C0_F_MDSTATE_POSTED;
 }
 c->error_step = 0;
 c0_encode(c); return 0;
fault:
 /* The READY loop owns the modem fault; this observer only stops writing. */
 c->flags |= C0_F_FAULT; c->error = ret; c->phase = C0_INERT; c->failed_ns = c->last_ns; c0_encode(c); return 0;
fail:
 c->error = ret; c->phase = C0_FAILED; c->failed_ns = c->last_ns; c0_encode(c); return 0;
}
#endif
