/* SPDX-License-Identifier: GPL-2.0-only */ #include "q1_lockpolicy.h"
static struct q1_lock_state q1_lock_live,q1_lock_saved;
static DEFINE_SEQLOCK(q1_lock_lock);
static u64 q1_lock_clock_ns(void){return ktime_get_ns();}
static void q1_lock_store(void)
{write_seqlock(&q1_lock_lock);q1_lock_saved=q1_lock_live;write_sequnlock(&q1_lock_lock);}
static void q1_lock_end(void)
{
 if(!q1_lock_live.terminal_ns){
  q1_lock_live.terminal_ns=ktime_get_ns();q1_lock_live.match_valid=0;
  if(q1_lock_live.phase==Q1_LOCK_WAIT || q1_lock_live.phase==Q1_LOCK_IDLE)
   q1_lock_live.phase=Q1_LOCK_TERMINAL;
  q1_lock_store();
 }
}
static void q1_lock_note_drain(void)
{
 if(q1_lock_live.published && !q1_lock_live.consumed && !q1_lock_live.terminal_ns &&
    q1_lock_live.phase==Q1_LOCK_WAIT && q1_lock_live.epoch==q1_live.cap.owner_epoch &&
    q1_read(NULL,A22X_RPC_RING,20)==q1_lock_live.tx_after){
  q1_lock_live.consumed=1;q1_lock_live.drain_ns=ktime_get_ns();q1_lock_store();
 }
}
static int q1_lock_observe(void)
{
 struct q1_lock_state next=q1_lock_live;
 u32 rd=q1_u32(q1_snapshot+8),wr=q1_u32(q1_snapshot+12);int rc;
 if(next.phase!=Q1_LOCK_WAIT || (next.have_cursor && next.cursor==wr))return 0;
 if(q1_u32(q1_snapshot)!=0xee0000ee || q1_u32(q1_snapshot+4)!=0xee0000ee ||
    q1_u32(q1_snapshot + A22X_RING_TAIL_AT(A22X_RPC_RING_NO))!=0xff0000ff || q1_u32(q1_snapshot + A22X_RING_TAIL_AT(A22X_RPC_RING_NO) + 4)!=0xff0000ff ||
    q1_u32(q1_snapshot+16)!=Q1_RX || q1_u32(q1_snapshot+28)!=Q1_TX)rc=-EPROTO;
 else rc=q1_lock_scan(&next,&q1_live,q1_snapshot+32,rd,wr);
 rmb();if(q1_read(NULL,A22X_RPC_RING,8)!=rd || q1_read(NULL,A22X_RPC_RING,12)!=wr)return 0;
 if(rc)q1_lock_fail(&next,rc);
 q1_lock_live=next;q1_lock_store();return rc;
}
static int q1_lock_maybe_publish(void)
{
 u32 floor;int rc;
 if(!q1_lock_live.type_ns || q1_lock_live.attempted || q1_lock_live.terminal_ns ||
    q1_live.blocked || q1_lock_live.phase!=Q1_LOCK_IDLE || !c28_work.drain_ns)return 0;
 if(q1_lock_live.trigger_epoch!=q1_live.cap.owner_epoch || q1_live.cap.phase!=Q1_CAP_DONE){
  q1_lock_live.phase=Q1_LOCK_RESET;q1_lock_live.last_errno=ESTALE;q1_lock_store();return 0;
 }
 /* Both publications must name the same actual committed qualified event. */
 if(q1_lock_live.trigger_ord!=c28_work.type_ord || q1_lock_live.type_ns!=c28_work.type_ns){
  q1_lock_fail(&q1_lock_live,-ESTALE);q1_lock_store();return 0;  /* n062: nothing written yet: the query ends, the service goes on */
 }
 floor=q1_read(NULL,A22X_RPC_RING,12);
 if(floor>=Q1_RX || (floor&7) || floor!=q1_u32(q1_snapshot+12) ||
    !sim_card_live.has_cursor || sim_card_live.cursor!=floor ||
    !sim_pin_live.has_cursor || sim_pin_live.cursor!=floor ||
    !uicc_live.have_cursor || uicc_live.cursor!=floor)return 0;
 /* A real SIM1 status before intervention makes this query unnecessary.
  * Secondary CARD_NOT_PRESENT is intentionally excluded. */
 if(sim_pin_live.slot[0].has_card_status){
  q1_lock_live.phase=sim_pin_live.slot[0].card_status==128?Q1_LOCK_RESET:Q1_LOCK_SKIPPED_STATUS;
  q1_lock_live.last_errno=EALREADY;q1_lock_store();return 0;
 }
 if(!c28_same_epoch(q1_snapshot+32,q1_live.rx,floor)){
  q1_lock_live.phase=Q1_LOCK_RESET;q1_lock_live.last_errno=ESTALE;q1_lock_store();return 0;
 }
 if(c28_work.tx_after!=q1_live.tx || q1_read(NULL,A22X_RPC_RING,20)!=c28_work.tx_after)return 0;
 rc=q1_lock_publish(&q1_io,&q1_live,&q1_lock_live,floor,c26_commits_snapshot(),c28_work.drain_ns,q1_lock_clock_ns);
 if(rc && rc!=-EAGAIN)q1_lock_fail(&q1_lock_live,rc);
 q1_lock_store();return rc==-EAGAIN?0:rc;
}
static int q1_lock_window_show(struct seq_file *m,void *unused)
{
 struct q1_lock_state v;unsigned int s;(void)unused;
 do{s=read_seqbegin(&q1_lock_lock);v=q1_lock_saved;}while(read_seqretry(&q1_lock_lock,s));
 seq_printf(m,"v=1 phase=%u epoch=%u trigger_epoch=%u master=%u floor=%u trigger_ord=%u tx_record=%u tx_before=%u tx_after=%u publication_commits=%u type_ns=%llu admission_ns=%llu publish_ns=%llu atr_drain_ns=%llu drain_ns=%llu reply_ns=%llu terminal_ns=%llu attempted=%u published=%u consumed=%u replies=%u rejects=%u last_errno=%u decision=%u lock_type=%u lock_mode=%u generic_result=%u match_ordinal=%u\n",
 v.phase,v.epoch,v.trigger_epoch,v.master,v.floor,v.trigger_ord,v.tx_record,v.tx_before,v.tx_after,
 v.publication_commits,v.type_ns,v.admission_ns,v.publish_ns,v.atr_drain_ns,v.drain_ns,v.reply_ns,
 v.terminal_ns,v.attempted,v.published,v.consumed,v.replies,v.rejects,v.last_errno,v.decision,
 v.lock_type,v.lock_mode,v.generic_result,v.match_ordinal);return 0;
}
DEFINE_SHOW_ATTRIBUTE(q1_lock_window);
