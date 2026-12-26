/* SPDX-License-Identifier: GPL-2.0-only */ #include "q1_atr_tx.h"
static int c28_status_show(struct seq_file *m,void *unused)
{
 static const char *const labels[]={"NOT_SENT","PENDING","VALID","GENERIC_RESPONSE","INVALID","RESET"};
 static const char *const conventions[]={"NONE","DIRECT","INVERSE"};
 static const char *const sources[]={"NONE","LIVE","TERMINAL"};
 struct c28_view v;unsigned int s;
 (void)unused;
 do{s=read_seqbegin(&uicc_lock);v=c28_export;}while(read_seqretry(&uicc_lock,s));
 seq_printf(m,"SIM1 state=%s bytes=%u convention=%s source=%s\n",labels[v.phase],
 v.length,conventions[v.convention],sources[v.source]);return 0;
}
DEFINE_SHOW_ATTRIBUTE(c28_status);
struct c28_window {
 u64 type_ns,identifier_ns,admission_ns,publish_ns,drain_ns,terminal_ns;
 u32 type_ord,identifier_ord,checks,tx_before,tx_after,last_errno,floor;
};
static struct c28_window c28_work,c28_saved;
static DEFINE_SEQLOCK(c28_lock);
static void c28_store(void)
{
 write_seqlock(&c28_lock);c28_saved=c28_work;write_sequnlock(&c28_lock);
}
static void c28_commit(u32 kind,u32 word,u32 cmd,const u8 *p,u32 n,u64 ns,u32 ord)
{
 struct sim_card_view one={};
 if(kind!=26 || (word&65535)!=193 || (cmd!=0x0507&&cmd!=0x050c) ||
    c28_work.terminal_ns || q1_live.cap.phase!=Q1_CAP_DONE)return;
 sim_card_record(&one,p,n);
 if(!c28_work.type_ns && one.slot[0].type_report){c28_work.type_ns=ns;c28_work.type_ord=ord;}
 if(!c28_work.identifier_ns && one.slot[0].identifier_read){c28_work.identifier_ns=ns;c28_work.identifier_ord=ord;}
 c28_store();
}
/* The queried generation must survive the rest of the same stable already-published cut.
 * No pending inbound cursor is moved here. A later 050c is not required for admission. */
static int c28_same_epoch(const u8 *ring,u32 rd,u32 wr)
{
 u8 h[32],tail[8];u32 n,cap=Q1_RX,available=(wr+Q1_RX-rd)%Q1_RX;
 while(available){
  if(available<32)return 0;
  sim_pin_copy(h,ring,cap,rd,32);n=q1_u32(h+4);if(q1_u32(h)!=0xaabbaabb || n<16 || n>cap-16)return 0;
  u32 extent=(n+23)&~7U;if(extent>available)return 0;
  sim_pin_copy(tail,ring,cap,rd+extent-8,8);if(q1_u32(tail)!=0xccddeeff || q1_u32(tail+4)!=0xccddeeff)return 0;
  if((q1_u32(h+16)&65535)==193){
   if(n<23 || q1_u32(h+8) || q1_u32(h+12)!=n || q1_u32(h+20) || (h[24]|(u32)h[25]<<8)!=n-16)return 0;
   if(n==23 && h[28]==1 && h[29]==1 && h[30]==3)return 0;
   if(n==25 && h[28]==5 && h[29]==1 && h[30]==3 && h[31]==128)return 0;
  }
  available-=extent;rd=(rd+extent)%cap;
 }
 return 1;
}
static int c28_maybe_publish(void)
{
 u32 floor;int rc;
 if(!c28_work.type_ns || c28_work.checks || c28_work.terminal_ns || q1_live.blocked ||
    q1_live.cap.phase!=Q1_CAP_DONE || q1_live.cap.atr_attempted || q1_live.cap.apps_issued ||
    uicc_live.atr.phase!=ATR_IDLE || !sim_card_live.slot[0].type_report)return 0;
 floor=q1_read(NULL,A22X_RPC_RING,12);
 if(floor>=Q1_RX || (floor&7) || floor!=q1_u32(q1_snapshot+12) || !sim_card_live.has_cursor ||
    sim_card_live.cursor!=floor || !c28_same_epoch(q1_snapshot+32,q1_live.rx,floor))return 0;
 c28_work.admission_ns=ktime_get_ns();c28_work.checks=1;
 c28_work.floor=floor;c28_work.tx_before=q1_live.tx;
 rc=c28_atr_tx(&q1_io,&q1_live,floor,c28_work.type_ord);
 if(rc){c28_work.last_errno=-rc;c28_store();return rc==-EAGAIN?0:rc;}
 c28_work.publish_ns=ktime_get_ns();c28_work.tx_after=q1_live.tx;
 uicc_live.atr.phase=ATR_WAIT;uicc_live.atr.master=q1_live.cap.atr_master;
 uicc_live.floor=floor;uicc_live.after_floor=0;uicc_live.last_ccci=0;
 uicc_report(0);c28_store();return 0;
}
static void c28_note_drain(void)
{
 if(c28_work.publish_ns && !c28_work.drain_ns && !c28_work.terminal_ns &&
    q1_read(NULL,A22X_RPC_RING,20)==c28_work.tx_after){c28_work.drain_ns=ktime_get_ns();c28_store();}
}
static void c28_end(void)
{
 if(!c28_work.terminal_ns){c28_work.terminal_ns=ktime_get_ns();c28_store();}
}
static int c28_window_show(struct seq_file *m,void *unused)
{
 struct c28_window v;unsigned int s;(void)unused;
 do{s=read_seqbegin(&c28_lock);v=c28_saved;}while(read_seqretry(&c28_lock,s));
 seq_printf(m,"v=1 type_ns=%llu identifier_ns=%llu admission_ns=%llu publish_ns=%llu drain_ns=%llu terminal_ns=%llu type_ord=%u identifier_ord=%u checks=%u tx_before=%u tx_after=%u last_errno=%u floor=%u\n",
   v.type_ns,v.identifier_ns,v.admission_ns,v.publish_ns,v.drain_ns,v.terminal_ns,v.type_ord,v.identifier_ord,v.checks,v.tx_before,v.tx_after,v.last_errno,v.floor);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(c28_window);
