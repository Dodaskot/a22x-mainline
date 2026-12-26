/* SPDX-License-Identifier: GPL-2.0-only */
#include "../exp_control_api.h"
int a22x_ccci_prep_exp_control_v4(const void *expected,size_t bytes,int(*guard_fn)(void *),void *ctx,
                              struct a22x_exp_control_v4_result *r)
{
 int ret;
 if(!mutex_trylock(&audit_lock))return -EBUSY;
 if(error||!memory_started||acquired!=ARRAY_SIZE(gates)||strcmp(stage,"prepared"))ret=-EAGAIN;
 else ret=a22x_smem_exp_control_v4(expected,bytes,guard_fn,ctx,r);
 mutex_unlock(&audit_lock);return ret;
}
