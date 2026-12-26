/* SPDX-License-Identifier: GPL-2.0-only */
#include "../exp_reset_api.h"
int a22x_ccci_prep_exp_reset(const void *expected,size_t bytes,
                            int (*guard_fn)(void *),void *ctx,
                            struct a22x_exp_reset_result *r)
{
 int ret;
 if(!mutex_trylock(&audit_lock))return -EBUSY;
 if(error||!memory_started||acquired!=ARRAY_SIZE(gates)||strcmp(stage,"prepared"))
  ret=-EAGAIN;
 else ret=a22x_smem_exp_reset(expected,bytes,guard_fn,ctx,r);
 mutex_unlock(&audit_lock);return ret;
}
