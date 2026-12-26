/* SPDX-License-Identifier: GPL-2.0-only */
/* Fixed6297 EXP profile. CPU-buffer parsing only; no IO address from MD. */
#ifndef A22X_EXP_CONTROL_PROTOCOL_H
#define A22X_EXP_CONTROL_PROTOCOL_H
#include "rings.h"
#ifdef __KERNEL__
#include <linux/types.h>
#include <linux/errno.h>
#else
#include <stdint.h>
#include <stddef.h>
#include <errno.h>
typedef uint32_t u32;
typedef uint64_t u64;
typedef unsigned char u8;
#endif
#define XC_BYTES A22X_XRING_MAP
#define XC_WORDS 10U
#define XC_TX0 A22X_XRING_TX_AT(0)
#define XC_WAIT 1
struct xc_packet {
 u32 length,frame_bytes,data0,message,channel_seq,reserved;
 u32 rx_read,rx_write,tx_read,tx_write;
};
static inline u32 xc_u32(const u8 *p)
{return (u32)p[0]|((u32)p[1]<<8)|((u32)p[2]<<16)|((u32)p[3]<<24);}
static inline u32 xc_reply_word(u32 i)
{
 const u32 words[]={0xaabbaabbU,16,0xffffffffU,4,0x80000001U,0x45584350U,0xccddeeffU,0xccddeeffU};
 return i<8?words[i]:0;
}
static inline int xc_geometry(const u8 *p,size_t bytes)
{
 const u32 lengths[16]=A22X_EXCEPTION_RX_INIT;
 u32 at=0,q,k;
 if(!p||bytes!=XC_BYTES)return -EINVAL;
 for(q=0;q<16;q++){
  u32 n=lengths[q],span=A22X_RING_SPAN(n,n);const u32 fields[]={8,12,20,24};
  if(xc_u32(p+at)!=0xee0000eeU||xc_u32(p+at+4)!=0xee0000eeU||
     xc_u32(p+at+16)!=n||xc_u32(p+at+28)!=n||
     xc_u32(p+at+span-8)!=0xff0000ffU||xc_u32(p+at+span-4)!=0xff0000ffU)return -ERANGE;
  for(k=0;k<4;k++){
   u32 v=xc_u32(p+at+fields[k]);if((n&&v>=n)||(!n&&v))return -ERANGE;
  }
  at+=span;
 }
 return at==A22X_XRING_USED?0:-ERANGE;
}
static inline u32 xc_logical_u32(const u8 *p,u32 at)
{
 u32 v=0,k;for(k=0;k<4;k++)v|=(u32)p[32+(at+k)%A22X_XRING_RX(0)]<<(8*k);return v;
}
static inline int xc_packet_read(const u8 *p,size_t bytes,struct xc_packet *out)
{
 u32 available,marker,length,frame,at;int ret=xc_geometry(p,bytes);if(ret)return ret;
 if(!out)return -EINVAL;
 out->rx_read=xc_u32(p+8);out->rx_write=xc_u32(p+12);
 out->tx_read=xc_u32(p+20);out->tx_write=xc_u32(p+24);
 at=out->rx_read;available=(out->rx_write+A22X_XRING_RX(0)-at)%A22X_XRING_RX(0);
 if(available<32)return XC_WAIT;
 marker=xc_logical_u32(p,at);length=xc_logical_u32(p,at+4);
 if(marker!=0xaabbaabbU||length<16||length>0x2ff0U)return -EPROTO;
 frame=(length+23U)&~7U;if(frame>available)return XC_WAIT;
 if(xc_logical_u32(p,at+frame-8)!=0xccddeeffU||
    xc_logical_u32(p,at+frame-4)!=0xccddeeffU)return -EPROTO;
 out->length=length;out->frame_bytes=frame;
 out->data0=xc_logical_u32(p,at+8);out->message=xc_logical_u32(p,at+12);
 out->channel_seq=xc_logical_u32(p,at+16);out->reserved=xc_logical_u32(p,at+20);
 return 0;
}
/* Same predicate as stock ccci_md_check_rx_seq_num, without force-assert IO. */
static inline int xc_sequence(u32 channel_seq,int previous)
{
 u32 seq=(channel_seq>>16)&0x7fffU;
 if((channel_seq>>31)&&previous!=0&&((seq-(u32)previous)&0x7fffU)!=1)return -EPROTO;
 return 0;
}
static inline int xc_admit_md_ex(const u8 *p,size_t bytes,struct xc_packet *out)
{
 int ret=xc_packet_read(p,bytes,out);if(ret)return ret==XC_WAIT?-EAGAIN:ret;
 if(out->rx_read||out->rx_write!=32||out->tx_read||out->tx_write||out->length!=16||
    out->message!=4||(out->channel_seq&0xffffU)||out->reserved!=0x45584350U)return -EPROTO;
 return xc_sequence(out->channel_seq,-1);
}
static inline int xc_observe_rec_ok(const u8 *p,size_t bytes,int previous,struct xc_packet *out)
{
 int ret=xc_packet_read(p,bytes,out);if(ret<0)return ret;
 if(out->rx_read!=32||out->tx_write!=32||(out->tx_read!=0&&out->tx_read!=32))return -EPROTO;
 if(ret==XC_WAIT)return ret;
 if(out->message!=6||(out->channel_seq&0xffffU)||out->reserved!=0x45524543U)return -EPROTO;
 return xc_sequence(out->channel_seq,previous);
}
#endif
