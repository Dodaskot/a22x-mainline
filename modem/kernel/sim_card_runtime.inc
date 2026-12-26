/* SPDX-License-Identifier: GPL-2.0-only */ #include "sim_card_presence.h"
static DEFINE_SEQLOCK(sim_card_lock);
static struct sim_card_view sim_card_live;
static void sim_card_publish(const struct sim_card_view *next)
{
 write_seqlock(&sim_card_lock);
 sim_card_live=*next;
 write_sequnlock(&sim_card_lock);
}
static void sim_card_observe_snapshot(void)
{
 struct sim_card_view next=sim_card_live;
 unsigned int rd=q1_u32(q1_snapshot+8), wr=q1_u32(q1_snapshot+12);
 if (next.has_cursor && next.cursor==wr) return;
 if (q1_u32(q1_snapshot)!=0xee0000eeU || q1_u32(q1_snapshot+4)!=0xee0000eeU ||
     q1_u32(q1_snapshot + A22X_RING_TAIL_AT(A22X_RPC_RING_NO))!=0xff0000ffU || q1_u32(q1_snapshot + A22X_RING_TAIL_AT(A22X_RPC_RING_NO) + 4)!=0xff0000ffU ||
     q1_u32(q1_snapshot+16)!=Q1_RX || q1_u32(q1_snapshot+28)!=Q1_TX) return;
 if (sim_card_scan(&next,q1_snapshot+32,Q1_RX,rd,wr)) return;
 rmb();
 if (q1_read(NULL,A22X_RPC_RING,8)==rd && q1_read(NULL,A22X_RPC_RING,12)==wr)
  sim_card_publish(&next);
}
static void sim_card_terminal(void)
{
 const u8 *record=terminal_wire+TP_HEADER+TP_RECORD;
 struct sim_card_view next=sim_card_live;
 unsigned int data=tp_get32(record+16),rd=tp_get32(record+40),wr=tp_get32(record+44);
 if (memcmp(terminal_wire,"A22XTP01",8) || tp_get32(terminal_wire+20)!=1 ||
     tp_get32(record)!=1 || tp_get32(record+4)!=A22X_RING_OFF(A22X_RPC_RING_NO) ||
     tp_get32(record+8)!=Q1_RX || tp_get32(record+12)!=Q1_TX || tp_get32(record+20)!=Q1_RX ||
     tp_get32(record+24)!=(TP_STABLE|TP_GUARDS|TP_SIZES|TP_CURSORS) ||
     data!=TP_DATA+tp_sizes[0][0] || data>TP_SIZE-Q1_RX) return;
 sim_pin_observe_terminal(terminal_wire+data,rd,wr);
 uicc_observe_terminal(terminal_wire+data,rd,wr);
 if (!sim_card_scan(&next,terminal_wire+data,Q1_RX,rd,wr))
  sim_card_publish(&next);
}
static int sim_card_presence_show(struct seq_file *m, void *unused)
{
 struct sim_card_view snapshot;
 unsigned int seq,slot;
 (void)unused;
 do { seq=read_seqbegin(&sim_card_lock); snapshot=sim_card_live; }
 while (read_seqretry(&sim_card_lock,seq));
 for (slot=0;slot<2;slot++)
  seq_printf(m,"SIM%u card_type=%s identifier=%s\n",slot+1,
             snapshot.slot[slot].type_report?"REPORTED":"NO_REPORT",
             snapshot.slot[slot].identifier_read?"READ":"NO_REPORT");
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(sim_card_presence);
