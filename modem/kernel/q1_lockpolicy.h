/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_Q1_LOCKPOLICY_H
#define A22X_Q1_LOCKPOLICY_H
#define Q1_LOCK_TX 34U
#define Q1_LOCK_REPLY 35U
enum q1_lock_phase { Q1_LOCK_IDLE, Q1_LOCK_WAIT, Q1_LOCK_TYPED,
 Q1_LOCK_GENERIC, Q1_LOCK_RESET, Q1_LOCK_INVALID, Q1_LOCK_TERMINAL,
 Q1_LOCK_SKIPPED_STATUS };
/* Sole q1_tick writer; a separate pending transaction from ATR. No caller
 * supplies a boolean generation/floor claim. Both are captured by this owner. */
struct q1_lock_state {
 u32 phase,epoch,trigger_epoch,trigger_ord,attempted,published,consumed;
 u32 master,tx_sequence,floor,tx_before,tx_after,tx_record,publication_commits;
 u32 cursor,have_cursor,scanned,match_valid,match_at,match_size,match_word;
 u32 match_cmd,match_aseq,match_ordinal,decision,lock_type,lock_mode,generic_result;
 u32 replies,rejects,last_errno;
 u64 type_ns,admission_ns,publish_ns,atr_drain_ns,drain_ns,reply_ns,terminal_ns;
};
static void q1_lock_put64(u8 *p,u64 v)
{ q1_put(p,(u32)v);q1_put(p+4,(u32)(v>>32)); }
static void q1_lock_fail(struct q1_lock_state *l,int rc)
{
 l->rejects++;l->last_errno=(u32)-rc;l->match_valid=0;
 if(l->phase!=Q1_LOCK_RESET)l->phase=Q1_LOCK_INVALID;
}
static void q1_lock_trigger(struct q1_lock_state *l,const struct q1_state *s,
 u32 kind,u32 word,u32 cmd,const u8 *p,u32 n,u64 ns,u32 ordinal)
{
 struct sim_card_view one={};
 if(l->type_ns || l->terminal_ns || kind!=26 || (word&65535)!=193 ||
    cmd!=0x0507 || n!=24 || s->cap.phase!=Q1_CAP_DONE || !s->cap.owner_epoch)return;
 /* Exactly the same semantic predicate as c28_commit, including aseq255.
  * Body zero is a valid report; no positive SIM-type assumption is added. */
 sim_card_record(&one,p,n);if(!one.slot[0].type_report)return;
 l->type_ns=ns;l->trigger_ord=ordinal;l->trigger_epoch=s->cap.owner_epoch;
}
/* Source-qualified typed body 00 00 means lock type/mode, never SIM READY.
 * Generic result echoes the original GET0502 and its AP master sequence. */
static int q1_lock_response(struct q1_lock_state *l,const u8 *p,u32 n)
{
 if((q1_u32(p+8)&65535)!=193)return -EXDEV;
 if(n<23 || q1_u32(p) || q1_u32(p+4)!=n || q1_u32(p+12) ||
    (p[16]|(u32)p[17]<<8)!=n-16)return -EPROTO;
 if(p[19]!=l->master)return -ESTALE;
 if(p[22]!=2)return -EPROTO;
 if(p[20]==5 && p[21]==2){
  if(n!=25)return -EPROTO;
  if(p[23] || p[24])return -EOPNOTSUPP;
  l->decision=1;l->lock_type=p[23];l->lock_mode=p[24];return 0;
 }
 if(p[20]==128 && p[21]==1){
  if(n!=28 || p[23]!=5 || p[24]!=2 || p[25]!=2)return -EPROTO;
  l->decision=2;l->generic_result=p[26]|(u32)p[27]<<8;return 0;
 }
 return -EOPNOTSUPP;
}
/* Inspect every complete frame in the stable post-publication cut, all
 * channels, before any head is released. Ordinal is one-based physical-frame
 * count from floor. A reset suffix invalidates an earlier reply in this cut. */
