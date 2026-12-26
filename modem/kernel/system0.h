/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_SYSTEM0_H
#define A22X_SYSTEM0_H
/* One source-bound normal-mode SYSTEM request. This observer never handles
 * PCM, CCISM or arbitrary system commands, and never changes an MD cursor. */
#ifdef __KERNEL__
#include <linux/types.h>
#include <linux/errno.h>
#include <linux/string.h>
typedef u8 s0_u8; typedef u32 s0_u32; typedef u64 s0_u64;
#else
#include <stdint.h>
#include <stddef.h>
#include <errno.h>
#include <string.h>
typedef uint8_t s0_u8; typedef uint32_t s0_u32; typedef uint64_t s0_u64;
#endif
#include "rings.h"
#define S0_RX A22X_RING_RX(A22X_Q0_RING)
#define S0_TX A22X_RING_TX(A22X_Q0_RING)
#define S0_TX_BASE A22X_RING_TX_AT(A22X_Q0_RING)
#define S0_TAIL A22X_RING_TAIL_AT(A22X_Q0_RING)
#define S0_WIRE 512U
#define S0_RING 0U
#define S0_CCIF 1U
#define S0_ARMED 1U
#define S0_STAGED 2U
#define S0_COMMITTED 3U
#define S0_DRAINED 4U
#define S0_UNMODELED 5U
#define S0_FAILED 6U
#define S0_STAGE_BIT 1U
#define S0_VERIFIED_BIT 2U
#define S0_ACK_BIT 4U
#define S0_RX_BIT 8U
#define S0_TX_BIT 16U
#define S0_NOTIFY_BIT 32U
struct s0_io {
 void *ctx;
 s0_u32 (*read)(void *,s0_u32,s0_u32);
 void (*write)(void *,s0_u32,s0_u32,s0_u32);
 void (*copy_from)(void *,s0_u32,void *,size_t);
 void (*copy_to)(void *,s0_u32,const void *,size_t);
 void (*order)(void *);
 int (*fault)(void *);
 s0_u64 (*clock)(void *);
};
struct s0_state {
 s0_u8 wire[S0_WIRE];
 s0_u32 initialized,prepared,phase,seen,published,drained,flags,attempts;
 int error;
 s0_u32 md_read,rx_write,pending_before,busy_before,pending_last,busy_last;
 s0_u32 triggered,coalesced,unknown_size;
 s0_u64 prepared_ns,seen_ns,staged_ns,verified_ns,acked_ns,published_ns,drained_ns,last_ns;
 s0_u32 before_header[10],verified_header[10],last_header[10];
 s0_u8 request[16],frames[64],unknown[16];
};
static inline s0_u32 s0_get(const void *p)
{const s0_u8*b=p;return b[0]|(s0_u32)b[1]<<8|(s0_u32)b[2]<<16|(s0_u32)b[3]<<24;}
static inline void s0_put(void *p,s0_u32 v)
{s0_u8*b=p;b[0]=(s0_u8)v;b[1]=(s0_u8)(v>>8);b[2]=(s0_u8)(v>>16);b[3]=(s0_u8)(v>>24);}
static inline void s0_put64(void *p,s0_u64 v)
{s0_put(p,(s0_u32)v);s0_put((s0_u8*)p+4,(s0_u32)(v>>32));}
static inline void s0_encode(struct s0_state*s)
{
 s0_u8*w=s->wire;unsigned i;
 memset(w,0,S0_WIRE);memcpy(w,"A22XS001",8);s0_put(w+8,1);s0_put(w+12,S0_WIRE);
 s0_put(w+16,s->phase);s0_put(w+20,s->initialized);s0_put(w+24,s->prepared);s0_put(w+28,s->seen);
 s0_put(w+32,s->published);s0_put(w+36,s->drained);s0_put(w+40,(s0_u32)s->error);s0_put(w+44,s->flags);
 s0_put(w+48,s->attempts);s0_put(w+52,s->md_read);s0_put(w+56,s->rx_write);s0_put(w+60,s->unknown_size);
 s0_put64(w+64,s->prepared_ns);s0_put64(w+72,s->seen_ns);s0_put64(w+80,s->staged_ns);s0_put64(w+88,s->verified_ns);
 s0_put64(w+96,s->acked_ns);s0_put64(w+104,s->published_ns);s0_put64(w+112,s->drained_ns);s0_put64(w+120,s->last_ns);
 s0_put(w+128,32);s0_put(w+132,64);s0_put(w+136,0);s0_put(w+140,64);
 s0_put(w+144,s->pending_before);s0_put(w+148,s->busy_before);s0_put(w+152,s->pending_last);s0_put(w+156,s->busy_last);
 s0_put(w+160,0);s0_put(w+164,s->published?2:0);s0_put(w+168,0);s0_put(w+172,s->coalesced);
 s0_put(w+176,s->triggered);s0_put(w+180,s->published?2:0);s0_put(w+184,S0_RX);s0_put(w+188,S0_TX);
 /*192/196 stay0: cursor progress is not firmware-handler or SIM proof. */
 memcpy(w+208,s->request,16);memcpy(w+224,s->frames,64);
 for(i=0;i<10;i++){s0_put(w+288+4*i,s->before_header[i]);s0_put(w+328+4*i,s->verified_header[i]);s0_put(w+368+4*i,s->last_header[i]);}
 memcpy(w+408,s->unknown,16);
}
static inline void s0_init(struct s0_state*s)
{memset(s,0,sizeof(*s));s->initialized=1;s0_encode(s);}
static inline int s0_io_valid(const struct s0_io*io)
{return io&&io->read&&io->write&&io->copy_from&&io->copy_to&&io->order&&io->fault&&io->clock;}
static inline int s0_stamp(const struct s0_io*io,struct s0_state*s,s0_u64*out)
{
 s0_u64 now=io->clock(io->ctx);
 if(!now||now<s->last_ns)return -ERANGE;
 s->last_ns=now;if(out)*out=now;return 0;
}
static inline int s0_fail(struct s0_state*s,int error)
{if(!s->error)s->error=error;s->phase=S0_FAILED;s0_encode(s);return s->error;}
static inline void s0_header(const struct s0_io*io,s0_u32 h[10])
{
 unsigned i;io->order(io->ctx);
 for(i=0;i<8;i++)h[i]=io->read(io->ctx,S0_RING,4*i);
 h[8]=io->read(io->ctx,S0_RING,S0_TAIL);h[9]=io->read(io->ctx,S0_RING,S0_TAIL+4);
}
static inline int s0_guard(const struct s0_io*io,struct s0_state*s,s0_u32 rx,s0_u32 tx,s0_u32 mask,int empty)
{
 s0_u32*h=s->last_header;
 s->pending_last=io->read(io->ctx,S0_CCIF,16);s->busy_last=io->read(io->ctx,S0_CCIF,4);
 if(!(mask&1U)||(mask&~0xffffU)||(s->pending_last&~mask)||(s->busy_last&~mask))return -EPROTO;
 s0_header(io,h);
 if(h[0]!=0xee0000eeU||h[1]!=0xee0000eeU||h[8]!=0xff0000ffU||h[9]!=0xff0000ffU||h[4]!=S0_RX||h[7]!=S0_TX)return -EPROTO;
 if(h[2]!=rx||h[6]!=tx)return -ESTALE;
 if(h[3]>=S0_RX||(h[3]&7U)||h[5]>=S0_TX||(h[5]&3U))return -EPROTO;
 if(empty&&h[5]!=0)return -EBUSY;
 s->rx_write=h[3];return 0;
}
static inline int s0_prepare(const struct s0_io*io,struct s0_state*s,s0_u32 mask)
{
 int ret;
 if(!s0_io_valid(io)||!s||!s->initialized)return -EINVAL;
 if(s->prepared||s->phase)return -EALREADY;
 ret=s0_guard(io,s,32,0,mask,1);if(ret)return s0_fail(s,ret);
 memcpy(s->before_header,s->last_header,sizeof(s->before_header));
 ret=s0_stamp(io,s,&s->prepared_ns);if(ret)return s0_fail(s,ret);
 s->prepared=1;s->phase=S0_ARMED;s0_encode(s);return 0;
}
static inline void s0_make_frames(s0_u8 out[64])
{
 unsigned i;
 memset(out,0,64);
 for(i=0;i<2;i++){
  s0_u8*f=out+32*i;s0_put(f,0xaabbaabbU);s0_put(f+4,16);s0_put(f+8,0xffffffffU);
  s0_put(f+12,i?0x126:0x10e);s0_put(f+16,0x80000003U+(i<<16));s0_put(f+20,0);
  s0_put(f+24,0xccddeeffU);s0_put(f+28,0xccddeeffU);
 }
}
static inline int s0_request_exact(const s0_u8*q)
{return s0_get(q)==0xffffffffU&&s0_get(q+4)==0x110&&s0_get(q+8)==2&&s0_get(q+12)==0;}
static inline int s0_tick(const struct s0_io*io,struct s0_state*s,s0_u32 mask)
{
 s0_u8 input[32],verify[64];s0_u32 available,notify;int ret;
 if(!s0_io_valid(io)||!s||!s->initialized||!s->prepared)return -EINVAL;
 if(s->phase==S0_FAILED)return s->error;
 if(s->phase==S0_DRAINED||s->phase==S0_UNMODELED)return 0;
 ret=s0_stamp(io,s,NULL);if(ret)return s0_fail(s,ret);
 if(s->phase==S0_COMMITTED){
  ret=s0_guard(io,s,64,64,mask,0);if(ret)return s0_fail(s,ret);
  if(s->last_header[5]>64||s->last_header[5]<s->md_read)return s0_fail(s,-EPROTO);
  s->md_read=s->last_header[5];
  if(s->md_read==64){s->drained=1;s->phase=S0_DRAINED;ret=s0_stamp(io,s,&s->drained_ns);if(ret)return s0_fail(s,ret);}
  s0_encode(s);return 0;
 }
 if(s->phase!=S0_ARMED)return s0_fail(s,-EPROTO);
 ret=s0_guard(io,s,32,0,mask,1);if(ret)return s0_fail(s,ret);
 available=(s->rx_write+S0_RX-32)%S0_RX;
 if(available<32){s0_encode(s);return 0;}
 io->copy_from(io->ctx,64,input,32);
 if(s0_get(input)!=0xaabbaabbU)return s0_fail(s,-EPROTO);
 if(s0_get(input+4)!=16){s->unknown_size=s0_get(input+4);memcpy(s->unknown,input+8,16);s->phase=S0_UNMODELED;s0_encode(s);return 0;}
 if(s0_get(input+24)!=0xccddeeffU||s0_get(input+28)!=0xccddeeffU)return s0_fail(s,-EPROTO);
 if(!s0_request_exact(input+8)){s->unknown_size=16;memcpy(s->unknown,input+8,16);s->phase=S0_UNMODELED;s0_encode(s);return 0;}
 s->seen=1;s->attempts=1;memcpy(s->request,input+8,16);s0_make_frames(s->frames);
 memcpy(s->before_header,s->last_header,sizeof(s->before_header));s->pending_before=s->pending_last;s->busy_before=s->busy_last;
 ret=s0_stamp(io,s,&s->seen_ns);if(ret)return s0_fail(s,ret);
 ret=io->fault(io->ctx);if(ret)return s0_fail(s,ret);
 ret=s0_guard(io,s,32,0,mask,1);if(ret)return s0_fail(s,ret);
 io->copy_from(io->ctx,64,verify,32);if(memcmp(verify,input,32))return s0_fail(s,-ESTALE);
 s->phase=S0_STAGED;io->copy_to(io->ctx,S0_TX_BASE,s->frames,64);s->flags|=S0_STAGE_BIT;io->order(io->ctx);
 ret=s0_stamp(io,s,&s->staged_ns);if(ret)return s0_fail(s,ret);
 io->copy_from(io->ctx,S0_TX_BASE,verify,64);if(memcmp(verify,s->frames,64))return s0_fail(s,-EIO);
 ret=io->fault(io->ctx);if(ret)return s0_fail(s,ret);
 ret=s0_guard(io,s,32,0,mask,1);if(ret)return s0_fail(s,ret);
 io->copy_from(io->ctx,64,verify,32);if(memcmp(verify,input,32))return s0_fail(s,-ESTALE);
 s->flags|=S0_VERIFIED_BIT;memcpy(s->verified_header,s->last_header,sizeof(s->verified_header));
 ret=s0_stamp(io,s,&s->verified_ns);if(ret)return s0_fail(s,ret);
 io->write(io->ctx,S0_CCIF,20,1);s->flags|=S0_ACK_BIT;io->order(io->ctx);
 ret=s0_stamp(io,s,&s->acked_ns);if(ret)return s0_fail(s,ret);
 io->write(io->ctx,S0_RING,8,64);s->flags|=S0_RX_BIT;io->order(io->ctx);
 if(io->read(io->ctx,S0_RING,8)!=64)return s0_fail(s,-EIO);
 io->write(io->ctx,S0_RING,24,64);s->flags|=S0_TX_BIT;io->order(io->ctx);
 if(io->read(io->ctx,S0_RING,24)!=64)return s0_fail(s,-EIO);
 s->published=1;ret=s0_stamp(io,s,&s->published_ns);if(ret)return s0_fail(s,ret);
 ret=io->fault(io->ctx);if(ret)return s0_fail(s,ret);
 notify=io->read(io->ctx,S0_CCIF,4);s->busy_last=notify;
 if(notify&~mask)return s0_fail(s,-EPROTO);
 if(notify&1)s->coalesced=1;
 else{io->write(io->ctx,S0_CCIF,4,1);io->write(io->ctx,S0_CCIF,12,0);s->triggered=1;}
 s->flags|=S0_NOTIFY_BIT;s->phase=S0_COMMITTED;
 ret=s0_stamp(io,s,NULL);if(ret)return s0_fail(s,ret);
 s0_encode(s);return 0;
}
#endif
