/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_TERMINAL_CAPTURE_H
#define A22X_TERMINAL_CAPTURE_H
#include "hs1.h"
#include "rings.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif

/* A22XTP01: explicit little-endian wire ABI, no compiler struct layout.
 * This observer has no write/ACK callback and never changes ring cursors.
 * Payloads contain entire RX areas, including unused/private bytes. Keep
 * captures in restricted evidence; public reports contain metadata only.
 */
#define TP_QUEUES 16U
#define TP_HEADER 64U
#define TP_RECORD 128U
#define TP_DATA (TP_HEADER + TP_QUEUES * TP_RECORD)
#define TP_RX_TOTAL A22X_RING_RX_TOTAL
#define TP_SIZE (TP_DATA + TP_RX_TOTAL)
#define TP_MAP_SIZE A22X_RING_MAP
#define TP_STABLE 1U
#define TP_GUARDS 2U
#define TP_SIZES 4U
#define TP_CURSORS 8U
static const u32 tp_sizes[TP_QUEUES][2] = A22X_NORMAL_SIZES_INIT;
struct tp_io {
 void *context;
 int (*read)(void *,u32,void *,u32);
 void (*order)(void *);
 unsigned long long (*clock_ns)(void *);
 u32 (*pending)(void *);
};
static u32 tp_get32(const u8 *p)
{return (u32)p[0]|(u32)p[1]<<8|(u32)p[2]<<16|(u32)p[3]<<24;}
static void tp_put32(u8 *p,u32 v)
{for(unsigned i=0;i<4;i++)p[i]=(u8)(v>>(8*i));}
static void tp_put64(u8 *p,unsigned long long v)
{for(unsigned i=0;i<8;i++)p[i]=(u8)(v>>(8*i));}
static int tp_guard(const u8 *h,const u8 *tail)
{return tp_get32(h)==0xee0000eeU&&tp_get32(h+4)==0xee0000eeU&&tp_get32(tail)==0xff0000ffU&&tp_get32(tail+4)==0xff0000ffU;}
static int tp_cursor(const u8 *h,u32 rx,u32 tx)
{
 u32 rr=tp_get32(h+8),rw=tp_get32(h+12),tr=tp_get32(h+20),tw=tp_get32(h+24);
 return !((rr|rw|tr|tw)&7U)&&(rx?(rr<rx&&rw<rx):(!rr&&!rw))&&(tx?(tr<tx&&tw<tx):(!tr&&!tw));
}
static u32 tp_flags(const u8 *record,u32 rx,u32 tx)
{
 const u8 *pre=record+32,*post=record+72;
 u32 f=0;
 if(!memcmp(pre,post,32)&&!memcmp(record+64,record+104,8))f|=TP_STABLE;
 if(tp_guard(pre,record+64)&&tp_guard(post,record+104))f|=TP_GUARDS;
 if(tp_get32(pre+16)==rx&&tp_get32(pre+28)==tx&&tp_get32(post+16)==rx&&tp_get32(post+28)==tx)f|=TP_SIZES;
 if(tp_cursor(pre,rx,tx)&&tp_cursor(post,rx,tx))f|=TP_CURSORS;
 return f;
}
/* complete=1 means all bounded reads finished, not that every queue was
 * stable or structurally valid. An independent decoder must check each.
 * Unstable, corrupt and partial queues remain captured, never consumed.
 */
static int tp_capture(const struct tp_io *io,u8 *out,size_t capacity,
 unsigned long long run_start,unsigned long long last_success)
{
 u32 offset=0,payload=TP_DATA;
 if(!io||!io->read||!io->order||!io->clock_ns||!io->pending||!out||capacity<TP_SIZE)return -EINVAL;
 memset(out,0,TP_SIZE);memcpy(out,"A22XTP01",8);
 tp_put32(out+8,1);tp_put32(out+12,TP_SIZE);tp_put32(out+16,TP_QUEUES);
 tp_put64(out+24,run_start);tp_put64(out+32,last_success);
 tp_put64(out+40,io->clock_ns(io->context));tp_put32(out+56,io->pending(io->context));
 for(unsigned q=0;q<TP_QUEUES;q++){
  u8 *r=out+TP_HEADER+q*TP_RECORD;u32 rx=tp_sizes[q][0],tx=tp_sizes[q][1],extent=A22X_RING_SPAN(rx,tx);int rc;
  if(offset>TP_MAP_SIZE||extent>TP_MAP_SIZE-offset||payload>TP_SIZE||rx>TP_SIZE-payload)return -EOVERFLOW;
  tp_put32(r,q);tp_put32(r+4,offset);tp_put32(r+8,rx);tp_put32(r+12,tx);tp_put32(r+16,payload);tp_put32(r+20,rx);tp_put64(r+112,io->clock_ns(io->context));
  io->order(io->context);
  rc=io->read(io->context,offset,r+32,32);if(rc)return rc;
  rc=io->read(io->context,offset+extent-8,r+64,8);if(rc)return rc;
  io->order(io->context);
  if(rx){rc=io->read(io->context,offset+32,out+payload,rx);if(rc)return rc;}
  io->order(io->context);
  rc=io->read(io->context,offset,r+72,32);if(rc)return rc;
  rc=io->read(io->context,offset+extent-8,r+104,8);if(rc)return rc;
  tp_put64(r+120,io->clock_ns(io->context));tp_put32(r+24,tp_flags(r,rx,tx));
  offset+=extent;payload+=rx;
 }
 if(payload!=TP_SIZE||offset!=A22X_RING_USED)return -EOVERFLOW;
 tp_put32(out+60,io->pending(io->context));tp_put64(out+48,io->clock_ns(io->context));
 io->order(io->context);tp_put32(out+20,1);return 0;
}
#endif
