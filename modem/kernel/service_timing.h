/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_SERVICE_TIMING_H
#define A22X_SERVICE_TIMING_H
#include "rings.h"
/* Single serialized owner. No IO, clock, allocation, or packet generation.
 * Times are caller observations, never inferred hardware publication/fault times.
 * tx_caught_up_ns means only an observed MD TX-read cursor reached tx_after.
 * Payload integrity, guards, epoch binding and ownership remain caller duties. */
#ifdef __KERNEL__
#include <linux/types.h>
#include <linux/errno.h>
#include <linux/string.h>
typedef u32 st_u32;
typedef u64 st_u64;
typedef u8 st_u8;
#else
#include <stdint.h>
#include <stddef.h>
#include <errno.h>
#include <string.h>
typedef uint32_t st_u32;
typedef uint64_t st_u64;
typedef uint8_t st_u8;
#endif
#define ST_FS 0U
#define ST_Q1 1U
#define ST_QUEUES 2U
#define ST_MAX_RECORDS (1280U * 6U + 128U)
#define ST_NONE (~(st_u32)0)
#define ST_VALIDATED 1U
#define ST_RX_CONSUMED 2U
#define ST_PUBLISHED 4U
#define ST_TX_CAUGHT_UP 8U
#define ST_HEADER_BYTES 256U
#define ST_RECORD_BYTES 96U
struct st_record {
 st_u64 first_seen_ns, validation_begin_ns, publish_return_ns;
 st_u64 rx_consumed_ns, tx_caught_up_ns;
 st_u32 queue, ordinal, logical, fragment, rx_before;
 st_u32 first_rx_write, last_rx_write, packet_size, request_tag;
 st_u32 tx_before, tx_after, flags, observations;
};
struct st_queue {
 st_u32 rx_size, tx_size, max_packet, pending, outstanding;
 st_u32 tx_read, tx_read_known;
};
struct st_ledger {
 struct st_record *records;
 st_u32 capacity, count, started, finished;
 int diagnostic_error, primary_error;
 st_u64 start_ns, last_ns, end_ns, fault_observed_ns;
 st_u64 check_failure_ns;
 int check_failure_error;
 st_u32 check_failure;
 st_u64 ticks, last_tick_ns, max_gap_ns, max_gap_begin_ns, max_gap_end_ns;
 st_u64 q1_calls, q1_begin_ns, q1_max_ns, q1_total_ns;
 st_u32 q1_active, fault_observed;
 int q1_last_error;
 struct st_queue q[ST_QUEUES];
 /* First TX observer rejection only; scalar CPU state, no new MMIO. */
 st_u32 tx_reject_reason,tx_reject_queue,tx_reject_value,tx_reject_previous;
 st_u32 tx_reject_outstanding,tx_reject_before,tx_reject_after;
 st_u64 tx_reject_ns;
};
static inline int st_fail(struct st_ledger *s,int error)
{if(s&&!s->diagnostic_error)s->diagnostic_error=error;return error;}
static inline int st_time(struct st_ledger*s,st_u64 now)
{
 if(!s)return -EINVAL;
 if(s->diagnostic_error)return s->diagnostic_error;
 if(!s->started||s->finished)return -EALREADY;
 if(now<s->last_ns)return st_fail(s,-ERANGE);
 s->last_ns=now;return 0;
}
static inline st_u32 st_distance(st_u32 from,st_u32 to,st_u32 size)
{return to>=from?to-from:size-from+to;}
static inline int st_init(struct st_ledger*s,struct st_record*r,st_u32 capacity,
                         st_u64 start)
{
 if(!s)return -EINVAL;
 memset(s,0,sizeof(*s));
 if(!r||!capacity||capacity>ST_MAX_RECORDS)return st_fail(s,-EINVAL);
 memset(r,0,(size_t)capacity*sizeof(*r));
 s->records=r;s->capacity=capacity;s->started=1;s->start_ns=start;
 s->last_ns=start;s->last_tick_ns=start;
 s->q[ST_FS]=(struct st_queue){A22X_RING_RX(A22X_FS_RING),A22X_RING_TX(A22X_FS_RING),4096U,ST_NONE,ST_NONE,0,0};
 s->q[ST_Q1]=(struct st_queue){A22X_RING_RX(A22X_RPC_RING_NO),A22X_RING_TX(A22X_RPC_RING_NO),128U,ST_NONE,ST_NONE,0,0};
 return 0;
}
static inline int st_tick(struct st_ledger*s,st_u64 now)
{
 st_u64 gap;int ret=st_time(s,now);if(ret)return ret;
 if(s->ticks==~(st_u64)0)return st_fail(s,-EOVERFLOW);
 gap=now-s->last_tick_ns;
 if(gap>s->max_gap_ns){s->max_gap_ns=gap;s->max_gap_begin_ns=s->last_tick_ns;s->max_gap_end_ns=now;}
 s->last_tick_ns=now;s->ticks++;return 0;
}
static inline int st_q1_begin(struct st_ledger*s,st_u64 now)
{
 int ret=st_time(s,now);if(ret)return ret;
 if(s->q1_active)return st_fail(s,-EBUSY);
 s->q1_active=1;s->q1_begin_ns=now;return 0;
}
static inline int st_q1_end(struct st_ledger*s,st_u64 now,int result)
{
 st_u64 elapsed;int ret=st_time(s,now);if(ret)return ret;
 if(!s->q1_active)return st_fail(s,-EPROTO);
 elapsed=now-s->q1_begin_ns;
 if(s->q1_calls==~(st_u64)0||s->q1_total_ns>~(st_u64)0-elapsed)return st_fail(s,-EOVERFLOW);
 s->q1_active=0;s->q1_calls++;s->q1_total_ns+=elapsed;s->q1_last_error=result;
 if(elapsed>s->q1_max_ns)s->q1_max_ns=elapsed;
 return 0;
}
/* Intermediate MD TX-read observations may be4-byte aligned. AP publication
 * endpoints remain8-byte aligned in st_committed and the unchanged transport.
 * Call with an already acquired cursor, before packet processing, even RX empty.
 * Exactly one AP publication may be outstanding per queue in this profile. */
