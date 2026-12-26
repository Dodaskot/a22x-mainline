/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CLEARQ_WIRE_H
#define A22X_CLEARQ_WIRE_H
#include "ee_capture.h"
#include "ee_guard_diag.h"
#include "exp_reset_api.h"
#include "clearq.h"
#define CW_SIZE EC_SIZE
#define RW_HEADER 4096U
#define RW_SIZE (RW_HEADER+3U*ER_BYTES)
static void rw_pack(u8 *out,const struct a22x_exp_reset_result *r)
{
 unsigned int i;
 memset(out,0,RW_SIZE);memcpy(out,"A22XER01",8);
 ec_put32(out+8,1);ec_put32(out+12,RW_SIZE);ec_put32(out+16,RW_HEADER);
 ec_put32(out+20,1);ec_put32(out+24,r->schema);ec_put32(out+28,r->finished);
 ec_put32(out+32,(u32)r->error);ec_put32(out+36,r->attempted);ec_put32(out+40,r->generation);
 ec_put32(out+44,r->resource_valid);ec_put32(out+48,r->geometry_checked);
 ec_put32(out+52,r->pre_read_complete);ec_put32(out+56,r->pre_equal);
 ec_put32(out+60,r->entries);ec_put32(out+64,r->write_attempts);ec_put32(out+68,r->readbacks);
 ec_put32(out+72,r->post_attempted);ec_put32(out+76,r->post_copies);
 ec_put32(out+80,r->double_equal);ec_put32(out+84,r->all_cursors_zero);ec_put32(out+88,r->payload_unchanged);
 ec_put64(out+96,r->begin_ns);ec_put64(out+104,r->end_ns);
 ec_put32(out+112,a22x_mem.exp_rings_ap);ec_put32(out+116,a22x_mem.exp_rings_md);
 ec_put32(out+120,ER_BYTES);ec_put32(out+124,16);
 for(i=0;i<r->entries&&i<ER_WORDS;i++){
  const struct a22x_exp_reset_event *e=&r->events[i];u8 *p=out+128+48*i;
  ec_put32(p,e->offset);ec_put32(p+4,e->before);ec_put32(p+8,e->after);
  ec_put32(p+12,e->attempted);ec_put32(p+16,(u32)e->error);
  ec_put64(p+24,e->begin_ns);ec_put64(p+32,e->end_ns);
  ec_put32(p+40,i<r->readbacks);
 }
 memcpy(out+RW_HEADER,r->before,ER_BYTES);
 memcpy(out+RW_HEADER+ER_BYTES,r->after[0],ER_BYTES);
 memcpy(out+RW_HEADER+2*ER_BYTES,r->after[1],ER_BYTES);
}
static void cw_pack(u8 *out,const struct cq_state *s,const struct ec_sample samples[2],
 const struct ec_event events[3],u32 count,const struct eg_diag *d,
 u32 calls,u32 pattern,u32 failure_capture,int result,u64 finalized,u64 init_epoch,
 u64 reset_begin,u64 reset_end,u32 ready_count,int ready_error,u64 fault_end,
 u32 pinned,u32 hif,u32 mdgen,u32 init_calls,u32 init_events,u32 init_pattern)
{
 unsigned int i,j;const struct eg_irq_row *sets[]={d->initial,d->repeat};
 memset(out,0,EC_HEADER);memcpy(out,"A22XCQ01",8);
 ec_put32(out+8,1);ec_put32(out+12,CW_SIZE);ec_put32(out+16,EC_HEADER);
 ec_put32(out+24,(u32)result);ec_put32(out+28,3);
 ec_put32(out+32,s->attempted);ec_put32(out+36,s->phase);ec_put32(out+40,(u32)s->error);
 ec_put32(out+44,s->reset_attempts);ec_put32(out+48,s->reset_verified);
 ec_put32(out+52,s->busy_attempts);ec_put32(out+56,s->trigger_attempts);ec_put32(out+60,s->ack_attempts);
 ec_put32(out+64,s->capture_attempts[0]);ec_put32(out+68,s->capture_attempts[1]);
 ec_put32(out+72,s->polls);ec_put32(out+76,s->allq_seen);
 ec_put32(out+80,s->initial_pending);ec_put32(out+84,s->last_pending);
 ec_put32(out+88,s->initial_busy);ec_put32(out+92,s->last_busy);
 ec_put32(out+96,count);ec_put32(out+100,calls);ec_put32(out+104,pattern);ec_put32(out+108,failure_capture);
 ec_put64(out+112,finalized);ec_put64(out+120,init_epoch);
 ec_put64(out+128,s->start_ns);ec_put64(out+136,s->end_ns);
 ec_put64(out+144,s->poll_start_ns);ec_put64(out+152,s->allq_observed_ns);
 ec_put32(out+160,ready_count);ec_put32(out+164,(u32)ready_error);
 ec_put64(out+168,reset_begin);ec_put64(out+176,reset_end);ec_put64(out+184,fault_end);
 for(i=0;i<4;i++){
  struct ec_window w=ec_win(i);
  u8 *p=out+192+16*i;ec_put32(p,w.ap);ec_put32(p+4,w.md);
  ec_put32(p+8,w.size);ec_put32(p+12,w.offset);
 }
 ec_pack_sample(out+256,&samples[0]);ec_pack_sample(out+384,&samples[1]);
 for(i=0;i<count&&i<3;i++){
  const struct ec_event *e=&events[i];u8 *p=out+512+48*i;
  ec_put32(p,e->offset);ec_put32(p+4,e->value);ec_put32(p+8,e->write_attempted);ec_put32(p+12,(u32)e->error);
  ec_put32(p+16,e->pending_before);ec_put32(p+20,e->busy_before);
  ec_put32(p+24,e->pending_after);ec_put32(p+28,e->busy_after);
  ec_put64(p+32,e->begin);ec_put64(p+40,e->end);
 }
 ec_put32(out+656,s->reset.attempted);ec_put32(out+660,s->reset.generation);
 ec_put32(out+664,s->reset.write_attempts);ec_put32(out+668,s->reset.readbacks);
 ec_put32(out+672,s->reset.post_copies);ec_put32(out+676,s->reset.verified);
 ec_put32(out+680,d->step);ec_put32(out+684,d->error_step);ec_put32(out+688,(u32)d->error);
 ec_put32(out+692,d->device_attempts);ec_put32(out+696,(u32)d->device_error);ec_put32(out+700,d->device_error_guard_call);
 ec_put32(out+704,d->irq_initial_calls);ec_put32(out+708,d->irq_repeat_calls);
 ec_put32(out+712,d->irq_error?d->irq_failed_index:~0U);ec_put32(out+716,(u32)d->irq_error);
 for(i=0;i<2;i++)for(j=0;j<3;j++){
  const struct eg_irq_row *r=&sets[i][j];u8 *p=out+720+96*i+32*j;unsigned int k;
  ec_put32(p,r->irq);ec_put32(p+4,r->valid);ec_put32(p+8,r->flags);
  for(k=0;k<3;k++)ec_put32(p+12+4*k,(u32)r->error[k]);
 }
 ec_put32(out+912,pinned);ec_put32(out+916,d->exp_reads);ec_put32(out+920,(u32)d->exp_error);
 ec_put32(out+924,EG_PENDING_STABLE_MASK);ec_put32(out+928,EG_PENDING_DYNAMIC_MASK);
 ec_put32(out+932,hif);ec_put32(out+936,mdgen);ec_put32(out+940,0);
 ec_put32(out+944,init_calls);ec_put32(out+948,init_events);ec_put32(out+952,init_pattern);ec_put32(out+956,RW_SIZE);
}
#endif
