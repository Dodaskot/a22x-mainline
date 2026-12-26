#include "ready_ccif_policy.h"
/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_Q1_MODEL_H
#define A22X_Q1_MODEL_H
/* Post-HS2 queue1: board EINT service and bounded deferred user-port inbox.
 * An inbox delivery is NOT a successful DIRC/SIPC operation or SIM readiness.
 * IPC0 can issue one GET_MODEM_CAPABILITY after actual PHONE_PWR_UP. */
#include "rpc_send.h"
#include "gpio_map.h"
#include "q1_start.h"
#include "rings.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif
#define Q1_MAX 128U
#define Q1_AGPS_CAPACITY 8U
#define Q1_DEFER_AGPS_REBOOT 5U
#define Q1_RECORD 256U
#define Q1_WIRE (64U+Q1_MAX*Q1_RECORD)
#define Q1_RX A22X_RING_RX(A22X_RPC_RING_NO)
#define Q1_TX A22X_RING_TX(A22X_RPC_RING_NO)
/* d18 (2026-12-14): which SIM carries the internet session. lane 0: SIM1 (ports 194/193, CID 1, DPMAIF interface 0,
 * as before); lane 1: SIM2 (ports 196/195, CID 5, the interface the modem names with LHIF mapping 0x400d).
 * Order and frames follow the stock Android dual-SIM data record (0816 GET/SET on the new SIM's port, close the old
 * session, define/activate on the new port). */
static u32 pdn_lane,pdn_cid=1,pdn_netif;
static u32 d18_map_netif=0xff,d18_map_n;static u64 d18_map_ns;
static u32 d18_map3_netif=0xff,d18_map3_n;static u64 d18_map3_ns;	/* n083: the latest IMS (queue 3) interface */
/* The latest one which is not SIM1's, always 2. The sessions of both SIMs can open at the same time: with the one of SIM1
 * named between the activation and the configuration of SIM2's session, SIM2 got no interface at all. */
#define Q1_IMS1_NETIF 2U
static u32 d18_map3_second=0xff;
static u32 d18_rx_get=0xffff,d18_rx_get_n,d18_rx_verdict=0xffff,d18_rx_verdict_n,d18_st[8],d18_st_n;
static u32 q1_u32(const u8*p){return (u32)p[0]|(u32)p[1]<<8|(u32)p[2]<<16|(u32)p[3]<<24;}
static void q1_put(u8*p,u32 v){p[0]=v;p[1]=v>>8;p[2]=v>>16;p[3]=v>>24;}
/* Return kind:1=EINT reply,2=deferred DIRC,3=deferred PHONE_PWR_UP,4=DT-qualified GPIO number reply.
 * values are validated DT-derived attributes, never guessed from traces. */
