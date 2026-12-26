// SPDX-License-Identifier: GPL-2.0-only
#include "rpc_tx.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif
static u32 get32(const u8 *p)
{ return (u32)p[0] | (u32)p[1]<<8 | (u32)p[2]<<16 | (u32)p[3]<<24; }
static void put32(u8 *p, u32 v)
{ p[0]=v; p[1]=v>>8; p[2]=v>>16; p[3]=v>>24; }
/* Ordered allowlist: only the three packets actually captured on this board.
 * GPIO values are supplied only after the corresponding live DT guard. */
int a22x_gpio_rpc_reply_step(const void *request, size_t n, u32 gpio,
 unsigned int step, void *out, size_t cap)
{
 static const u8 names[3][24] = {"GPIO_RF_PWREN_RST_PIN", "GPIO_SIM1_HOT_PLUG", "GPIO_SIM2_HOT_PLUG"};
 static const u32 lengths[3] = {24,19,19}, pins[3] = {171,77,78};
 const u8 *p=request;
 u8 *d=out;
 u32 aligned, size, channel;
 if (!request || !out) return -EINVAL;
 if (step>=3) return -EOPNOTSUPP;
 aligned=(lengths[step]+3)&~3U; size=36+aligned;
 channel=step?(0x80000020|((step-1)<<16)):32;
 if (n!=size) return -EMSGSIZE;
 if (cap<40) return -ENOSPC;
 if (gpio!=pins[step]) return -ERANGE;
 /* Argument padding is not payload: captured SIM1 pad byte is 0x49. */
 if (get32(p)!=0 || get32(p+4)!=size || get32(p+8)!=channel || get32(p+12)!=0 ||
     get32(p+16)!=0x4002 || get32(p+20)!=2 || get32(p+24)!=lengths[step] ||
     memcmp(p+28,names[step],lengths[step]) || get32(p+28+aligned)!=4 ||
     get32(p+32+aligned)!=lengths[step]) return -EOPNOTSUPP;
 memset(d,0,40);
 put32(d+4,40); put32(d+8,0x80000021 | (step<<16));
 put32(d+16,0xffff4002); put32(d+20,2);
 put32(d+24,4); put32(d+28,gpio); put32(d+32,4); put32(d+36,gpio);
 return 0;
}
int a22x_gpio_rpc_reply(const void *request, size_t n, u32 gpio, void *out, size_t cap)
{ return a22x_gpio_rpc_reply_step(request,n,gpio,0,out,cap); }
int a22x_ring_tx_stage(const void *snapshot, size_t n, u32 rx, u32 tx,
 const void *packet, size_t len, void *frame, size_t cap, struct a22x_tx_plan *plan)
{
 const u8 *s=snapshot;
 u8 *dst=frame;
 struct a22x_tx_plan r;
 u32 read,write,used,free;
 size_t total;
 if (!snapshot || !packet || !frame || !plan) return -EINVAL;
 if (rx>1024*1024U || tx<32 || tx>1024*1024U || ((rx|tx)&7)) return -EINVAL;
 total=40+(size_t)rx+tx;
 if (n<total || len<16 || len>A22X_TX_MAX_PACKET) return -EMSGSIZE;
 if (get32(s)!=0xee0000ee || get32(s+4)!=0xee0000ee ||
     get32(s+total-8)!=0xff0000ff || get32(s+total-4)!=0xff0000ff ||
     get32(s+16)!=rx || get32(s+28)!=tx) return -EPROTO;
 read=get32(s+20); write=get32(s+24);
 if (read>=tx || write>=tx || ((read|write)&7)) return -EPROTO;
 r.frame_size=((u32)len+23)&~7U;
 if (cap<r.frame_size) return -ENOSPC;
 used=write>=read ? write-read : tx-read+write;
 free=tx-used-1;
 /* Actual vendor writeable requires extent < free, not <=. */
 if (r.frame_size>=free) return -EAGAIN;
 r.next_write=(write+r.frame_size)%tx;
 r.tx_data_offset=32+rx; r.write_offset=write;
 r.first_size=tx-write;
 if (r.first_size>r.frame_size) r.first_size=r.frame_size;
 r.second_size=r.frame_size-r.first_size;
 memset(dst,0,r.frame_size);
 put32(dst,0xaabbaabb); put32(dst+4,len);
 memcpy(dst+8,packet,len);
 put32(dst+r.frame_size-8,0xccddeeff); put32(dst+r.frame_size-4,0xccddeeff);
 *plan=r;
 return 0;
}
