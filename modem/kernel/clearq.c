/* SPDX-License-Identifier: GPL-2.0-only */
#include "clearq.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#else
#include <errno.h>
#endif
static int cq_error(int ret){return ret>0?-EPROTO:ret;}
static int cq_deadline(const struct cq_io *io,struct cq_state *s)
{
 u64 n=io->now_ns(io->ctx),after;int ret;
 if(n<s->start_ns||n-s->start_ns>=CQ_TOTAL_NS)return -ETIMEDOUT;
 ret=cq_error(io->guard_fn(io->ctx));if(ret)return ret;
 after=io->now_ns(io->ctx);
 return after<n||after-s->start_ns>=CQ_TOTAL_NS?-ETIMEDOUT:0;
}
static int cq_pair(const struct cq_io *io,struct cq_state *s)
{
 int ret=cq_error(io->read_pending(io->ctx,&s->last_pending));
 if(!ret)ret=cq_error(io->read_busy(io->ctx,&s->last_busy));
 return ret;
}
static int cq_pre_valid(struct cq_state *s)
{return(s->last_pending&~0x17fU)||(s->last_busy&0xffff0000U)?-EPROTO:0;}
int cq_export(const struct cq_io *io,struct cq_state *s)
{
 u64 now;int ret;
 if(!io||!s||!io->generation||!io->completed_init_epoch||
    !io->guard_fn||!io->read_pending||!io->read_busy||!io->reset_exp||
    !io->set_busy||!io->trigger||!io->ack_pending||!io->order_fn||
    !io->capture||!io->now_ns||!io->sleep_ms)return -EINVAL;
 if(s->attempted)return -EALREADY;
 s->attempted=1;s->phase=1;s->start_ns=io->now_ns(io->ctx);
 if(s->start_ns<io->completed_init_epoch){ret=-ESTALE;goto done;}
 ret=cq_deadline(io,s);if(ret)goto done;
 ret=cq_pair(io,s);if(ret)goto done;
 s->initial_pending=s->last_pending;s->initial_busy=s->last_busy;
 ret=cq_pre_valid(s);if(ret)goto done;
 s->phase=2;++s->capture_attempts[0];ret=cq_error(io->capture(io->ctx,0));if(ret)goto done;
 ret=cq_deadline(io,s);if(ret)goto done;
 ret=cq_pair(io,s);if(ret)goto done;ret=cq_pre_valid(s);if(ret)goto done;
 ret=cq_deadline(io,s);if(ret)goto done;
 s->phase=3;++s->reset_attempts;ret=cq_error(io->reset_exp(io->ctx,&s->reset));
 io->order_fn(io->ctx);if(ret)goto done;
 if(s->reset.attempted!=1||s->reset.generation!=io->generation||
    s->reset.write_attempts!=64||s->reset.readbacks!=64||
    s->reset.post_copies!=2||s->reset.verified!=1){ret=-EPROTO;goto done;}
 s->reset_verified=1;
 ret=cq_deadline(io,s);if(ret)goto done;
 ret=cq_pair(io,s);if(ret)goto done;ret=cq_pre_valid(s);if(ret)goto done;
 ret=cq_deadline(io,s);if(ret)goto done;
 s->phase=4;++s->busy_attempts;ret=cq_error(io->set_busy(io->ctx,CQ_CLEARQ_ACK));
 io->order_fn(io->ctx);if(ret)goto done;
 ret=cq_deadline(io,s);if(ret)goto done;
 ++s->trigger_attempts;ret=cq_error(io->trigger(io->ctx,17));
 io->order_fn(io->ctx);if(ret)goto done;
 s->phase=5;s->poll_start_ns=io->now_ns(io->ctx);
 for(;;){
  ret=cq_deadline(io,s);if(ret)goto done;
  now=io->now_ns(io->ctx);
  if(now<s->poll_start_ns||now-s->poll_start_ns>=CQ_POLL_NS){ret=-ETIMEDOUT;goto done;}
  ++s->polls;ret=cq_error(io->read_pending(io->ctx,&s->last_pending));if(ret)goto done;
  now=io->now_ns(io->ctx);
  if(now<s->poll_start_ns||now-s->poll_start_ns>=CQ_POLL_NS){ret=-ETIMEDOUT;goto done;}
  if(s->last_pending&(0xffff0000U&~CQ_ALLQ_RESET)){ret=-EPROTO;goto done;}
  if(s->last_pending&CQ_ALLQ_RESET){s->allq_seen=1;s->allq_observed_ns=now;break;}
  io->sleep_ms(io->ctx,10);
 }
 ret=cq_deadline(io,s);if(ret)goto done;
 ret=cq_error(io->read_busy(io->ctx,&s->last_busy));if(ret)goto done;
 if(s->last_busy&(0xffff0000U&~CQ_CLEARQ_ACK)){ret=-EPROTO;goto done;}
 ret=cq_deadline(io,s);if(ret)goto done;
 ++s->ack_attempts;ret=cq_error(io->ack_pending(io->ctx,CQ_ALLQ_RESET));
 io->order_fn(io->ctx);if(ret)goto done;
 ret=cq_pair(io,s);if(ret)goto done;
 if((s->last_pending&0xffff0000U)||(s->last_busy&(0xffff0000U&~CQ_CLEARQ_ACK))){ret=-EPROTO;goto done;}
 s->phase=6;++s->capture_attempts[1];ret=cq_error(io->capture(io->ctx,1));if(ret)goto done;
 ret=cq_deadline(io,s);if(ret)goto done;
 s->phase=7;ret=cq_pair(io,s);if(ret)goto done;
 if((s->last_pending&0xffff0000U)||(s->last_busy&(0xffff0000U&~CQ_CLEARQ_ACK))){ret=-EPROTO;goto done;}
 ret=cq_deadline(io,s);if(ret)goto done;
 s->phase=8;ret=0;
done:
 s->error=ret;s->end_ns=io->now_ns(io->ctx);return ret;
}
