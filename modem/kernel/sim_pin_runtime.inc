/* SPDX-License-Identifier: GPL-2.0-only */ #include "sim_pin_observer.h"
#include <linux/seqlock.h>
static DEFINE_SEQLOCK(sim_pin_lock);
static struct sim_pin_snapshot sim_pin_live;
/* q1_tick is the sole writer and q1_prepare precedes the first tick. */
static bool sim_pin_new_rx(void)
{
 return !sim_pin_live.has_cursor ||
        q1_read(NULL,A22X_RPC_RING,12)!=sim_pin_live.cursor;
}
/* Return the new producer cursor only for a complete scan with stable
 * consumer and changed producer. Q1_RX cannot be a valid ring offset. */
static unsigned int sim_pin_observe(void)
{
 struct sim_pin_snapshot next=sim_pin_live;
 unsigned int after,rd=q1_u32(q1_snapshot+8), wr=q1_u32(q1_snapshot+12);
 if (next.has_cursor && next.cursor==wr) return Q1_RX;
 if (q1_u32(q1_snapshot)!=0xee0000eeU || q1_u32(q1_snapshot+4)!=0xee0000eeU ||
     q1_u32(q1_snapshot + A22X_RING_TAIL_AT(A22X_RPC_RING_NO))!=0xff0000ffU ||
     q1_u32(q1_snapshot + A22X_RING_TAIL_AT(A22X_RPC_RING_NO) + 4)!=0xff0000ffU ||
     q1_u32(q1_snapshot+16)!=Q1_RX || q1_u32(q1_snapshot+28)!=Q1_TX) return Q1_RX;
 if (sim_pin_scan(&next,q1_snapshot+32,Q1_RX,rd,wr)) return Q1_RX;
 rmb();
 if (q1_read(NULL,A22X_RPC_RING,8)!=rd) return Q1_RX;
 after=q1_read(NULL,A22X_RPC_RING,12);
 if (after!=wr) return after;
 write_seqlock(&sim_pin_lock);
 sim_pin_live=next;
 write_sequnlock(&sim_pin_lock);
 return Q1_RX;
}
/* Private frozen terminal Q1 cut. The caller has validated the full native
 * capture record and bounds, so this path issues no register or ring I/O. */
static void sim_pin_observe_terminal(const unsigned char *ring, unsigned int rd, unsigned int wr)
{
 struct sim_pin_snapshot next=sim_pin_live;
 if (sim_pin_scan(&next,ring,Q1_RX,rd,wr)) return;
 write_seqlock(&sim_pin_lock); sim_pin_live=next; write_sequnlock(&sim_pin_lock);
}
static int sim_pin_status_show(struct seq_file *m, void *unused)
{
 struct sim_pin_snapshot snapshot;
 unsigned int seq,slot;
 (void)unused;
 do {
  seq=read_seqbegin(&sim_pin_lock);
  snapshot=sim_pin_live;
 } while (read_seqretry(&sim_pin_lock,seq));
 for (slot=0;slot<2;slot++) {
  const struct sim_pin_slot *s=&snapshot.slot[slot];
  seq_printf(m,"SIM%u %s events=%u latest=%s query=%s\n",slot+1,
             s->has_card_status?sim_pin_refined_label(s->card_status,s->facility):"NO_REPORT",s->count,
             s->count?sim_pin_refined_label(s->status,s->facility):"NO_REPORT",
             slot?"NOT_SENT":sim_query_label(&snapshot.query));
 }
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(sim_pin_status);
