/* SPDX-License-Identifier: GPL-2.0-only */
/* CPU-buffer validation only. This grants no AP writes to MD-owned bytes. */
#ifndef A22X_EXP_POST_OWNERSHIP_H
#define A22X_EXP_POST_OWNERSHIP_H
#include "xc_protocol.h"
struct xp_post {
 struct xc_packet peer;
 u32 tx_consumed,recok_present;
};
static inline u32 xp_ap_offset(u32 i)
{return i==0?8:i==9?24:XC_TX0+4*(i-1);}
static inline u32 xp_ap_value(u32 i)
{return i==0||i==9?32:xc_reply_word(i-1);}
static inline int xp_ap_byte(u32 at)
{
 u32 i;for(i=0;i<XC_WORDS;i++)if(at>=xp_ap_offset(i)&&at<xp_ap_offset(i)+4)return 1;
 return 0;
}
static inline int xp_frame_byte(u32 at,u32 frame_bytes)
{
 if(!frame_bytes||at<32||at>=32+A22X_XRING_RX(0))return 0;
 return ((at-32+A22X_XRING_RX(0)-32)%A22X_XRING_RX(0))<frame_bytes;
}
/* Only the source-qualified q0 two cursors and one fully published REC_OK
 * frame may differ. Partial/unpublished RX writes conservatively fail. */
static inline int xp_classify(const u8 *pre,const u8 *post,size_t bytes,struct xp_post *out)
{
 struct xc_packet initial;u32 i;int ret;
 if(!pre||!post||!out||bytes!=XC_BYTES)return -EINVAL;
 *out=(struct xp_post){0};
 ret=xc_admit_md_ex(pre,bytes,&initial);if(ret)return ret;
 for(i=0;i<XC_WORDS;i++)if(xc_u32(post+xp_ap_offset(i))!=xp_ap_value(i))return -EIO;
 ret=xc_observe_rec_ok(post,bytes,(int)((initial.channel_seq>>16)&0x7fffU),&out->peer);
 if(ret<0)return ret;
 if(ret==XC_WAIT){
  if(out->peer.rx_write!=32)return -ESTALE;
 }else{
  if(out->peer.rx_write!=(32+out->peer.frame_bytes)%A22X_XRING_RX(0))return -EPROTO;
  out->recok_present=1;
 }
 out->tx_consumed=out->peer.tx_read==32;
 for(i=0;i<XC_BYTES;i++){
  if(xp_ap_byte(i)||(i>=12&&i<16)||(i>=20&&i<24)||
     xp_frame_byte(i,out->recok_present?out->peer.frame_bytes:0))continue;
  if(pre[i]!=post[i])return -ESTALE;
 }
 return 0;
}
/* Fully published MD frames stay immutable until the AP advances RX-read.
 * Two copies may contain wait -> REC_OK or TX-read0 ->32 progress; rewind,
 * disappearance or a changed committed frame is rejected. */
static inline int xp_pair(const u8 *pre,const u8 *first,const u8 *second,size_t bytes,
                          struct xp_post out[2])
{
 u32 i;int ret;
 if(!out)return -EINVAL;
 ret=xp_classify(pre,first,bytes,&out[0]);if(ret)return ret;
 ret=xp_classify(pre,second,bytes,&out[1]);if(ret)return ret;
 if(out[0].tx_consumed>out[1].tx_consumed||out[0].recok_present>out[1].recok_present)return -ESTALE;
 if(out[0].recok_present){
  if(out[0].peer.rx_write!=out[1].peer.rx_write||
     out[0].peer.frame_bytes!=out[1].peer.frame_bytes)return -ESTALE;
  for(i=0;i<XC_BYTES;i++)if(xp_frame_byte(i,out[0].peer.frame_bytes)&&first[i]!=second[i])return -ESTALE;
 }
 return 0;
}
#endif