static int q1_model(const u8*p,u32 n,const u32 values[7],u32 sequence,u8*out)
{
 static const u8 dirc[16]={1,0,0,0,17,0,0,0,4,0,0,0,0,1,0,0};
 static const u8 power[7]={7,0,255,255,1,1,3};
 static const char name[]="MD1_SIM1_HOT_PLUG_EINT";
 u8 result[40]={0};u32 ch,len,aligned,type;
 if(!p||!values||!out)return -EINVAL;
 if(n<16||n>128||q1_u32(p)||q1_u32(p+4)!=n||q1_u32(p+12))return -EPROTO;
 ch=q1_u32(p+8);if(ch&0x80000000U)return -EOPNOTSUPP;ch&=65535;
 /* The stock ttyC2 owner's modem-reboot indication has no body
  * following the LE32 interface and two LE16 opcode/length fields.
  * An asserted sequence would require separate per-port sequence tracking.
  */
 if (ch == 38) {
  if (n != 24 || q1_u32(p + 16) != 13 || q1_u32(p + 20) != 1200)
   return -EOPNOTSUPP;
  return Q1_DEFER_AGPS_REBOOT;
 }
 if(ch==200){if(n!=32||memcmp(p+16,dirc,16))return -EOPNOTSUPP;return 2;}
 if(ch==193||ch==195){if(n!=23||memcmp(p+16,power,7))return -EOPNOTSUPP;return 3;}
 if(ch==32&&n>=48&&q1_u32(p+16)==0x4002){
  u32 i,j,size;len=q1_u32(p+24);if(sequence>32767||q1_u32(p+20)!=2||!len||len>64)return -EOPNOTSUPP;
  aligned=(len+3)&~3U;
  if(n!=36+aligned||q1_u32(p+28+aligned)!=4||q1_u32(p+32+aligned)!=len)return -EPROTO;
  for(i=0;i<A22X_MD_GPIO_COUNT;i++){
   size=(u32)strlen(a22x_md_gpios[i].name)+1;
   if(len<size||memcmp(p+28,a22x_md_gpios[i].name,size))continue;
   for(j=size;j<len;j++)if(p[28+j])return -EOPNOTSUPP;
   break;
  }
  if(i==A22X_MD_GPIO_COUNT)return -EOPNOTSUPP;
  q1_put(result+4,40);q1_put(result+8,33|(sequence<<16));q1_put(result+16,0xffff4002);q1_put(result+20,2);
  q1_put(result+24,4);q1_put(result+28,a22x_md_gpios[i].pin);q1_put(result+32,4);q1_put(result+36,a22x_md_gpios[i].pin);memcpy(out,result,40);return 4;
 }
 /* IPC_RPC_CCCI_LHIF_MAPPING: the modem tells which uplink queue a network interface uses (2 normal, 3 IMS). Stock
  * port_rpc.c stores it and answers two zero words; the data path here sends everything on queue 0 anyway. */
 if(ch==32&&n==36&&q1_u32(p+16)==0x400d){
  if(sequence>32767||q1_u32(p+20)!=1||q1_u32(p+24)!=8||q1_u32(p+28)>20||(q1_u32(p+32)!=2&&q1_u32(p+32)!=3))return -EOPNOTSUPP;
  /* d18: remember the interface the modem names for a normal (queue 2) session; the SIM2 internet session uses it. */
  if(q1_u32(p+32)==2){WRITE_ONCE(d18_map_netif,q1_u32(p+28));WRITE_ONCE(d18_map_ns,ktime_get_ns());d18_map_n++;}
  else{if(q1_u32(p+28)!=Q1_IMS1_NETIF)WRITE_ONCE(d18_map3_second,q1_u32(p+28));WRITE_ONCE(d18_map3_netif,q1_u32(p+28));WRITE_ONCE(d18_map3_ns,ktime_get_ns());d18_map3_n++;}
  q1_put(result+4,40);q1_put(result+8,33|(sequence<<16));q1_put(result+16,0xffff400d);q1_put(result+20,2);
  q1_put(result+24,4);q1_put(result+28,0);q1_put(result+32,4);q1_put(result+36,0);memcpy(out,result,40);return 4;
 }
 if(ch!=32||n<48||q1_u32(p+16)!=0x4005||q1_u32(p+20)!=3)return -EOPNOTSUPP;
 len=q1_u32(p+24);if(len<sizeof(name)||len>56)return -EOPNOTSUPP;
 aligned=(len+3)&~3U;
 if(n!=44+aligned||q1_u32(p+28+aligned)!=4||q1_u32(p+32+aligned)!=len||q1_u32(p+36+aligned)!=4)return -EPROTO;
 if(memcmp(p+28,name,sizeof(name)))return -EOPNOTSUPP;
 type=q1_u32(p+40+aligned);if(type>=7||sequence>32767)return -EOPNOTSUPP;
 if(values[type]>0x7fffffffU)return -ERANGE;
 q1_put(result+4,40);q1_put(result+8,33|(sequence<<16));q1_put(result+16,0xffff4005);q1_put(result+20,2);
 q1_put(result+24,4);q1_put(result+28,0);q1_put(result+32,4);q1_put(result+36,values[type]);memcpy(out,result,40);return 1;
}
#include "sipc_cap.h"
struct q1_state {u32 rx,tx,sequence,count,blocked; struct q1_cap_state cap; u8 wire[Q1_WIRE];};
static void q1_init(struct q1_state*s){memset(s,0,sizeof(*s));s->rx=a22x_hs2_q1_rx;s->tx=a22x_hs2_q1_tx;s->sequence=a22x_q1_sequence;memcpy(s->wire,"A22XQ102",8);q1_put(s->wire+8,Q1_WIRE);q1_put(s->wire+60,(1U<<A22X_MD_GPIO_COUNT)-1);}
/* This bounded capture owns the received bytes until module teardown.
 * The per-port limit leaves room in the shared inbox for unrelated Q1 traffic.
 */