static inline int st_tx_reject(struct st_ledger*s,st_u64 now,st_u32 queue,
 st_u32 value,st_u32 reason,int error)
{
 if(!s->tx_reject_reason){
  s->tx_reject_reason=reason;s->tx_reject_queue=queue;
  s->tx_reject_value=value;s->tx_reject_ns=now;
  s->tx_reject_outstanding=ST_NONE;
  if(queue<ST_QUEUES){
   struct st_queue*q=&s->q[queue];
   s->tx_reject_previous=q->tx_read;s->tx_reject_outstanding=q->outstanding;
   if(q->outstanding<s->count){
    struct st_record*r=&s->records[q->outstanding];
    s->tx_reject_before=r->tx_before;s->tx_reject_after=r->tx_after;
   }
  }
 }
 return st_fail(s,error);
}
static inline int st_tx_read(struct st_ledger*s,st_u64 now,st_u32 queue,st_u32 value)
{
 struct st_queue*q;int ret=st_time(s,now);if(ret)return ret;
 if(queue>=ST_QUEUES)return st_tx_reject(s,now,queue,value,1,-EINVAL);
 q=&s->q[queue];
 if(value>=q->tx_size)return st_tx_reject(s,now,queue,value,2,-EPROTO);
 if(value&3U)return st_tx_reject(s,now,queue,value,3,-EPROTO);
 if(q->outstanding!=ST_NONE){
  struct st_record*r=&s->records[q->outstanding];
  st_u32 dist=st_distance(r->tx_before,value,q->tx_size);
  st_u32 goal=st_distance(r->tx_before,r->tx_after,q->tx_size);
  if(dist>goal)return st_tx_reject(s,now,queue,value,4,-EPROTO);
  if(q->tx_read_known&&dist<st_distance(r->tx_before,q->tx_read,q->tx_size))return st_tx_reject(s,now,queue,value,5,-EPROTO);
  if(value==r->tx_after){r->tx_caught_up_ns=now;r->flags|=ST_TX_CAUGHT_UP;q->outstanding=ST_NONE;}
 }else if(q->tx_read_known&&value!=q->tx_read)return st_tx_reject(s,now,queue,value,6,-EPROTO);
 q->tx_read=value;q->tx_read_known=1;return 0;
}
/* A packet remains pending until st_committed. Producer wr may advance while it
 * waits; first wr is retained. request_tag is diagnostic (e.g. header word2),
 * not a content-integrity hash. Existing packet comparison guards are mandatory.
 * logical/fragment identify caller work; an rx cursor can recur after ring wrap. */
