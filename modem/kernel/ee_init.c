/* SPDX-License-Identifier: GPL-2.0-only */
#include "ee_init.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#else
#include <errno.h>
#endif
#define NS_MS 1000000ULL
#define POLL_NS (6000ULL*NS_MS)
#define TOTAL_NS (8500ULL*NS_MS)
static int deadline(const struct ee_init_io *io,struct ee_init_state *s,u64 limit)
{
 u64 n=io->now_ns(io->ctx),after;int ret;
 if(n<s->start_ns || n-s->start_ns>=limit)return -ETIMEDOUT;
 ret=io->guard_fn(io->ctx);if(ret)return ret;
 after=io->now_ns(io->ctx);
 if(after<n || after<s->start_ns || after-s->start_ns>=limit)return -ETIMEDOUT;
 return 0;
}
static int ack(const struct ee_init_io *io,struct ee_init_state *s,u32 index)
{
 int ret=deadline(io,s,index?POLL_NS:TOTAL_NS);
 if(ret)return ret;
 /* Count before effectful callback; never retry a possibly applied write. */
 ++s->ack_attempts[index];
 ret=io->ack_pending(io->ctx,1U<<(16+index));
 io->order_fn(io->ctx);
 return ret;
}
int ee_init_export(const struct ee_init_io *io,struct ee_init_state *s)
{
 u32 p,b;int ret;
 if(!io || !s || !io->guard_fn || !io->read_pending || !io->read_busy ||
    !io->ack_pending || !io->set_busy || !io->trigger || !io->order_fn ||
    !io->capture || !io->now_ns || !io->sleep_ms)return -EINVAL;
 if(s->attempted)return -EALREADY;
 s->attempted=1;s->phase=1;s->start_ns=io->now_ns(io->ctx);
 ret=io->guard_fn(io->ctx);if(ret)goto done;
 ret=io->read_pending(io->ctx,&p);if(ret)goto done;
 ret=io->read_busy(io->ctx,&b);if(ret)goto done;
 s->initial_pending=s->last_pending=p;s->initial_busy=b;
 if(!(p&EE_INIT) || (p&0xfffe0000U) || (b&0xffff0000U)){ret=-EPROTO;goto done;}
 s->phase=2;++s->capture_attempts[0];ret=io->capture(io->ctx,0);if(ret)goto done;
 ret=deadline(io,s,TOTAL_NS);if(ret)goto done;
 /* Recheck exact pending/busy state after the pre-snapshot, before any write. */
 ret=io->read_pending(io->ctx,&p);if(ret)goto done;
 ret=io->read_busy(io->ctx,&b);if(ret)goto done;
 if(!(p&EE_INIT) || (p&0xfffe0000U) || (b&0xffff0000U)){ret=-EPROTO;goto done;}
 s->phase=3;ret=ack(io,s,0);if(ret)goto done;
 ret=io->read_pending(io->ctx,&p);if(ret)goto done;
 s->last_pending=p;
 if(p&(EE_INIT|EE_ALLQ_RESET|0xfff00000U)){ret=-EIO;goto done;}
 ret=deadline(io,s,TOTAL_NS);if(ret)goto done;
 s->phase=4;++s->busy_attempts;ret=io->set_busy(io->ctx,EE_INIT);io->order_fn(io->ctx);if(ret)goto done;
 ret=deadline(io,s,TOTAL_NS);if(ret)goto done;
 ++s->trigger_attempts;ret=io->trigger(io->ctx,16);io->order_fn(io->ctx);if(ret)goto done;
 s->phase=5;
 for(;;){
  ret=deadline(io,s,POLL_NS);if(ret)goto done;
  ++s->polls;ret=io->read_pending(io->ctx,&p);if(ret)goto done;s->last_pending=p;
  if(p&(EE_INIT|EE_ALLQ_RESET|0xfff00000U)){ret=-EPROTO;goto done;}
  if(!s->init_done_seen && (p&EE_INIT_DONE)){
   s->init_done_seen=1;ret=ack(io,s,1);if(ret)goto done;
  }
  if(s->init_done_seen && (p&EE_CLEARQ_DONE)){
   s->clearq_done_seen=1;ret=ack(io,s,2);if(ret)goto done;break;
  }
  io->sleep_ms(io->ctx,10);
 }
 s->phase=6;
 /* Stock md_cd_exception(CLEARQ_DONE) allows2s for DHL flush. Preserve it,
  * then stop before ring switch/reset and H2D_EXCEPTION_CLEARQ_ACK. */
 io->sleep_ms(io->ctx,2000);
 ret=deadline(io,s,TOTAL_NS);if(ret)goto done;
 ret=io->read_pending(io->ctx,&p);if(ret)goto done;s->last_pending=p;
 if(p&0xffff0000U){ret=-EPROTO;goto done;}
 s->phase=7;++s->capture_attempts[1];ret=io->capture(io->ctx,1);if(ret)goto done;
 ret=deadline(io,s,TOTAL_NS);if(ret)goto done;
 ret=io->read_pending(io->ctx,&p);if(ret)goto done;s->last_pending=p;
 if(p&0xffff0000U){ret=-EPROTO;goto done;}
 s->phase=8;ret=0;
done:
 s->error=ret;s->end_ns=io->now_ns(io->ctx);return ret;
}