static int q1_lock_scan(struct q1_lock_state *l,const struct q1_state *s,
 const u8 *ring,u32 rd,u32 wr)
{
 u8 h[32],tail[8],p[28];u32 at,available,n,extent,word,cmd;
 if(l->phase!=Q1_LOCK_WAIT)return 0;
 if(l->epoch!=s->cap.owner_epoch || s->cap.phase!=Q1_CAP_DONE){
  l->phase=Q1_LOCK_RESET;l->match_valid=0;return -ESTALE;
 }
 if((rd|wr)&7 || rd>=Q1_RX || wr>=Q1_RX || !l->have_cursor || l->cursor>=Q1_RX)
  return -EPROTO;
 available=sim_pin_dist(rd,wr,Q1_RX);
 if(sim_pin_dist(rd,l->cursor,Q1_RX)>available)return -ESTALE;
 at=l->cursor;available=sim_pin_dist(at,wr,Q1_RX);
 while(available){
  if(available<32)return -EPROTO;
  sim_pin_copy(h,ring,Q1_RX,at,32);n=q1_u32(h+4);
  if(q1_u32(h)!=0xaabbaabb || n<16 || n>Q1_RX-16)return -EPROTO;
  extent=(n+23)&~7U;if(extent>available)return -EPROTO;
  sim_pin_copy(tail,ring,Q1_RX,at+extent-8,8);
  if(q1_u32(tail)!=0xccddeeff || q1_u32(tail+4)!=0xccddeeff)return -EPROTO;
  word=q1_u32(h+16);
  if((word&65535)==193 || (word&65535)==195){
   if(n<23 || q1_u32(h+8) || q1_u32(h+12)!=n || q1_u32(h+20) ||
      (h[24]|(u32)h[25]<<8)!=n-16)return -EPROTO;
   cmd=(u32)h[28]<<8|h[29];
   if((word&65535)==193 && h[30]==3 &&
      ((cmd==0x0101 && n==23) || (cmd==0x0501 && n==25 && h[31]==128))){
    l->phase=Q1_LOCK_RESET;l->match_valid=0;return -ESTALE;
   }
   if(cmd==0x0502 || (cmd==0x8001 && n==28)){
    u32 copy=n<28?n:28;memset(p,0,sizeof(p));sim_pin_copy(p,ring,Q1_RX,at+8,copy);
    /* Unrelated generic responses, including outstanding ATR, remain owned
     * by their existing matcher. A0502 echo or this master's generic is ours. */
    if(cmd==0x0502 || (l->attempted && p[19]==l->master) || (p[23]==5&&p[24]==2)){
     int rc;if(l->match_valid)return -EALREADY;
     rc=q1_lock_response(l,p,n);if(rc)return rc;
     l->match_valid=1;l->match_at=at;l->match_size=n;l->match_word=word;
     l->match_cmd=cmd;l->match_aseq=p[19];l->match_ordinal=l->scanned+1;
    }
   }
  }
  l->scanned++;available-=extent;at=(at+extent)%Q1_RX;
 }
 l->cursor=wr;return 0;
}
static int q1_lock_match(const struct q1_lock_state *l,const struct q1_state *s,
 u32 rd,u32 size,u32 word,u32 cmd,u32 aseq)
{
 if(l->phase!=Q1_LOCK_WAIT || !l->attempted || !l->published || l->terminal_ns)
  return -EALREADY;
 if(l->epoch!=s->cap.owner_epoch || s->cap.phase!=Q1_CAP_DONE)return -ESTALE;
 if(!l->match_valid || l->match_at!=rd || l->match_size!=size ||
    l->match_word!=word || l->match_cmd!=cmd || l->match_aseq!=aseq ||
    aseq!=l->master || !l->match_ordinal)return -ESTALE;
 if(!l->consumed)return -EAGAIN;
 return 0;
}
static int q1_lock_publish(const struct a22x_rpc_io *io,struct q1_state *s,
 struct q1_lock_state *l,u32 floor,u32 commits,u64 atr_drain,u64 (*clock_ns)(void))
{
 u8 frame[40]={0},check[40],*r;u32 master,end,busy,mark;int rc;
 if(!io || !s || !l || !clock_ns || !io->fault || !io->read || !io->write ||
    !io->order || !io->copy_from || !io->copy_to)return -EINVAL;
 if(l->attempted || l->phase!=Q1_LOCK_IDLE || !l->type_ns || l->terminal_ns ||
    l->trigger_epoch!=s->cap.owner_epoch || !s->cap.owner_epoch ||
    s->cap.phase!=Q1_CAP_DONE || !s->cap.atr_issued || s->cap.atr_master!=1 ||
    !atr_drain || s->cap.apps_issued)return -EALREADY;
 if(s->blocked)return -EPROTO;
 if(s->count>=Q1_MAX)return -ENOSPC;
 if(floor>=Q1_RX || (floor|s->rx|s->tx)&7 || s->rx>=Q1_RX || s->tx>=Q1_TX-40)
  return -ERANGE;
 master=s->cap.master_next;
 if(master>255 || master==s->cap.atr_master || master==s->cap.outstanding_master)
  return -EALREADY;
 rc=q1_uicc_guard(io,s,floor);if(rc)return rc;
 l->admission_ns=clock_ns();end=s->tx+40;
 q1_put(frame,0xaabbaabb);q1_put(frame+4,24);q1_put(frame+12,24);
 q1_put(frame+16,194U|0x80000000U|((s->cap.tx_next&32767)<<16));
 frame[24]=8;frame[26]=(u8)master;frame[28]=5;frame[29]=2;frame[30]=2;frame[31]=15;
 q1_put(frame+32,0xccddeeff);q1_put(frame+36,0xccddeeff);
 io->copy_to(io->ctx,32+Q1_RX+s->tx,frame,40);io->order(io->ctx);
 io->copy_from(io->ctx,32+Q1_RX+s->tx,check,40);if(memcmp(frame,check,40))return -EIO;
 rc=q1_uicc_guard(io,s,floor);if(rc)return rc;
 /* No retry after any possibly published pointer, including failed readback. */
 l->attempted=1;l->epoch=s->cap.owner_epoch;l->master=master;l->tx_sequence=s->cap.tx_next;
 l->floor=floor;l->tx_before=s->tx;l->tx_after=end;l->tx_record=s->count;
 l->publication_commits=commits;l->atr_drain_ns=atr_drain;
 io->write(io->ctx,A22X_RPC_RING,24,end);io->order(io->ctx);
 if(io->read(io->ctx,A22X_RPC_RING,24)!=end)return -EIO;
 busy=io->read(io->ctx,A22X_RPC_CCIF,4);if(busy&~A22X_READY_CCIF_MASK())return -EPROTO;
 if(!(busy&2)){io->write(io->ctx,A22X_RPC_CCIF,4,2);io->write(io->ctx,A22X_RPC_CCIF,12,1);mark=1;}
 else mark=2;
 l->publish_ns=clock_ns();l->published=1;l->phase=Q1_LOCK_WAIT;
 l->cursor=floor;l->have_cursor=1;
 r=s->wire+64+s->count*Q1_RECORD;memset(r,0,Q1_RECORD);
 q1_put(r,s->rx);q1_put(r+4,s->rx);q1_put(r+8,s->tx);q1_put(r+12,end);
 q1_put(r+20,24);q1_put(r+24,Q1_LOCK_TX);q1_put(r+32,s->sequence);q1_put(r+36,mark);
 q1_put(r+40,floor);q1_put(r+44,0x0507);q1_put(r+48,l->trigger_ord);
 q1_put(r+52,l->epoch);q1_put(r+56,master);q1_put(r+60,l->tx_sequence);
 q1_lock_put64(r+64,l->admission_ns);q1_lock_put64(r+72,l->publish_ns);
 /* Immutable prerequisite: this is ATR consumption, not the new GET drain. */
 q1_lock_put64(r+80,l->atr_drain_ns);q1_put(r+88,commits);memcpy(r+192,frame+8,24);
 s->cap.master_next=(master+1)&255;s->cap.tx_next=(s->cap.tx_next+1)&32767;
 q1_put(r+28,2);s->tx=end;s->count++;q1_put(s->wire+12,s->count);
 q1_put(s->wire+16,s->rx);q1_put(s->wire+20,s->tx);q1_put(s->wire+24,s->sequence);
 return 0;
}
/* Recompare the entire outstanding cut, including reset/absent suffixes,
 * using the dispatcher's existing bounded scratch. This adds no stack-sized
 * ring buffer. The protocol still requires published bytes to remain owned
 * until RX release; no sequential read can prove hostile concurrent DMA. */