static int q1_agps_inbox_full(const struct q1_state *s)
{
 unsigned int used = 0;
 for (unsigned int i = 0; i < s->count; i++) {
  const u8 *record = s->wire + 64 + i * Q1_RECORD;
  if (q1_u32(record + 24) == Q1_DEFER_AGPS_REBOOT)
   used++;
 }
 return used >= Q1_AGPS_CAPACITY;
}

static void q1_stage_record(u8 *record, const struct q1_state *s, const u8 *packet,
                            u32 packet_size, u32 kind, u32 rxend, u32 txend, u32 txsize)
{
 memset(record, 0, Q1_RECORD);
 q1_put(record, s->rx);
 q1_put(record + 4, rxend);
 q1_put(record + 8, s->tx);
 q1_put(record + 12, txend);
 q1_put(record + 16, packet_size);
 q1_put(record + 20, txsize);
 q1_put(record + 24, kind);
 q1_put(record + 32, s->sequence);
 /* IPC1 capability receipt retains its owner/selector, never the vector. */
 memcpy(record + 64, packet, kind == Q1_IPC1_CAP_RSP ? 24 : packet_size);
}

/* CPU-only prepare, then compare-before-publish through supplied queue1 IO.
 * Caller snapshots/decodes the RX frame; full frame is reread immediately
 * before any write. TX must be drained; no wrap needed in bounded 128 records.
 * Extra q0/q2/q4/q6 pending/BUSY bits are preserved, never acknowledged. */
