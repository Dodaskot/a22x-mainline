/* SPDX-License-Identifier: GPL-2.0-only */
#include "q1_rx_owner.h"
struct c26_slot {u32 n;u8 packet[C26_MAX_PACKET];};
static struct c26_slot c26_slots[C26_FIFO];
static DEFINE_MUTEX(c26_lock);
static struct {
 u32 reader,opens,ready,terminal,enqueued,received,internal,commits,ack,pending,unknown,last_rd,last_wr,last_errno;
 u64 first_ns,last_ns;
} c26;
static u32 c26_commits_snapshot(void){return c26.commits;}
static u8 c26_frame[C26_MAX_FRAME],c26_check[C26_MAX_FRAME];
static int c26_open(struct inode *i,struct file *f)
{
 int rc=0;
 mutex_lock(&c26_lock);
 if((f->f_flags&O_ACCMODE)!=O_RDONLY || !(f->f_flags&O_NONBLOCK))rc=-EINVAL;
 else if(c26.reader || c26.opens || c26.terminal)rc=-EBUSY;
 else {c26.reader=1;c26.opens=1;}
 mutex_unlock(&c26_lock);return rc;
}
static int c26_close(struct inode *i,struct file *f)
{
 mutex_lock(&c26_lock);c26.reader=0;mutex_unlock(&c26_lock);return 0;
}
static ssize_t c26_read(struct file *f,char __user *out,size_t bytes,loff_t *offset)
{
 struct c26_slot *s;ssize_t rc;
 if(!mutex_trylock(&c26_lock))return -EAGAIN;
 if(!c26.pending){rc=c26.terminal?0:-EAGAIN;goto done;}
 s=&c26_slots[c26.received%C26_FIFO];
 if(bytes<s->n){rc=-EMSGSIZE;goto done;}
 if(copy_to_user(out,s->packet,s->n)){rc=-EFAULT;goto done;}
 rc=s->n;memzero_explicit(s,sizeof(*s));c26.received++;c26.pending--;
 done:mutex_unlock(&c26_lock);return rc;
}
static const struct file_operations c26_fops={
 .owner=THIS_MODULE,.open=c26_open,.read=c26_read,.release=c26_close,
};
static int c26_status_show(struct seq_file *m,void *unused)
{
 mutex_lock(&c26_lock);
 seq_printf(m,"version=1 reader=%u opens=%u ready=%u terminal=%u enqueued=%u received=%u internal=%u commits=%u ack=%u pending=%u unknown=%u last_rd=%u last_wr=%u last_errno=%u first_ns=%llu last_ns=%llu\n",
 c26.reader,c26.opens,c26.ready,c26.terminal,c26.enqueued,c26.received,c26.internal,c26.commits,c26.ack,c26.pending,c26.unknown,c26.last_rd,c26.last_wr,c26.last_errno,c26.first_ns,c26.last_ns);
 mutex_unlock(&c26_lock);return 0;
}
DEFINE_SHOW_ATTRIBUTE(c26_status);
static void c26_end(void)
{
 mutex_lock(&c26_lock);c26.terminal=1;mutex_unlock(&c26_lock);q1_lock_end();
}
static int c26_prepare_endpoint(void)
{
 struct dentry *e;int i;
 e=debugfs_create_file("sipc-rx-status",0400,root,NULL,&c26_status_fops);
 if(IS_ERR_OR_NULL(e))return IS_ERR(e)?PTR_ERR(e):-ENOMEM;
 e=debugfs_create_file("sipc-rx",0400,root,NULL,&c26_fops);
 if(IS_ERR_OR_NULL(e))return IS_ERR(e)?PTR_ERR(e):-ENOMEM;
 for(i=0;i<200;i++){
  mutex_lock(&c26_lock);if(c26.reader){c26.ready=1;mutex_unlock(&c26_lock);return 0;}
  mutex_unlock(&c26_lock);usleep_range(4000,5000);
 }
 c26_end();return -ETIMEDOUT;
}
static void c26_record(const struct c26_head*h)
{
 u8 *r=q1_live.wire+64+q1_live.count*Q1_RECORD;
 memset(r,0,Q1_RECORD);q1_put(r,h->rd);q1_put(r+4,h->end);
 q1_put(r+8,q1_live.tx);q1_put(r+12,q1_live.tx);q1_put(r+16,h->size);
 q1_put(r+24,h->kind);q1_put(r+32,q1_live.sequence);
 q1_put(r+40,h->word);q1_put(r+44,h->cmd);q1_put(r+48,h->type);
 q1_put(r+52,h->ack);q1_put(r+56,c26.commits);q1_put(r+60,h->mseq|(h->aseq<<8));
 if(h->kind==Q1_LOCK_REPLY)q1_lock_fill_reply(&q1_lock_live,r,c26_frame+8,h->size,c26.last_ns);
 q1_put(r+28,2);q1_live.rx=h->end;q1_live.count++;
 q1_cap_committed(&q1_live.cap,h->kind,c26_frame+8);
 q1_put(q1_live.wire+12,q1_live.count);q1_put(q1_live.wire+16,h->end);
}
#define C26_MOVED_MAX 1000U
static u32 c26_moved,c26_moved_total;
/* 1=accepted, 0=transient empty/backpressure, -ENOMSG=prior owner. */
static int c26_dispatch(void)
{
 struct c26_head h={};struct c26_slot *dest=NULL;
 u32 rd=q1_u32(q1_snapshot+8),wr=q1_u32(q1_snapshot+12);int rc,attempted=0,match=-1;
 if(!c26.ready)return -ENOMSG;
 if(rd!=q1_live.rx)return -ESTALE;
 if(rd==wr)return 0;
 rc=c26_decode(q1_snapshot+32,rd,wr,&q1_live.cap,c26_frame,&h);if(rc)return rc;
 /* Each observer must have accepted the same complete, stable hardware cut.
  * In particular a recognized solicited reply needs an actual C25 transaction match. */
 if(!sim_card_live.has_cursor || sim_card_live.cursor!=wr || !sim_pin_live.has_cursor ||
    sim_pin_live.cursor!=wr || (q1_live.cap.atr_issued && (!uicc_live.have_cursor || uicc_live.cursor!=wr)))return 0;
 if(q1_lock_live.phase==Q1_LOCK_WAIT && (!q1_lock_live.have_cursor || q1_lock_live.cursor!=wr))return 0;
 /* A generic answer belongs to the SIM lock query only while that query waits for it, on SIM1's port: the AP's message
  * sequence wraps after 256 commands, so a later command's answer carries the same number (n058; before, such an
  * answer to an ordinary command ended the modem service with -EALREADY). */
 if(h.kind==C26_TYPED && (h.cmd==0x0502 || (h.cmd==0x8001 &&
    ((q1_lock_live.attempted && q1_lock_live.phase==Q1_LOCK_WAIT && !q1_lock_live.terminal_ns &&
      (h.word&65535)==193 && h.aseq==q1_lock_live.master) ||
     (h.size==28 && c26_frame[31]==5 && c26_frame[32]==2))))){
  /* n062: only the answer the scan found at this place, while the query waits for it. Any other 0502 (a notification,
   * an answer that came after the query ended, one to a later command) is an ordinary message: the sink takes it.
   * Before, such a message (boot 177165a9: replies=0 rejects=1 ESTALE) ended the modem service with -116, and the
   * phone had no network until it was restarted by hand. A failed match is still recorded (rejects, last_errno). */
  if(q1_lock_live.attempted && q1_lock_live.phase==Q1_LOCK_WAIT && !q1_lock_live.terminal_ns &&
     q1_lock_live.match_valid && q1_lock_live.match_at==rd){
   rc=q1_lock_match(&q1_lock_live,&q1_live,rd,h.size,h.word,h.cmd,h.aseq);
   if(rc==-EAGAIN)return 0;
   if(rc){q1_lock_fail(&q1_lock_live,rc);q1_lock_store();return -ENOMSG;}
   h.kind=Q1_LOCK_REPLY;h.stable_wr=wr;
  }
 }
 if(h.kind==C26_TYPED){
  if(!q1_live.cap.atr_issued)return -ENOMSG;
  for(int j=2;j<3;j++)if(uicc_live.match[j].valid && uicc_live.match[j].at==rd &&
     uicc_live.match[j].size==h.size && uicc_live.match[j].word==h.word &&
     uicc_live.match[j].cmd==h.cmd && uicc_live.match[j].aseq==h.aseq){match=j;break;}
  if(match<0)return -ENOMSG;
 }
 /* Notifications use at most 96 of the 128 ledger records; later ones go to the sink unrecorded, so that RPC requests
  * and AP commands always find a free record. */
 if(q1_live.count>=96U&&h.kind!=Q1_LOCK_REPLY)return -ENOSPC;
 if(q1_live.count>=Q1_MAX)return -ENOSPC;
 if(!mutex_trylock(&c26_lock))return 0;
 if(!c26.reader || !c26.ready || c26.terminal){rc=-ENODEV;goto done;}
 if(c26.unknown){rc=-EIO;goto done;}
 if((h.kind==C26_INGRESS || h.kind==Q1_LOCK_REPLY) && c26.pending==C26_FIFO){rc=0;goto done;}
 if(h.kind==C26_INGRESS || h.kind==Q1_LOCK_REPLY){
  dest=&c26_slots[c26.enqueued%C26_FIFO];dest->n=h.size;memcpy(dest->packet,c26_frame+8,h.size);
 }
 if(h.kind==Q1_LOCK_REPLY){
  rc=q1_lock_cut_equal(&q1_io,q1_snapshot+32,rd,wr,c26_check,sizeof(c26_check));
  if(rc==-ESTALE)goto moved;
  if(rc){if(dest)memzero_explicit(dest,sizeof(*dest));goto done;}
 }
 rc=c26_release(&q1_io,&h,c26_frame,c26_check,&attempted);c26.ack+=h.ack;
 if(rc==-ESTALE && !attempted)goto moved;
 c26_moved=0;
 if(rc){if(dest)memzero_explicit(dest,sizeof(*dest));if(attempted)c26.unknown=1;goto done;}
 if(dest){c26.enqueued++;c26.pending++;}else{uicc_live.match[match].valid=0;c26.internal++;}
 c26.commits++;c26.last_rd=h.end;c26.last_wr=wr;c26.last_ns=ktime_get_ns();
 if(!c26.first_ns)c26.first_ns=c26.last_ns;
 c26_record(&h);
 c28_commit(h.kind,h.word,h.cmd,c26_frame+8,h.size,c26.last_ns,c26.commits);
 q1_lock_trigger(&q1_lock_live,&q1_live,h.kind,h.word,h.cmd,c26_frame+8,h.size,c26.last_ns,c26.commits);q1_lock_store();rc=1;
 goto done;
 /* n087: the modem wrote another message between the snapshot and this point. Nothing was released or answered: the
  * message stays at its place and the next tick takes a new snapshot. Before (boot 408a5b2f), this ended the modem
  * service with -116 two seconds after the start. The bound keeps a ring that never settles an error. */
 moved:if(dest)memzero_explicit(dest,sizeof(*dest));
 c26_moved_total++;rc=++c26_moved<C26_MOVED_MAX?0:-ESTALE;
 done:if(rc<0){c26.last_errno=-rc;if(h.kind==Q1_LOCK_REPLY){q1_lock_fail(&q1_lock_live,rc);q1_lock_store();}}
 mutex_unlock(&c26_lock);return rc;
}
