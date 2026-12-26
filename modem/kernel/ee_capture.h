/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_EE_CAPTURE_H
#define A22X_EE_CAPTURE_H
#include "ee_init.h"
#include "lk_layout.h"
#include "rings.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <stddef.h>
#include <string.h>
typedef unsigned char u8;
#endif

#define EC_HEADER 1024U
#define EC_DEBUG 0x4000U
#define EC_CCB 1280U
#define EC_EXP A22X_XRING_MAP
#define EC_RINGS A22X_RING_MAP
#define EC_PASS (EC_DEBUG+EC_CCB+EC_EXP+EC_RINGS)
#define EC_SIZE (EC_HEADER+4U*EC_PASS)
#define EC_EVENTS 8U
struct ec_window { u32 ap, md, size, offset; };
static inline struct ec_window ec_win(u32 i)
{
 switch (i) {
 case 0: return (struct ec_window){a22x_mem.exc_ap, a22x_mem.exc_md, EC_DEBUG, 0};
 case 1: return (struct ec_window){a22x_mem.ccb_ctrl_ap, a22x_mem.ccb_ctrl_md, EC_CCB, EC_DEBUG};
 case 2: return (struct ec_window){a22x_mem.exp_rings_ap, a22x_mem.exp_rings_md, EC_EXP, EC_DEBUG + EC_CCB};
 default: return (struct ec_window){a22x_mem.rings_ap, a22x_mem.rings_md, EC_RINGS, EC_DEBUG + EC_CCB + EC_EXP};
 }
}
struct ec_sample {
 u32 attempted,complete; int error;
 u32 pending_before,pending_after,busy_before,busy_after,registers_valid;
 u64 begin,end,pass_start[2],pass_end[2];
 u32 completed_windows[2],equal_mask;
};
struct ec_event {
 u32 offset,value,write_attempted; int error;
 u32 pending_before,busy_before,pending_after,busy_after;
 u64 begin,end;
};
struct ec_io {
 void *ctx;
 int (*guard_fn)(void *);
 int (*read_window)(void *,u32,void *,u32);
 int (*registers)(void *,u32 *,u32 *);
 void (*order_fn)(void *);
 u64 (*now_ns)(void *);
};
static void ec_put32(u8 *p,u32 v)
{ unsigned i;for(i=0;i<4;i++)p[i]=(u8)(v>>(i*8)); }
static void ec_put64(u8 *p,u64 v)
{ unsigned i;for(i=0;i<8;i++)p[i]=(u8)(v>>(i*8)); }
static int ec_deadline(const struct ec_io *io,u64 start)
{
 u64 n;int ret=io->guard_fn(io->ctx);if(ret)return ret;
 n=io->now_ns(io->ctx);
 return n<start||n-start>=250000000ULL?-ETIMEDOUT:0;
}
/* No addresses or lengths come from MD memory. Never resets/consumes a queue.
 * Partial reads remain bounded evidence, and cannot be retried in the same slot.
 */
