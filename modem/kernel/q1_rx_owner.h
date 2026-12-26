/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_Q1_RX_OWNER_H
#define A22X_Q1_RX_OWNER_H
#define C26_MAX_PACKET 3088U
#define C26_MAX_FRAME 3104U
#define C26_FIFO 32U
#define C26_INGRESS 26U
#define C26_TYPED 27U
struct c26_head { u32 word,cmd,type,size,extent,rd,end,mseq,aseq,kind,ack,stable_wr; };
static int c26_note_size(u32 cmd,u32 n)
{
 switch(cmd){
 case 0x2701:return n==32;
 case 0x083b:return n==58;
 case 0x0826:return n==29;
 case 0x0805:return n==51;
 case 0x0803:return n==49;
 case 0x1305:return n==1049;
 case 0x0107:case 0x0507:return n==24;
 case 0x0501:return n==25; /* Stock SEC_PIN_STATUS NOTI, no transmit. */
 case 0x050c:return n==34;
 default:return 0;
 }
}
/* Exact stock pre-READY NOTI envelopes; no new commands sent. */
static int c26_extra_note(u32 cmd,u32 n,u32 aseq)
{
 switch(cmd){
 case 0x0701:return n==35 && aseq==255;
 case 0x0706:return n==70 && aseq==255;
 case 0x0818:return n==40 && aseq==0;
 case 0x0819:return n==45 && aseq==0;
 case 0x0835:case 0x0836:return n==25 && aseq==255;
 case 0x0838:return n==25 && aseq==255;
 case 0x083c:return n==81 && aseq==255;
 case 0x0a49:return n==24 && aseq==0;
 case 0x0b0d:return n==3088 && aseq==0;
 case 0x0d19:return n==27 && aseq==255;
 case 0x0d24:return n==24 && aseq==255;
 case 0x200c:return n==25 && aseq==255;
 default:return 0;
 }
}
static u32 c26_dist(u32 rd,u32 wr){return (wr+Q1_RX-rd)%Q1_RX;}
static void c26_ring_copy(u8 *out,const u8 *src,u32 at,u32 n)
{
 u32 first=Q1_RX-at;if(first>n)first=n;
 memcpy(out,src+at,first);if(first<n)memcpy(out+first,src,n-first);
}
static int c26_decode(const u8 *ring,u32 rd,u32 wr,const struct q1_cap_state *cap,u8 *frame,struct c26_head *h)
{
 u32 available,n,extent;const u8 *p=frame+8;
 if((rd|wr)&7 || rd>=Q1_RX || wr>=Q1_RX)return -EPROTO;
 available=c26_dist(rd,wr);if(!available)return -ENOMSG;
 if(available<32)return -EPROTO;
 c26_ring_copy(frame,ring,rd,32);n=q1_u32(frame+4);
 if(q1_u32(frame)!=0xaabbaabb || n<16 || n>Q1_RX-16)return -EPROTO;
 extent=(n+23)&~7U;if(extent>available)return -EPROTO;
 h->word=q1_u32(p+8);
 if((h->word&65535)!=193 && (h->word&65535)!=195)return -ENOMSG;
 if(((h->word&65535)==195 ? cap->ipc1_phase : cap->phase)!=Q1_CAP_DONE)return -ENOMSG;
 if(n<23 || n>C26_MAX_PACKET)return -ENOMSG;
 c26_ring_copy(frame,ring,rd,extent);
 if(q1_u32(frame+extent-8)!=0xccddeeff || q1_u32(frame+extent-4)!=0xccddeeff ||
    q1_u32(p)!=0 || q1_u32(p+4)!=n || q1_u32(p+12) || (p[16]|(u32)p[17]<<8)!=n-16)return -EPROTO;
 h->cmd=(u32)p[20]<<8|p[21];h->type=p[22];h->mseq=p[18];h->aseq=p[19];
 if(h->type==3 && ((c26_note_size(h->cmd,n) && (h->cmd!=0x0501 || h->aseq==255)) || c26_extra_note(h->cmd,n,h->aseq)))h->kind=C26_INGRESS;
 else if((h->word&65535)==193 && h->type==2 && ((h->cmd==0x8001 && n==28) ||
         (h->cmd==0x050a && n==280) || (h->cmd==0x0502 && n==25) ||
         (h->cmd==0x050f && (n==24||n==264)) || (h->cmd==0x0505 && n>=26&&n<=264)))h->kind=C26_TYPED;
 else return -ENOMSG;
 if(!q1_cap_rx_seq_ok(cap,h->word))return -EPROTO;
 h->rd=rd;h->end=(rd+extent)%Q1_RX;h->size=n;h->extent=extent;h->ack=0;
 return 0;
}
static void c26_reread(const struct a22x_rpc_io*io,u8 *out,u32 at,u32 n)
{
 u32 first=Q1_RX-at;if(first>n)first=n;
 io->copy_from(io->ctx,32+at,out,first);
 if(first<n)io->copy_from(io->ctx,32,out+first,n-first);
}
static int c26_validate(const struct a22x_rpc_io*io,const struct c26_head*h,const u8*frame,u8*check)
{
 u32 wr;
 if(io->read(io->ctx,A22X_RPC_RING,0)!=0xee0000ee || io->read(io->ctx,A22X_RPC_RING,4)!=0xee0000ee ||
    io->read(io->ctx,A22X_RPC_RING,A22X_RING_TAIL_AT(A22X_RPC_RING_NO))!=0xff0000ff || io->read(io->ctx,A22X_RPC_RING,A22X_RING_TAIL_AT(A22X_RPC_RING_NO)+4)!=0xff0000ff ||
    io->read(io->ctx,A22X_RPC_RING,16)!=Q1_RX || io->read(io->ctx,A22X_RPC_RING,28)!=Q1_TX ||
    io->read(io->ctx,A22X_RPC_RING,8)!=h->rd)return -EPROTO;
 wr=io->read(io->ctx,A22X_RPC_RING,12);
 if(wr>=Q1_RX||(wr&7)||c26_dist(h->rd,wr)<h->extent)return -EPROTO;
 io->order(io->ctx);c26_reread(io,check,h->rd,h->extent);
 if(memcmp(check,frame,h->extent))return -ESTALE;
 return io->fault(io->ctx);
}
/* The destination is reserved before ACK. Only the single owner publishes RX. */
static int c26_release(const struct a22x_rpc_io*io,struct c26_head*h,const u8*frame,u8*check,int*attempted)
{
 int rc=c26_validate(io,h,frame,check);u32 pending;
 if(rc)return rc;
 pending=io->read(io->ctx,A22X_RPC_CCIF,16);
 if(pending&~A22X_READY_CCIF_MASK())return -EPROTO;
 /* A0502 match owns the whole observed cut, including any reset suffix. */
 if(h->kind==35U && io->read(io->ctx,A22X_RPC_RING,12)!=h->stable_wr)return -ESTALE;
 if(pending&2){h->ack=1;io->write(io->ctx,A22X_RPC_CCIF,20,2);io->order(io->ctx);}
 *attempted=1;io->write(io->ctx,A22X_RPC_RING,8,h->end);io->order(io->ctx);
 return io->read(io->ctx,A22X_RPC_RING,8)==h->end?0:-EIO;
}
#endif