static inline int st_rx_seen(struct st_ledger*s,st_u64 now,st_u32 queue,
 st_u32 logical,st_u32 fragment,st_u32 rd,st_u32 wr,st_u32 bytes,
 st_u32 request_tag,st_u32*out)
{
 struct st_queue*q;struct st_record*r;st_u32 extent;int ret=st_time(s,now);if(ret)return ret;
 if(!out||queue>=ST_QUEUES)return st_fail(s,-EINVAL);
 q=&s->q[queue];
 if(rd>=q->rx_size||wr>=q->rx_size||((rd|wr)&7U)||bytes<16U||bytes>q->max_packet)return st_fail(s,-EPROTO);
 extent=(bytes+23U)&~7U;
 if(st_distance(rd,wr,q->rx_size)<extent)return st_fail(s,-EPROTO);
 if(q->pending!=ST_NONE){
  r=&s->records[q->pending];
  if(r->logical!=logical||r->fragment!=fragment||r->rx_before!=rd||r->packet_size!=bytes||r->request_tag!=request_tag)return st_fail(s,-ESTALE);
  if(r->observations==~(st_u32)0)return st_fail(s,-EOVERFLOW);
  r->last_rx_write=wr;r->observations++;*out=q->pending;return 0;
 }
 if(s->count==s->capacity)return st_fail(s,-ENOSPC);
 r=&s->records[s->count];r->queue=queue;r->ordinal=s->count;
 r->logical=logical;r->fragment=fragment;r->rx_before=rd;
 r->first_rx_write=r->last_rx_write=wr;r->packet_size=bytes;r->request_tag=request_tag;
 r->first_seen_ns=now;r->observations=1;
 q->pending=s->count;*out=s->count++;return 0;
}
static inline int st_validation_begin(struct st_ledger*s,st_u64 now,st_u32 id)
{
 struct st_record*r;int ret=st_time(s,now);if(ret)return ret;
 if(id>=s->count)return st_fail(s,-EINVAL);
 r=&s->records[id];
 if(s->q[r->queue].pending!=id||(r->flags&ST_RX_CONSUMED))return st_fail(s,-EPROTO);
 /* A deferred try can be retried; retain the first validation observation. */
 if(!(r->flags&ST_VALIDATED)){r->validation_begin_ns=now;r->flags|=ST_VALIDATED;}
 return 0;
}
/* Invoke only AFTER the existing send/consume helper returns fully verified.
 * published=0 covers partial RX fragments and deferred q1 inbox deliveries.
 * A failed helper may have partial writes: leave this record incomplete and
 * preserve the helper's own transport receipt. No retry is authorized here. */
static inline int st_committed(struct st_ledger*s,st_u64 now,st_u32 id,
 st_u32 rx_after,st_u32 tx_before,st_u32 tx_after,st_u32 published)
{
 struct st_record*r;struct st_queue*q;st_u32 expected;int ret=st_time(s,now);if(ret)return ret;
 if(id>=s->count||published>1U)return st_fail(s,-EINVAL);
 r=&s->records[id];q=&s->q[r->queue];expected=(r->rx_before+((r->packet_size+23U)&~7U))%q->rx_size;
 if(q->pending!=id||!(r->flags&ST_VALIDATED)||(r->flags&ST_RX_CONSUMED)||rx_after!=expected||
    tx_before>=q->tx_size||tx_after>=q->tx_size||((tx_before|tx_after)&7U)||
    (published?(tx_before==tx_after):(tx_before!=tx_after))||
    q->outstanding!=ST_NONE||!q->tx_read_known||q->tx_read!=tx_before)return st_fail(s,-EPROTO);
 r->tx_before=tx_before;r->tx_after=tx_after;r->rx_consumed_ns=now;r->flags|=ST_RX_CONSUMED;
 if(published){r->publish_return_ns=now;r->flags|=ST_PUBLISHED;q->outstanding=id;}
 q->pending=ST_NONE;return 0;
}
/* fault_check can fail for IRQ state-query or ownership guards. Record its
 * returned error independently; this never asserts an RF fault observation. */
static inline int st_note_check_failure(struct st_ledger*s,st_u64 now,int error)
{
 if(!s)return -EINVAL;
 if(!s->started||s->finished)return -EALREADY;
 if(error>=0)return st_fail(s,-EINVAL);
 if(now<s->last_ns)return st_fail(s,-ERANGE);
 s->last_ns=now;
 if(!s->check_failure){s->check_failure=1;s->check_failure_ns=now;s->check_failure_error=error;}
 return s->diagnostic_error;
}
/* A distinct immediate fault observation, before later terminal capture work.
 * Can preserve the first real fault even after a diagnostic failure. */
static inline int st_note_fault(struct st_ledger*s,st_u64 now)
{
 if(!s)return -EINVAL;
 if(!s->started||s->finished)return -EALREADY;
 if(now<s->last_ns)return st_fail(s,-ERANGE);
 s->last_ns=now;
 if(!s->fault_observed){s->fault_observed=1;s->fault_observed_ns=now;}
 return s->diagnostic_error;
}
/* End remains recordable after diagnostic failure. primary_error is the actual
 * service/transport result; pass fault_observed=1 only at an observed fault,
 * not simply because primary_error!=0. Incomplete records remain incomplete. */
