/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_EE_GUARD_DIAG_H
#define A22X_EE_GUARD_DIAG_H
/* CPU-only telemetry. None of these fields supplies a hardware address,
 * changes a predicate, retries an action, or causes another hardware query.
 */
#define EG_SIZE 512U
/* Source-qualified MT6833/6297: DT0 WDT, DT1 CCIF data, DT2 CCIF control.
 * All three still require masked/inactive. Only WDT pending must be stable.
 */
#define EG_PENDING_STABLE_MASK 1U
#define EG_PENDING_DYNAMIC_MASK 6U
enum eg_step {EG_NONE,EG_SOURCE,EG_DEVICE,EG_IRQ_REPEAT,EG_RUNTIME,
 EG_IRQ_INITIAL,EG_RESOURCE,EG_MAPPING,EG_CORE,EG_GEOMETRY,EG_OWNERSHIP};
struct eg_irq_row {u32 irq,valid,flags;int error[3];};
struct eg_diag {
 u32 step,error_step;int error;
 u32 resource_attempted,resource_acquired,map_attempted,map_acquired;
 u32 device_attempts,device_error_guard_call;int device_error;
 u32 irq_initial_calls,irq_repeat_calls,irq_failed_index;int irq_error;
 bool irq_repeat_failed;
 struct eg_irq_row initial[3],repeat[3];
 u32 exp_checks,exp_reads,exp_provider_pinned;int exp_error;
};
static int eg_fail(struct eg_diag *d,u32 step,int error)
{if(error&&!d->error){d->error=error;d->error_step=step;}return error;}
static void eg_pack(u8 *out,const struct eg_diag *d,u32 guards,u32 pattern,
 u32 ready_count,int ready_error,u64 finalized,u64 ready_start,u64 fault_end,
 u32 attempted,u32 phase,u32 writes,int result)
{
 unsigned int i,j;const struct eg_irq_row *sets[]={d->initial,d->repeat};
 memset(out,0,EG_SIZE);memcpy(out,"A22XEG03",8);
 ec_put32(out+8,3);ec_put32(out+12,EG_SIZE);ec_put32(out+16,1);
 ec_put32(out+20,d->step);ec_put32(out+24,(u32)result);ec_put32(out+28,d->error_step);
 ec_put32(out+32,guards);ec_put32(out+36,pattern);ec_put32(out+40,ready_count);ec_put32(out+44,(u32)ready_error);
 ec_put64(out+48,finalized);ec_put64(out+56,ready_start);ec_put64(out+64,fault_end);
 ec_put32(out+72,attempted);ec_put32(out+76,phase);ec_put32(out+80,writes);
 ec_put32(out+84,d->resource_attempted);ec_put32(out+88,d->resource_acquired);
 ec_put32(out+92,d->map_attempted);ec_put32(out+96,d->map_acquired);
 ec_put32(out+100,d->device_attempts);ec_put32(out+104,(u32)d->device_error);
 ec_put32(out+108,d->device_error_guard_call);ec_put32(out+112,d->irq_initial_calls);
 ec_put32(out+116,d->irq_repeat_calls);ec_put32(out+120,d->irq_error?d->irq_failed_index:~0U);
 ec_put32(out+124,(u32)d->irq_error);
 for(i=0;i<2;i++)for(j=0;j<3;j++){
  const struct eg_irq_row *r=&sets[i][j];u8 *p=out+128+96*i+32*j;unsigned int k;
  ec_put32(p,r->irq);ec_put32(p+4,r->valid);ec_put32(p+8,r->flags);
  for(k=0;k<3;k++)ec_put32(p+12+4*k,(u32)r->error[k]);
 }
 ec_put32(out+320,(u32)d->error);
 /* V2: mode2 is a read-only capability from the retained prep owner.
  * 84/88 now report capability admission; no new resource/map acquisition.
  */
 ec_put32(out+324,2);ec_put32(out+328,d->exp_checks);
 ec_put32(out+332,d->exp_reads);ec_put32(out+336,d->exp_provider_pinned);
 ec_put32(out+340,(u32)d->exp_error);
 ec_put32(out+344,EG_PENDING_STABLE_MASK);
 ec_put32(out+348,EG_PENDING_DYNAMIC_MASK);
}
#endif
