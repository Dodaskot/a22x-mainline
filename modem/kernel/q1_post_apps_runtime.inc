/* SPDX-License-Identifier: GPL-2.0-only */
#include "q1_post_apps.h"
/* The READY thread owns this state. The terminal path only seals a timestamp. */
struct c27_window {
 u64 snapshot_ns, type_ns, identifier_ns, admission_ns, publish_ns, drain_ns, terminal_ns;
 u32 type_ordinal, identifier_ordinal, checks, tx_before, tx_after, last_errno, floor;
};
static struct c27_window c27_work,c27_report;
static DEFINE_SEQLOCK(c27_lock);
static void c27_store(void)
{
 write_seqlock(&c27_lock);c27_report=c27_work;write_sequnlock(&c27_lock);
}
static void c27_note_snapshot(u32 wr)
{
 if(!c27_work.snapshot_ns && q1_live.cap.phase==Q1_CAP_DONE && sim_card_live.has_cursor &&
    sim_card_live.cursor==wr && sim_card_live.slot[0].type_report && sim_card_live.slot[0].identifier_read){
  c27_work.snapshot_ns=ktime_get_ns();c27_store();
 }
}
static void c27_commit_observed(u32 kind,u32 word,u32 cmd,const u8 *p,u32 n,u64 ns,u32 ordinal)
{
 struct sim_card_view one={};
 if(c27_work.terminal_ns || q1_live.cap.phase!=Q1_CAP_DONE || kind!=26 || (word&65535)!=193 ||
    (cmd!=0x0507 && cmd!=0x050c))return;
 sim_card_record(&one,p,n);
 if(!c27_work.type_ns && one.slot[0].type_report){c27_work.type_ns=ns;c27_work.type_ordinal=ordinal;}
 if(!c27_work.identifier_ns && one.slot[0].identifier_read){c27_work.identifier_ns=ns;c27_work.identifier_ordinal=ordinal;}
 c27_store();
}
static int c27_maybe_publish(void)
{
 u32 floor;
 int rc;
 if(!c27_work.type_ns || !c27_work.identifier_ns || !c27_work.snapshot_ns ||
    c27_work.terminal_ns || c27_work.checks || q1_live.cap.apps_issued ||
    q1_live.cap.apps_attempted || q1_live.cap.phase!=Q1_CAP_DONE || q1_live.blocked ||
    !sim_card_live.slot[0].type_report || !sim_card_live.slot[0].identifier_read)return 0;
 /* All reported RX through this cut must have reached their owner. A later unhandled restart
  * or unsolicited state is never consumed as a shortcut to publish a query. */
 floor=q1_read(NULL,A22X_RPC_RING,12);
 if(floor!=q1_live.rx || !sim_card_live.has_cursor || sim_card_live.cursor!=floor)return 0;
 c27_work.admission_ns=ktime_get_ns();c27_work.checks=1;
 c27_work.floor=floor;c27_work.tx_before=q1_live.tx;
 rc=c27_apps_tx(&q1_io,&q1_live,floor);
 if(rc){c27_work.last_errno=-rc;c27_store();return rc==-EAGAIN?0:rc;}
 c27_work.publish_ns=ktime_get_ns();c27_work.tx_after=q1_live.tx;
 uicc_arm_apps();c27_store();return 0;
}
static void c27_note_drain(void)
{
 if(c27_work.publish_ns && !c27_work.drain_ns && !c27_work.terminal_ns &&
    q1_read(NULL,A22X_RPC_RING,20)==c27_work.tx_after){
  c27_work.drain_ns=ktime_get_ns();c27_store();
 }
}
static void c27_end(void)
{
 if(!c27_work.terminal_ns){c27_work.terminal_ns=ktime_get_ns();c27_store();}
}
static int c27_status_show(struct seq_file *m,void *unused)
{
 struct c27_window v;unsigned int s;
 (void)unused;
 do{s=read_seqbegin(&c27_lock);v=c27_report;}while(read_seqretry(&c27_lock,s));
 seq_printf(m,"v=1 snapshot_ns=%llu type_ns=%llu identifier_ns=%llu admission_ns=%llu publish_ns=%llu drain_ns=%llu terminal_ns=%llu type_ord=%u identifier_ord=%u checks=%u tx_before=%u tx_after=%u last_errno=%u floor=%u\n",
   v.snapshot_ns,v.type_ns,v.identifier_ns,v.admission_ns,v.publish_ns,v.drain_ns,v.terminal_ns,
   v.type_ordinal,v.identifier_ordinal,v.checks,v.tx_before,v.tx_after,v.last_errno,v.floor);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(c27_status);
