/* SPDX-License-Identifier: GPL-2.0-only */
#include "../exp_reset_api.h"
#ifdef __KERNEL__
#include <linux/ktime.h>
#endif
static u32 exp_reset_generation;
static u32 exp_reset_completed_generation;
int a22x_ccci_cycle_exp_reset(u32 expected_generation,const void *expected,
                             size_t bytes,int (*guard_fn)(void *),void *ctx,
                             struct a22x_exp_reset_result *r)
{
 int ret;
 if(!expected_generation||!expected||bytes!=ER_BYTES||!guard_fn||!r)return -EINVAL;
 if(r->schema)return -EALREADY; /* Never erase a previous CPU evidence record. */
 memset(r,0,sizeof(*r));r->schema=1;r->begin_ns=ktime_get_ns();
 if(!mutex_trylock(&cycle_lock)){ret=-EBUSY;goto done;}
 r->generation=generation;
 if(generation!=expected_generation||!cycle_ready||!cycle_claimed||!cycle_used||
    reset_prepared||cycle_failed||result||strcmp(stage,"hs1"))ret=-EBUSY;
 else if(exp_reset_generation==generation)ret=-EALREADY;
 else{
  /* Consumed before a potentially partial owner operation. No retry. */
  exp_reset_generation=generation;r->attempted=1;
  ret=a22x_ccci_prep_exp_reset(expected,bytes,guard_fn,ctx,r);
  if(!ret&&r->write_attempts==64&&r->readbacks==64&&r->post_copies==2&&
     r->double_equal&&r->all_cursors_zero&&r->payload_unchanged)
   exp_reset_completed_generation=generation;
 }
 mutex_unlock(&cycle_lock);
done:
 r->error=ret;r->end_ns=ktime_get_ns();r->finished=1;return ret;
}