static int q1_lock_cut_equal(const struct a22x_rpc_io *io,const u8 *snapshot,
 u32 rd,u32 wr,u8 *scratch,u32 capacity)
{
 u32 at=rd,left=sim_pin_dist(rd,wr,Q1_RX),n;int rc;
 if(!capacity || rd>=Q1_RX || wr>=Q1_RX || (rd|wr)&7)return -EPROTO;
 if(io->read(io->ctx,A22X_RPC_RING,8)!=rd || io->read(io->ctx,A22X_RPC_RING,12)!=wr)
  return -ESTALE;
 while(left){
  n=left;if(n>capacity)n=capacity;if(n>Q1_RX-at)n=Q1_RX-at;
  io->copy_from(io->ctx,32+at,scratch,n);
  if(memcmp(scratch,snapshot+at,n))return -ESTALE;
  left-=n;at=(at+n)%Q1_RX;
 }
 io->order(io->ctx);rc=io->fault(io->ctx);if(rc)return rc;
 if(io->read(io->ctx,A22X_RPC_RING,8)!=rd || io->read(io->ctx,A22X_RPC_RING,12)!=wr)
  return -ESTALE;
 return 0;
}
static void q1_lock_fill_reply(struct q1_lock_state *l,u8 *r,const u8 *p,u32 n,u64 ns)
{
 q1_put(r+64,l->epoch);q1_put(r+68,l->floor);q1_put(r+72,l->tx_record);
 q1_put(r+76,l->master);q1_lock_put64(r+80,ns);q1_put(r+88,l->match_ordinal);
 q1_put(r+92,l->decision);q1_lock_put64(r+96,l->drain_ns);memcpy(r+128,p,n);
 l->reply_ns=ns;l->replies++;l->match_valid=0;
 l->phase=l->decision==1?Q1_LOCK_TYPED:Q1_LOCK_GENERIC;
}
#endif