static int ec_capture(const struct ec_io *io,u8 *wire,size_t size,u32 phase,
                     struct ec_sample *s)
{
 u32 pass,i;u8 *dst;int ret;
 if(!io||!wire||size!=EC_SIZE||!s||phase>1||!io->guard_fn||
    !io->read_window||!io->registers||!io->order_fn||!io->now_ns)return -EINVAL;
 if(s->attempted)return -EALREADY;
 s->attempted=1;s->begin=io->now_ns(io->ctx);
 ret=ec_deadline(io,s->begin);if(ret)goto done;
 ret=io->registers(io->ctx,&s->pending_before,&s->busy_before);if(ret)goto done;
 s->registers_valid=1;
 for(pass=0;pass<2;pass++){
  io->order_fn(io->ctx);s->pass_start[pass]=io->now_ns(io->ctx);
  dst=wire+EC_HEADER+(2U*phase+pass)*EC_PASS;
  for(i=0;i<4;i++){
   struct ec_window w=ec_win(i);
   ret=ec_deadline(io,s->begin);if(ret)goto done;
   ret=io->read_window(io->ctx,i,dst+w.offset,w.size);
   if(ret)goto done;
   s->completed_windows[pass]|=1U<<i;
  }
  io->order_fn(io->ctx);s->pass_end[pass]=io->now_ns(io->ctx);
 }
 ret=ec_deadline(io,s->begin);if(ret)goto done;
 ret=io->registers(io->ctx,&s->pending_after,&s->busy_after);if(ret)goto done;
 s->registers_valid=3;
 for(i=0;i<4;i++){
  struct ec_window w=ec_win(i);
  u8 *a=wire+EC_HEADER+2U*phase*EC_PASS+w.offset;
  if(!memcmp(a,a+EC_PASS,w.size))s->equal_mask|=1U<<i;
 }
 s->complete=1;
done:
 s->error=ret;s->end=io->now_ns(io->ctx);return ret;
}
static void ec_pack_sample(u8 *p,const struct ec_sample *s)
{
 ec_put32(p,s->attempted);ec_put32(p+4,s->complete);ec_put32(p+8,(u32)s->error);
 ec_put32(p+12,s->pending_before);ec_put32(p+16,s->pending_after);
 ec_put32(p+20,s->busy_before);ec_put32(p+24,s->busy_after);
 ec_put32(p+28,s->registers_valid);ec_put64(p+32,s->begin);ec_put64(p+40,s->end);
 ec_put64(p+48,s->pass_start[0]);ec_put64(p+56,s->pass_end[0]);
 ec_put64(p+64,s->pass_start[1]);ec_put64(p+72,s->pass_end[1]);
 ec_put32(p+80,s->equal_mask);ec_put32(p+84,s->completed_windows[0]);
 ec_put32(p+88,s->completed_windows[1]);
}
static void ec_pack(u8 *wire,const struct ee_init_state *s,
 const struct ec_sample samples[2],const struct ec_event events[EC_EVENTS],u32 count)
{
 u32 i;memcpy(wire,"A22XEE01",8);ec_put32(wire+8,1);
 ec_put32(wire+12,EC_SIZE);ec_put32(wire+16,EC_HEADER);
 ec_put32(wire+20,1);
 ec_put32(wire+32,s->attempted);ec_put32(wire+36,s->phase);ec_put32(wire+40,(u32)s->error);
 ec_put32(wire+44,s->initial_pending);ec_put32(wire+48,s->last_pending);
 ec_put32(wire+52,s->initial_busy);
 for(i=0;i<3;i++)ec_put32(wire+56+4*i,s->ack_attempts[i]);
 ec_put32(wire+68,s->busy_attempts);ec_put32(wire+72,s->trigger_attempts);
 ec_put32(wire+76,s->capture_attempts[0]);ec_put32(wire+80,s->capture_attempts[1]);
 ec_put32(wire+84,s->polls);ec_put32(wire+88,s->init_done_seen);
 ec_put32(wire+92,s->clearq_done_seen);ec_put32(wire+96,count);
 ec_put64(wire+128,s->start_ns);ec_put64(wire+136,s->end_ns);
 for(i=0;i<4;i++){
  struct ec_window w=ec_win(i);
  u8 *p=wire+160+16*i;ec_put32(p,w.ap);ec_put32(p+4,w.md);
  ec_put32(p+8,w.size);ec_put32(p+12,w.offset);
 }
 ec_pack_sample(wire+256,&samples[0]);ec_pack_sample(wire+384,&samples[1]);
 for(i=0;i<count&&i<EC_EVENTS;i++){
  const struct ec_event *e=&events[i];u8 *p=wire+512+48*i;
  ec_put32(p,e->offset);ec_put32(p+4,e->value);ec_put32(p+8,e->write_attempted);
  ec_put32(p+12,(u32)e->error);ec_put32(p+16,e->pending_before);
  ec_put32(p+20,e->busy_before);ec_put32(p+24,e->pending_after);
  ec_put32(p+28,e->busy_after);ec_put64(p+32,e->begin);ec_put64(p+40,e->end);
 }
}
#endif
