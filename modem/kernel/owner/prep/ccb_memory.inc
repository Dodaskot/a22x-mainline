/* SPDX-License-Identifier: GPL-2.0-only */
#include "../ccb_access.h"
#include "../peer_wire.h"
static bool accb_bank_admitted;
#include "ccb_sp16_memory.inc"
#include "ccb_nr_memory.inc"

/* cycle_lock -> audit_lock is held by the exported wrapper chain. Access only
 * the retained bank1/id1 owner map; never expose a pointer or remap an alias. */
int a22x_smem_ccb_access(u32 op,u32 area,u32 off,void *buffer,size_t bytes)
{
 unsigned int i,matches=0,index=0;
 u32 limit=0,pageoff=0,word=0;
 unsigned char request[60],expected[60];
 void __iomem *at;
 int ret;

 if(accb_is_nr(op,area))return accb_nr_access(op,area,off,buffer,bytes);
 if(accb_is_sp16(op,area))return accb_sp16_access(op,area,off,buffer,bytes);

 /* Validate shape and copy mutable CPU input before any shared-memory effect. */
 /* QUERY here is the internal, no-output admission call from cycle QUERY. */
 if(op==ACCB_QUERY||op==ACCB_CHECK||op==ACCB_BARRIER){
  if(area||off||buffer||bytes)return -EINVAL;
 }else{
  if(!buffer)return -EINVAL;
  if(area==ACCB_DL){limit=0x1e000;pageoff=off%20480U;}
  else if(area==ACCB_UL){limit=0x8000;pageoff=off%1024U;}
  else return -EINVAL;
  if(off>=limit||bytes>limit-off)return -ERANGE;
  switch(op){
  case ACCB_READ32:
  case ACCB_WRITE32:
   if(area!=ACCB_UL||bytes!=4||(pageoff!=0&&pageoff!=4))return -EINVAL;
   if(op==ACCB_WRITE32){
    memcpy(&word,buffer,4);
    if((pageoff==0&&word!=0x11111111U&&word!=0x22222222U)||
       (pageoff==4&&word!=0&&word!=60))return -EINVAL;
   }
   break;
  case ACCB_COPY_FROM:
   if(area!=ACCB_DL||!((pageoff==0&&bytes==8)||(pageoff==8&&bytes==40)||
                      (pageoff==56&&bytes==4)||(pageoff==60&&bytes==16)))
    return -EINVAL;
   break;
  case ACCB_COPY_TO:
   if(area!=ACCB_UL||pageoff!=8||bytes!=60)return -EINVAL;
   memcpy(request,buffer,60);
   peer_request(expected,peer_wire_u32(request+32),request+40);
   if(memcmp(request,expected,60))return -EINVAL;
   break;
  default:return -EINVAL;
  }
 }
 if(!layout||layout->count!=18||layout->total_bytes!=0x289aa80)return -EINVAL;
 for(i=0;i<layout->count;i++){
  const struct a22x_clear_span *s=&layout->spans[i];
  if(s->bank!=1||s->id!=1)continue;
  if(++matches!=1||s->ap_address!=0x8a900000U||s->size!=0x02000000U||
     !claimed[i]||!maps[i])return -ERANGE;
  index=i;
 }
 if(matches!=1)return -ENODEV;
 if(op==ACCB_QUERY){
  accb_bank_admitted=false;
  ret=accb_bank_admission();if(ret)return ret;
  accb_bank_admitted=true;
  return 0;
 }
 if(!accb_bank_admitted)return -EACCES;
 if(op==ACCB_CHECK)return 0;
 if(op==ACCB_BARRIER){mb();return 0;}
 at=maps[index]+(area==ACCB_DL?0x10000U:0x37080U)+off;
 switch(op){
 case ACCB_READ32:word=readl(at);memcpy(buffer,&word,4);break;
 case ACCB_WRITE32:writel(word,at);break;
 case ACCB_COPY_FROM:memcpy_fromio(buffer,at,bytes);break;
 case ACCB_COPY_TO:memcpy_toio(at,request,60);break;
 default:return -EINVAL; /* Shape validation above makes this unreachable. */
 }
 return 0;
}
