/* SPDX-License-Identifier: GPL-2.0-only */
#include "md_ex.h"
static int mc_error(int r){return r>0?-EPROTO:r;}
static int mc_deadline(const struct mc_io *io,struct mc_state *s)
{
 u64 n=io->now_ns(io->ctx),after;int ret;
 if(n<s->start_ns||n-s->start_ns>=MC_TOTAL_NS)return -ETIMEDOUT;
 ret=mc_error(io->guard_fn(io->ctx));if(ret)return ret;
 after=io->now_ns(io->ctx);
 return after<n||after-s->start_ns>=MC_TOTAL_NS?-ETIMEDOUT:0;
}
static int mc_pair(const struct mc_io *io,struct mc_state *s)
{
 int ret=mc_error(io->read_pending(io->ctx,&s->last_pending));
 if(!ret)ret=mc_error(io->read_busy(io->ctx,&s->last_busy));
 return ret;
}
static int mc_clean(const struct mc_state *s,int before_ack)
{
 if((s->last_pending&0xffff0000U)||(s->last_busy&0xffff0001U))return -EPROTO;
 return !!(s->last_pending&1U)!=!!before_ack?-EPROTO:0;
}
static int mc_packet_valid(const struct xc_packet *p,u32 prior)
{
 if(p->length<16||p->length>0x2ff0U||p->frame_bytes!=((p->length+23U)&~7U)||
    p->message!=6||(p->channel_seq&0xffffU)||p->reserved!=0x45524543U||
    p->rx_read!=32||p->rx_write>=A22X_XRING_RX(0)||p->tx_write!=32||
    (p->tx_read!=0&&p->tx_read!=32)||
    (p->rx_write+A22X_XRING_RX(0)-32)%A22X_XRING_RX(0)<p->frame_bytes)return -EPROTO;
 return xc_sequence(p->channel_seq,(int)((prior>>16)&0x7fffU));
}
static int mc_packet_follows(const struct xc_packet *before,const struct xc_packet *after)
{
 if(before->length!=after->length||before->frame_bytes!=after->frame_bytes||
    before->data0!=after->data0||before->message!=after->message||
    before->channel_seq!=after->channel_seq||before->reserved!=after->reserved||
    before->rx_read!=after->rx_read||before->rx_write!=after->rx_write||
    before->tx_write!=after->tx_write||before->tx_read>after->tx_read)return -ESTALE;
 return 0;
}
int mc_pre_send_recok(struct mc_state *s,const struct xc_packet *packet)
{
 int ret;
 if(!s||!packet)return -EINVAL;
 if((s->phase!=4&&s->phase!=5)||!s->publish_verified)return -EPROTO;
 ++s->early_checks;
 ret=mc_packet_valid(packet,s->publish.rx_channel_seq);if(ret)return ret;
 if(packet->rx_write!=(32+packet->frame_bytes)%A22X_XRING_RX(0))return -EPROTO;
 if(s->early_recok_seen){ret=mc_packet_follows(&s->early_recok,packet);if(ret)return ret;}
 s->early_recok=*packet;s->early_recok_seen=1;return 0;
}
static int mc_send_clean(const struct mc_io *io,struct mc_state *s)
{
 struct xc_packet packet={0};int ret;
 if((s->last_pending&0xffff0000U)||(s->last_busy&0xffff0001U))return -EPROTO;
 if(!(s->last_pending&1U))return 0;
 ret=io->observe_recok(io->ctx,&packet);if(ret)return ret<0?ret:-EPROTO;
 return mc_pre_send_recok(s,&packet);
}
int mc_export(const struct mc_io *io,struct mc_state *s)
{
 int ret,observed;u64 now;struct xc_packet packet;
 if(!io||!s||!io->generation||!io->completed_cq_epoch||!io->guard_fn||
    !io->read_pending||!io->read_busy||!io->publish_exp||!io->ack_pending||
    !io->set_busy||!io->trigger||!io->observe_recok||!io->capture||
    !io->order_fn||!io->now_ns||!io->sleep_ms)return -EINVAL;
 if(s->attempted)return -EALREADY;
 s->attempted=1;s->phase=1;s->start_ns=io->now_ns(io->ctx);
 if(s->start_ns<io->completed_cq_epoch||s->start_ns-io->completed_cq_epoch>=MC_FRESH_NS){ret=-ESTALE;goto done;}
 ret=mc_deadline(io,s);if(ret)goto done;
 ret=mc_pair(io,s);if(ret)goto done;
 s->initial_pending=s->last_pending;s->initial_busy=s->last_busy;
 ret=mc_deadline(io,s);if(ret)goto done;
 ret=mc_clean(s,1);if(ret)goto done;
 s->phase=2;++s->capture_attempts[0];ret=mc_error(io->capture(io->ctx,0));if(ret)goto done;
 ret=mc_deadline(io,s);if(ret)goto done;
 ret=mc_pair(io,s);if(ret)goto done;ret=mc_clean(s,1);if(ret)goto done;
 ret=mc_deadline(io,s);if(ret)goto done;
 s->phase=3;++s->ack_attempts;ret=mc_error(io->ack_pending(io->ctx,1));
 io->order_fn(io->ctx);if(ret)goto done;
 ret=mc_deadline(io,s);if(ret)goto done;
 ret=mc_pair(io,s);if(ret)goto done;ret=mc_clean(s,0);if(ret)goto done;
 ret=mc_deadline(io,s);if(ret)goto done;
 s->phase=4;++s->publish_attempts;ret=mc_error(io->publish_exp(io->ctx,&s->publish));
 io->order_fn(io->ctx);if(ret)goto done;
 if(s->publish.attempted!=1||s->publish.generation!=io->generation||
    s->publish.write_attempts!=10||s->publish.readbacks!=10||
    s->publish.post_copies!=2||s->publish.verified!=1){ret=-EPROTO;goto done;}
 s->publish_verified=1;
 ret=mc_deadline(io,s);if(ret)goto done;
 ret=mc_pair(io,s);if(ret)goto done;ret=mc_send_clean(io,s);if(ret)goto done;
 ret=mc_deadline(io,s);if(ret)goto done;
 s->phase=5;++s->busy_attempts;ret=mc_error(io->set_busy(io->ctx,1));
 io->order_fn(io->ctx);if(ret)goto done;
 ret=mc_deadline(io,s);if(ret)goto done;
 ++s->trigger_attempts;ret=mc_error(io->trigger(io->ctx,0));
 io->order_fn(io->ctx);if(ret)goto done;
 s->phase=6;s->poll_start_ns=io->now_ns(io->ctx);
 for(;;){
  ret=mc_deadline(io,s);if(ret)goto done;
  now=io->now_ns(io->ctx);
  if(now<s->poll_start_ns||now-s->poll_start_ns>=MC_POLL_NS){ret=-ETIMEDOUT;goto done;}
  ret=mc_pair(io,s);if(ret)goto done;
  ret=mc_deadline(io,s);if(ret)goto done;
  now=io->now_ns(io->ctx);
  if(now<s->poll_start_ns||now-s->poll_start_ns>=MC_POLL_NS){ret=-ETIMEDOUT;goto done;}
  if((s->last_pending&0xffff0000U)||(s->last_busy&0xffff0000U)){ret=-EPROTO;goto done;}
  ++s->polls;packet=(struct xc_packet){0};observed=io->observe_recok(io->ctx,&packet);
  now=io->now_ns(io->ctx);
  if(observed<0){ret=observed;goto done;}
  if(now<s->poll_start_ns||now-s->poll_start_ns>=MC_POLL_NS){ret=-ETIMEDOUT;goto done;}
  ret=mc_deadline(io,s);if(ret)goto done;
  if(observed!=0&&observed!=XC_WAIT){ret=-EPROTO;goto done;}
  if(!observed){
   ret=mc_packet_valid(&packet,s->publish.rx_channel_seq);if(ret)goto done;
   if(s->early_recok_seen){ret=mc_packet_follows(&s->early_recok,&packet);if(ret)goto done;}
   if(packet.tx_read==32){s->recok=packet;s->recok_seen=1;s->recok_observed_ns=now;break;}
  }
  io->sleep_ms(io->ctx,10);
 }
 s->phase=7;++s->capture_attempts[1];ret=mc_error(io->capture(io->ctx,1));if(ret)goto done;
 ret=mc_deadline(io,s);if(ret)goto done;
 s->phase=8;ret=mc_pair(io,s);if(ret)goto done;
 if((s->last_pending&0xffff0000U)||(s->last_busy&0xffff0000U)){ret=-EPROTO;goto done;}
 ret=mc_deadline(io,s);if(ret)goto done;
 s->phase=9;ret=0;
done:
 s->error=ret;s->end_ns=io->now_ns(io->ctx);return ret;
}
