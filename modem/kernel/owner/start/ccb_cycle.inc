/* SPDX-License-Identifier: GPL-2.0-only */
int a22x_ccci_cycle_ccb_access(u32 expected_generation,u32 op,u32 area,u32 off,
                             void *buffer,size_t bytes)
{
 struct a22x_ccb_cap cap;
 bool sp16=accb_is_sp16(op,area), nr=accb_is_nr(op,area);
 bool query=op==ACCB_QUERY||op==ACCB_SP16_QUERY||op==ACCB_NR_QUERY;
 u32 *admitted=nr?&ccb_nr_admitted_generation:sp16?&ccb_sp16_admitted_generation:&ccb_admitted_generation;
 int ret;
 if(query&&(expected_generation||area||off||!buffer||bytes!=sizeof(cap)))
  return -EINVAL;
 if(!mutex_trylock(&cycle_lock))return -EBUSY;
 if(!cycle_ready||!cycle_claimed||!cycle_used||reset_prepared||cycle_failed||
    result||strcmp(stage,"hs1"))ret=-EBUSY;
 else if(!query&&expected_generation!=generation)ret=-ESTALE;
 else if(query){
  *admitted=0;
  ret=a22x_ccci_prep_ccb_access(op,0,0,NULL,0);
  if(!ret){
   *admitted=generation;
   cap=(struct a22x_ccb_cap){nr?A22X_CCB_NR_ABI:sp16?A22X_CCB_SP16_ABI:A22X_CCB_ABI,generation,0x8a900000U,0x02000000U};
   memcpy(buffer,&cap,sizeof(cap));
  }
 }else if(*admitted!=generation)ret=-EACCES;
 else ret=a22x_ccci_prep_ccb_access(op,area,off,buffer,bytes);
 mutex_unlock(&cycle_lock);
 return ret;
}
