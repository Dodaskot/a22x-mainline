/* SPDX-License-Identifier: GPL-2.0-only */
#include "../exp_control_api.h"
static u32 exp_control_generation;
int a22x_ccci_cycle_exp_control_v4(u32 expected_generation,const void *expected,size_t bytes,
                               int(*guard_fn)(void *),void *ctx,struct a22x_exp_control_v4_result *r)
{
 int ret;
 if(!expected_generation||!expected||bytes!=XC_BYTES||!guard_fn||!r)return -EINVAL;
 if(r->schema)return -EALREADY;
 memset(r,0,sizeof(*r));r->schema=2;r->begin_ns=ktime_get_ns();
 if(!mutex_trylock(&cycle_lock)){ret=-EBUSY;goto done;}
 r->generation=generation;
 if(generation!=expected_generation||!cycle_ready||!cycle_claimed||!cycle_used||
    reset_prepared||cycle_failed||result||strcmp(stage,"hs1")||
    exp_reset_completed_generation!=generation)ret=-EBUSY;
 else if(exp_control_generation==generation)ret=-EALREADY;
 else{
  exp_control_generation=generation;r->attempted=1;
  ret=a22x_ccci_prep_exp_control_v4(expected,bytes,guard_fn,ctx,r);
 }
 mutex_unlock(&cycle_lock);
done:
 r->error=ret;r->end_ns=ktime_get_ns();r->finished=1;return ret;
}
