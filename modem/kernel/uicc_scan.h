/* SPDX-License-Identifier: GPL-2.0-only */ #include "sipc_atr.h"
#include "rings.h"
/* Each scan is committed only if its published RX cut remains stable. */
struct uicc_view {
 struct uicc_flow flow;
 struct c28_view atr;
 u32 cursor,floor,last_ccci,have_cursor,after_floor;
 u32 apps_sent,apps_reply,file_sent,file_reply,gap;
 struct { u32 valid,at,size,word,cmd,aseq; } match[3];
};
static int uicc_scan(struct uicc_view *next,const u8 *ring,u32 cap,u32 rd,u32 wr)
{
 u8 h[8],tail[8],packet[280];u32 at,available,n,extent,word,prefix,seq;
 if(cap<48 || cap>A22X_RING_RX(A22X_RPC_RING_NO) || ((cap|rd|wr)&7) || rd>=cap || wr>=cap) return -EPROTO;
 if(!next->apps_sent && next->atr.phase==ATR_IDLE)return 0;
 at=rd;available=sim_pin_dist(rd,wr,cap);
 if(next->have_cursor && next->cursor<cap && sim_pin_dist(rd,next->cursor,cap)<=available)at=next->cursor;
 available=sim_pin_dist(at,wr,cap);
 while(available){
  enum uicc_phase before;
  if(available<32)return -EPROTO;
  sim_pin_copy(h,ring,cap,at,8);n=q1_u32(h+4);
  if(q1_u32(h)!=0xaabbaabb || n<16 || n>cap-16)return -EPROTO;
  extent=(n+23)&~7U;if(extent>available)return -EPROTO;
  sim_pin_copy(tail,ring,cap,at+extent-8,8);
  if(q1_u32(tail)!=0xccddeeff || q1_u32(tail+4)!=0xccddeeff)return -EPROTO;
  if(at==next->floor)next->after_floor=1;
  if(next->after_floor && !next->gap){
   prefix=n<23?n:23;sim_pin_copy(packet,ring,cap,at+8,prefix);word=q1_u32(packet+8);
   if((word&65535)==193){
    seq=(word>>16)&32767;
    if(n<23 || q1_u32(packet) || q1_u32(packet+4)!=n || q1_u32(packet+12) ||
       (packet[16]|((u32)packet[17]<<8))!=n-16 ||
       ((word>>31) && next->last_ccci && ((seq-next->last_ccci)&32767)!=1)) {
     next->gap=1;uicc_zero_aid(&next->flow);
    }else{
     next->last_ccci=seq;
     if(next->atr.phase==ATR_WAIT && (n==23 || n==28 || n==280)){
      sim_pin_copy(packet,ring,cap,at+8,n);
      if(c28_receive(&next->atr,packet,n)==1){
       next->match[2].valid=1;next->match[2].at=at;next->match[2].size=n;
       next->match[2].word=word;next->match[2].cmd=(u32)packet[20]<<8|packet[21];next->match[2].aseq=packet[19];
      }
     }
     if((packet[20]==1 && packet[21]==1 && n==23) || (packet[20]==5 && (packet[21]==15 || packet[21]==5)) || (packet[20]==128 && packet[21]==1)) {
      if(n<=sizeof(packet)){
       sim_pin_copy(packet,ring,cap,at+8,n);before=next->flow.phase;
       if(uicc_receive(&next->flow,1,1,packet,n)){
        if ((before==UICC_APPS_PENDING || before==UICC_FILE_PENDING) && next->flow.phase!=UICC_RESET) {
         unsigned int j=before==UICC_FILE_PENDING;
         next->match[j].valid=1;next->match[j].at=at;next->match[j].size=n;
         next->match[j].word=word;next->match[j].cmd=(u32)packet[20]<<8|packet[21];next->match[j].aseq=packet[19];
        }
        if(before==UICC_APPS_PENDING && next->flow.phase!=UICC_RESET)next->apps_reply=1;
        if(before==UICC_FILE_PENDING && next->flow.phase!=UICC_RESET)next->file_reply=1;
       }
      }
     }
    }
   }
  }
  available-=extent;at=(at+extent)%cap;
 }
 next->cursor=wr;next->have_cursor=1;
 return 0;
}