static void q1_ring(const struct a22x_rpc_io*io,int out,u32 base,u32 cap,u32 at,u8*d,u32 n)
{
 u32 first=cap-at;
 if(first>n)first=n;
 if(out)io->copy_to(io->ctx,base+at,d,first);else io->copy_from(io->ctx,base+at,d,first);
 if(n==first)return;
 if(out)io->copy_to(io->ctx,base,d+first,n-first);else io->copy_from(io->ctx,base,d+first,n-first);
}
static int q1_commit(const struct a22x_rpc_io*io,struct q1_state*s,const u8*frame,u32 extent,const u32 values[7])
{
 u8 reply[40],txframe[56]={0},check[160],*record;u32 n,kind,busy,rxend,txend,txsize=0,txextent=0,apps_floor=0;int ret;
 if(!io||!s||!frame||!values||!io->read||!io->write||!io->copy_from||!io->copy_to||!io->order||!io->fault)return -EINVAL;
 if(s->blocked)return -EALREADY;
 if(s->count>=Q1_MAX)return -ENOSPC;
 if(extent<32||extent>144||extent%8||q1_u32(frame)!=0xaabbaabb)return -EPROTO;
 n=q1_u32(frame+4);if(n<16||n>128||extent!=((n+23)&~7U)||q1_u32(frame+extent-8)!=0xccddeeff||q1_u32(frame+extent-4)!=0xccddeeff)return -EPROTO;
 if ((q1_u32(frame + 16) & 0xffff) == 193 || (q1_u32(frame + 16) & 0xffff) == 195)
  ret = q1_cap_plan(&s->cap, frame + 8, n, reply);
 else
  ret = q1_model(frame + 8, n, values, s->sequence, reply);
 if (ret < 0) return ret;
 kind = ret;
 if (kind == Q1_APPS_GET) txsize=Q1_APPS_REQUEST_SIZE;
 else if (kind == Q1_CAP_GET || kind == Q1_IPC1_CAP_GET) txsize=Q1_CAP_REQUEST_SIZE;
 else if (kind==1 || kind==4) txsize=40;
 if (txsize) txextent=(txsize+23)&~7U;
 if (kind == Q1_DEFER_AGPS_REBOOT && q1_agps_inbox_full(s))
  return -ENOSPC;
 if(s->rx&7||s->tx&7||s->rx>=Q1_RX||s->tx>=Q1_TX)return -ERANGE;
 rxend=(s->rx+extent)%Q1_RX;txend=(s->tx+txextent)%Q1_TX;
 ret=io->fault(io->ctx);if(ret)return ret;
 if(io->read(io->ctx,A22X_RPC_RING,0)!=0xee0000ee||io->read(io->ctx,A22X_RPC_RING,4)!=0xee0000ee||io->read(io->ctx,A22X_RPC_RING,A22X_RING_TAIL_AT(A22X_RPC_RING_NO))!=0xff0000ff||io->read(io->ctx,A22X_RPC_RING,A22X_RING_TAIL_AT(A22X_RPC_RING_NO)+4)!=0xff0000ff||io->read(io->ctx,A22X_RPC_RING,16)!=Q1_RX||io->read(io->ctx,A22X_RPC_RING,28)!=Q1_TX)return -EPROTO;
 if(io->read(io->ctx,A22X_RPC_RING,8)!=s->rx||io->read(io->ctx,A22X_RPC_RING,24)!=s->tx||io->read(io->ctx,A22X_RPC_RING,20)!=s->tx)return -EAGAIN;
 {u32 wr=io->read(io->ctx,A22X_RPC_RING,12);if(wr>=Q1_RX||(wr&7)||(wr+Q1_RX-s->rx)%Q1_RX<extent)return -EPROTO;}
 busy=io->read(io->ctx,A22X_RPC_CCIF,4);if(busy&~A22X_READY_CCIF_MASK()||io->read(io->ctx,A22X_RPC_CCIF,16)&~A22X_READY_CCIF_MASK())return -EPROTO;
 q1_ring(io,0,32,Q1_RX,s->rx,check,extent);if(memcmp(check,frame,extent))return -ESTALE;
 record = s->wire + 64 + s->count * Q1_RECORD;
 if (kind != Q1_DEFER_AGPS_REBOOT)
  q1_stage_record(record, s, frame + 8, n, kind, rxend, txend, txsize);
 if (txsize) {
  q1_put(txframe,0xaabbaabb); q1_put(txframe+4,txsize);
  memcpy(txframe+8,reply,txsize);
  q1_put(txframe+txextent-8,0xccddeeff); q1_put(txframe+txextent-4,0xccddeeff);
  memcpy(record+192,reply,txsize);
  q1_ring(io,1,32+Q1_RX,Q1_TX,s->tx,txframe,txextent);
  io->order(io->ctx); q1_ring(io,0,32+Q1_RX,Q1_TX,s->tx,check,txextent);
  if(memcmp(check,txframe,txextent))return -EIO;
 }
 io->order(io->ctx);q1_ring(io,0,32,Q1_RX,s->rx,check,extent);if(memcmp(check,frame,extent))return -ESTALE;
 if(io->read(io->ctx,A22X_RPC_RING,8)!=s->rx||io->read(io->ctx,A22X_RPC_RING,24)!=s->tx||io->read(io->ctx,A22X_RPC_RING,20)!=s->tx)return -ESTALE;
 ret=io->fault(io->ctx);if(ret)return ret;
 /* Delay the new RX-only record until both frame reads and fault checks
  * succeed. Do not release RX ownership before the full original packet is
  * in the read-only ready-q1 inbox. Neither queue TX nor its sequence moves.
  */
 if (kind == Q1_DEFER_AGPS_REBOOT)
  q1_stage_record(record, s, frame + 8, n, kind, rxend, txend, txsize);
 /* Evidence is in the fixed inbox before transport ownership is released. */
 q1_put(record+28,1);io->order(io->ctx);
 io->write(io->ctx,A22X_RPC_CCIF,20,2);io->order(io->ctx);
 io->write(io->ctx,A22X_RPC_RING,8,rxend);io->order(io->ctx);
 if(io->read(io->ctx,A22X_RPC_RING,8)!=rxend)return -EIO;
 if (kind == Q1_APPS_GET) {
  apps_floor=io->read(io->ctx,A22X_RPC_RING,12);
  if ((apps_floor&7) || apps_floor>=Q1_RX || apps_floor<rxend) return -ESTALE;
 }
 if(txsize){io->write(io->ctx,A22X_RPC_RING,24,txend);io->order(io->ctx);if(io->read(io->ctx,A22X_RPC_RING,24)!=txend)return -EIO;
  busy=io->read(io->ctx,A22X_RPC_CCIF,4);if(busy&~A22X_READY_CCIF_MASK())return -EPROTO;
  if(!(busy&2)){io->write(io->ctx,A22X_RPC_CCIF,4,2);io->write(io->ctx,A22X_RPC_CCIF,12,1);q1_put(record+36,1);}else q1_put(record+36,2);
  if (kind==1 || kind==4) s->sequence++;
 }
 q1_cap_committed(&s->cap, kind, frame+8);
 if (kind == Q1_APPS_GET) s->cap.apps_floor=apps_floor;
 q1_put(record+28,2);s->rx=rxend;s->tx=txend;s->count++;q1_put(s->wire+12,s->count);q1_put(s->wire+16,s->rx);q1_put(s->wire+20,s->tx);q1_put(s->wire+24,s->sequence);return 0;
}
#endif
