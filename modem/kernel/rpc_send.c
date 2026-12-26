// SPDX-License-Identifier: GPL-2.0-only
#include "rpc_send.h"
#include "rings.h"
#include "board_service.h"
#include "gpio_map.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif
int a22x_send_board_rpc_batch(const struct a22x_rpc_io *io,
 const void *frame, const struct a22x_tx_plan *p, unsigned int step, u32 old_rx, const struct a22x_rpc_query *q, struct a22x_rpc_send_result *r)
{
 u8 check[56];
 int ret;
 u32 new_rx,old_tx,new_tx,notify;
 if (!io||!frame||!p||!q||!r||!io->read||!io->write||!io->copy_from||
     !io->copy_to||!io->order||!io->fault) return -EINVAL;
 memset(r,0,sizeof(*r));
 if (step>=A22X_RPC_BATCH_LIMIT) return -EOPNOTSUPP;
 if(!a22x_board_query_valid(q)||
    q->request_size<40||q->request_size>A22X_RPC_QUERY_MAX||
    q->rx_extent!=((q->request_size+23)&~7U)||(old_rx&7))return -EPROTO;
 if(!step&&(old_rx||q->request_size!=60||q->value!=171))return -EPROTO;
 if(step&&(old_rx<80+(step-1)*56||old_rx>80+(step-1)*120))return -EPROTO;
 new_rx=old_rx+q->rx_extent;
 old_tx=step*56; new_tx=old_tx+56;
 if (p->frame_size!=56||p->next_write!=new_tx||p->tx_data_offset!=A22X_RING_TX_AT(A22X_RPC_RING_NO)||
     p->write_offset!=old_tx||p->first_size!=56||p->second_size) return -EPROTO;
 ret=io->fault(io->ctx);if(ret)return ret;
 if(io->read(io->ctx,A22X_RPC_CCIF,0x10)!=2||(io->read(io->ctx,A22X_RPC_CCIF,4)&~2U)||
    io->read(io->ctx,A22X_RPC_RING,8)!=old_rx||io->read(io->ctx,A22X_RPC_RING,12)<new_rx||
    io->read(io->ctx,A22X_RPC_RING,12)>=A22X_RING_RX(A22X_RPC_RING_NO)||
    (io->read(io->ctx,A22X_RPC_RING,12)&7)||
    io->read(io->ctx,A22X_RPC_RING,20)!=old_tx||io->read(io->ctx,A22X_RPC_RING,24)!=old_tx||
    io->read(io->ctx,A22X_RPC_RING,16)!=A22X_RING_RX(A22X_RPC_RING_NO)||io->read(io->ctx,A22X_RPC_RING,28)!=A22X_RING_TX(A22X_RPC_RING_NO))
  return -EBUSY;
 io->copy_to(io->ctx,p->tx_data_offset+old_tx,frame,56);r->staged=1;
 io->order(io->ctx);
 io->copy_from(io->ctx,p->tx_data_offset+old_tx,check,56);
 if(memcmp(check,frame,56))return -EIO;
 ret=io->fault(io->ctx);if(ret)return ret;
 if(io->read(io->ctx,A22X_RPC_CCIF,0x10)!=2||(io->read(io->ctx,A22X_RPC_CCIF,4)&~2U)||
    io->read(io->ctx,A22X_RPC_RING,8)!=old_rx||
    io->read(io->ctx,A22X_RPC_RING,20)!=old_tx||io->read(io->ctx,A22X_RPC_RING,24)!=old_tx)return -EBUSY;
 r->verified=1;
 io->write(io->ctx,A22X_RPC_CCIF,0x14,2);r->acked=1;
 io->order(io->ctx);
 if(io->read(io->ctx,A22X_RPC_CCIF,0x10)&~0x17fU)return -EPROTO;
 io->write(io->ctx,A22X_RPC_RING,8,new_rx);r->rx_written=1;
 io->order(io->ctx);
 if(io->read(io->ctx,A22X_RPC_RING,8)!=new_rx)return -EIO;
 io->write(io->ctx,A22X_RPC_RING,24,new_tx);r->tx_written=1;
 io->order(io->ctx);
 if(io->read(io->ctx,A22X_RPC_RING,24)!=new_tx||(io->read(io->ctx,A22X_RPC_CCIF,4)&~2U))return -EIO;
 ret=io->fault(io->ctx);if(ret)return ret;
 /* Vendor publishes the ring before checking notification BUSY. If the
  * old queue1 notification is still pending, it covers the new data too.
  * Never force-clear BUSY or send a duplicate doorbell. */
 notify=io->read(io->ctx,A22X_RPC_CCIF,4);
 if(notify&~2U)return -EBUSY;
 if(notify&2){r->coalesced=1;return 0;}
 io->write(io->ctx,A22X_RPC_CCIF,4,2);
 io->write(io->ctx,A22X_RPC_CCIF,0xc,1);r->triggered=1;
 return 0;
}

int a22x_send_gpio_rpc_step(const struct a22x_rpc_io *io,
 const void *frame, const struct a22x_tx_plan *p, unsigned int step,
 struct a22x_rpc_send_result *r)
{
 struct a22x_rpc_query q;
 static const char * const asked[3]={"GPIO_RF_PWREN_RST_PIN","GPIO_SIM1_HOT_PLUG","GPIO_SIM2_HOT_PLUG"};
 u32 pin,i;
 if(step>=3)return -EOPNOTSUPP;
 for(i=0;i<A22X_MD_GPIO_COUNT;i++)if(!strcmp(a22x_md_gpios[i].name,asked[step]))break;
 if(i==A22X_MD_GPIO_COUNT)return -EOPNOTSUPP;
 pin=a22x_md_gpios[i].pin;
 q=(struct a22x_rpc_query){i,pin,step?56:60,step?72:80,0x4002,0,pin};
 return a22x_send_board_rpc_batch(io,frame,p,step,step?80+(step-1)*72:0,&q,r);
}

int a22x_send_first_gpio_rpc(const struct a22x_rpc_io *io,
 const void *frame, const struct a22x_tx_plan *p, struct a22x_rpc_send_result *r)
{ return a22x_send_gpio_rpc_step(io,frame,p,0,r); }
