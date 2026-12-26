/* SPDX-License-Identifier: GPL-2.0-only */ #include "q1_uicc_tx.h"
#include "uicc_scan.h"
struct uicc_report {u32 phase,apps_sent,apps_reply,file_sent,file_reply,sw1,sw2,gap,terminal,tx_attempted;};
static struct c28_view c28_export;
static DEFINE_SEQLOCK(uicc_lock);
static struct uicc_view uicc_live;
static struct uicc_report uicc_export;
static u32 uicc_attempted;
static void uicc_report(int terminal)
{
 struct uicc_report r={uicc_live.flow.phase,uicc_live.apps_sent,uicc_live.apps_reply,
  uicc_live.file_sent,uicc_live.file_reply,uicc_live.flow.sw1,uicc_live.flow.sw2,uicc_live.gap,
  terminal,uicc_attempted};
 write_seqlock(&uicc_lock);uicc_export=r;c28_export=uicc_live.atr;write_sequnlock(&uicc_lock);
}
static void uicc_arm_apps(void)
{
 if(!q1_live.cap.apps_issued || uicc_live.apps_sent)return;
 uicc_live.flow.epoch=1;
 if(uicc_published(&uicc_live.flow,1,q1_live.cap.apps_master))return;
 uicc_live.apps_sent=1;uicc_live.floor=q1_live.cap.apps_floor;uicc_report(0);
}
static int uicc_unscanned(void)
{
 return (uicc_live.apps_sent || uicc_live.atr.phase!=ATR_IDLE) && (!uicc_live.have_cursor || q1_read(NULL,A22X_RPC_RING,12)!=uicc_live.cursor);
}
static int uicc_maybe_send(void)
{
 int rc;
 if(uicc_live.gap || !uicc_live.have_cursor || uicc_live.flow.phase!=UICC_AID_READY || uicc_attempted)return 0;
 rc=q1_uicc_file_tx(&q1_io,&q1_live,&uicc_live.flow,uicc_live.cursor,&uicc_attempted);
 if(!rc){
  uicc_live.file_sent=1;uicc_live.floor=uicc_live.cursor;uicc_live.after_floor=0;
  uicc_live.last_ccci=0;
 }
 uicc_report(0);
 return rc==-EAGAIN?0:rc;
}
static void uicc_observe_live(void)
{
 struct uicc_view next=uicc_live;
 u32 rd=q1_u32(q1_snapshot+8),wr=q1_u32(q1_snapshot+12);
 if((!next.apps_sent && next.atr.phase==ATR_IDLE) || (next.have_cursor && next.cursor==wr))return;
 if(q1_u32(q1_snapshot)!=0xee0000ee || q1_u32(q1_snapshot+4)!=0xee0000ee ||
    q1_u32(q1_snapshot + A22X_RING_TAIL_AT(A22X_RPC_RING_NO))!=0xff0000ff || q1_u32(q1_snapshot + A22X_RING_TAIL_AT(A22X_RPC_RING_NO) + 4)!=0xff0000ff ||
    q1_u32(q1_snapshot+16)!=Q1_RX || q1_u32(q1_snapshot+28)!=Q1_TX)return;
 if(uicc_scan(&next,q1_snapshot+32,Q1_RX,rd,wr))return;
 rmb();
 if(q1_read(NULL,A22X_RPC_RING,8)!=rd || q1_read(NULL,A22X_RPC_RING,12)!=wr)return;
 if(uicc_live.atr.phase==ATR_WAIT && next.atr.phase!=ATR_WAIT)next.atr.source=1;
 uicc_live=next;uicc_report(0);
}
static void uicc_observe_terminal(const u8 *ring,u32 rd,u32 wr)
{
 struct uicc_view next=uicc_live;
 if(uicc_scan(&next,ring,Q1_RX,rd,wr))return;
 if(uicc_live.atr.phase==ATR_WAIT && next.atr.phase!=ATR_WAIT)next.atr.source=2;
 uicc_zero_aid(&next.flow);uicc_live=next;uicc_report(1);
}
static int sim_uicc_file_show(struct seq_file *m,void *unused)
{
 static const char *const labels[]={"NOT_SENT","APPS_PENDING","USIM_APP","FILE_PENDING","FILE_READ",
                                    "GENERIC_RESPONSE","FILE_STATUS","UNSUPPORTED","RESET","NO_APPS"};
 struct uicc_report v;unsigned int s;
 (void)unused;
 do{s=read_seqbegin(&uicc_lock);v=uicc_export;}while(read_seqretry(&uicc_lock,s));
 seq_printf(m,"SIM1 state=%s apps_sent=%u apps_reply=%u file_sent=%u file_reply=%u sw1=%u sw2=%u terminal=%u tx_attempted=%u\n",
            v.gap?"RX_GAP":(v.phase<ARRAY_SIZE(labels)?labels[v.phase]:"UNSUPPORTED"),
            v.apps_sent,v.apps_reply,v.file_sent,v.file_reply,v.sw1,v.sw2,v.terminal,v.tx_attempted);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(sim_uicc_file);