static inline int st_finish(struct st_ledger*s,st_u64 now,int primary_error,st_u32 fault_observed)
{
 if(!s)return -EINVAL;
 if(!s->started||s->finished)return -EALREADY;
 s->primary_error=primary_error;
 if(now<s->last_ns){st_fail(s,-ERANGE);s->end_ns=s->last_ns;}
 else{s->last_ns=now;s->end_ns=now;}
 if(fault_observed>1U)st_fail(s,-EINVAL);
 else if(fault_observed&&now==s->end_ns&&!s->fault_observed){s->fault_observed=1;s->fault_observed_ns=now;}
 s->finished=1;return s->diagnostic_error;
}
static inline void st_put32(st_u8*p,st_u32 v)
{p[0]=(st_u8)v;p[1]=(st_u8)(v>>8);p[2]=(st_u8)(v>>16);p[3]=(st_u8)(v>>24);}
static inline void st_put64(st_u8*p,st_u64 v)
{st_put32(p,(st_u32)v);st_put32(p+4,(st_u32)(v>>32));}
/* Encode after finish; no C padding, pointers or unused record bytes exported. */
static inline int st_encode(const struct st_ledger*s,st_u8*out,size_t length)
{
 st_u32 i;size_t need;
 if(!s||!out||!s->started||!s->finished||s->count>s->capacity||s->capacity>ST_MAX_RECORDS)return -EINVAL;
 need=ST_HEADER_BYTES+(size_t)s->count*ST_RECORD_BYTES;if(length<need)return -ENOSPC;
 memset(out,0,need);memcpy(out,"A22XST03",8);
 st_put32(out+8,(st_u32)need);st_put32(out+12,ST_RECORD_BYTES);st_put32(out+16,s->count);st_put32(out+20,s->capacity);
 st_put32(out+24,(st_u32)s->diagnostic_error);st_put32(out+28,(st_u32)s->primary_error);
 st_put64(out+32,s->start_ns);st_put64(out+40,s->end_ns);st_put64(out+48,s->fault_observed_ns);
 st_put64(out+56,s->ticks);st_put64(out+64,s->max_gap_ns);st_put64(out+72,s->max_gap_begin_ns);st_put64(out+80,s->max_gap_end_ns);
 st_put64(out+88,s->q1_calls);st_put64(out+96,s->q1_max_ns);st_put64(out+104,s->q1_total_ns);
 st_put32(out+124,s->tx_reject_reason);
 st_put32(out+224,s->tx_reject_queue);st_put32(out+228,s->tx_reject_value);
 st_put32(out+232,s->tx_reject_previous);st_put32(out+236,s->tx_reject_outstanding);
 st_put32(out+240,s->tx_reject_before);st_put32(out+244,s->tx_reject_after);st_put64(out+248,s->tx_reject_ns);
 st_put32(out+112,s->q1_active);st_put32(out+116,(st_u32)s->q1_last_error);st_put32(out+120,s->fault_observed);
 st_put64(out+128,s->last_tick_ns);st_put64(out+136,s->q1_begin_ns);
 st_put64(out+144,s->check_failure_ns);st_put32(out+152,(st_u32)s->check_failure_error);st_put32(out+156,s->check_failure);
 for(i=0;i<ST_QUEUES;i++){
  const struct st_queue*q=&s->q[i];st_u8*p=out+160+i*32;
  st_put32(p,q->rx_size);st_put32(p+4,q->tx_size);st_put32(p+8,q->pending);st_put32(p+12,q->outstanding);
  st_put32(p+16,q->tx_read);st_put32(p+20,q->tx_read_known);st_put32(p+24,q->max_packet);
 }
 for(i=0;i<s->count;i++){
  const struct st_record*r=&s->records[i];st_u8*p=out+ST_HEADER_BYTES+(size_t)i*ST_RECORD_BYTES;
  st_put64(p,r->first_seen_ns);st_put64(p+8,r->validation_begin_ns);st_put64(p+16,r->publish_return_ns);st_put64(p+24,r->rx_consumed_ns);st_put64(p+32,r->tx_caught_up_ns);
  st_put32(p+40,r->queue);st_put32(p+44,r->ordinal);st_put32(p+48,r->logical);st_put32(p+52,r->fragment);st_put32(p+56,r->rx_before);
  st_put32(p+60,r->first_rx_write);st_put32(p+64,r->last_rx_write);st_put32(p+68,r->packet_size);st_put32(p+72,r->request_tag);
  st_put32(p+76,r->tx_before);st_put32(p+80,r->tx_after);st_put32(p+84,r->flags);st_put32(p+88,r->observations);
 }
 return 0;
}
#endif
