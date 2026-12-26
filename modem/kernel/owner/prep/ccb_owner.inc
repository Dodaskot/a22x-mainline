/* SPDX-License-Identifier: GPL-2.0-only */
int a22x_ccci_prep_ccb_access(u32 op,u32 area,u32 off,void *buffer,size_t bytes)
{
 int ret;
 if(!mutex_trylock(&audit_lock))return -EBUSY;
 if(error||!memory_started||acquired!=ARRAY_SIZE(gates)||strcmp(stage,"prepared"))
  ret=-EAGAIN;
 else ret=a22x_smem_ccb_access(op,area,off,buffer,bytes);
 mutex_unlock(&audit_lock);
 return ret;
}
