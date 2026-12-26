/* SPDX-License-Identifier: GPL-2.0-only */
#include "../sp16_wire.h"
static bool accb_sp16_bank_admitted;

/* Fixed SP opcode16 only; row0 DL and UL, no arbitrary memory access.
 * Same retained owner map and DT admission as the original CCB capability. */
static int accb_sp16_access(u32 op,u32 area,u32 off,void *buffer,size_t bytes)
{
 unsigned int i,matches=0,index=0;
 u32 pageoff=off%1024U,word=0;
 unsigned char request[12],expected[12];
 void __iomem *at;
 int ret;
 if(op==ACCB_SP16_QUERY||op==ACCB_SP16_CHECK||op==ACCB_SP16_BARRIER){
  if(area||off||buffer||bytes)return -EINVAL;
 }else{
  if(!buffer||(area!=ACCB_SP16_DL&&area!=ACCB_SP16_UL))return -EINVAL;
  if(off>=0x8000U||bytes>0x8000U-off)return -ERANGE;
  switch(op){
  case ACCB_READ32:
  case ACCB_WRITE32:
   if(area!=ACCB_SP16_UL||bytes!=4||(pageoff!=0&&pageoff!=4))return -EINVAL;
   if(op==ACCB_WRITE32){
    memcpy(&word,buffer,4);
    if((pageoff==0&&word!=0x11111111U&&word!=0x22222222U)||
       (pageoff==4&&word!=0&&word!=12))return -EINVAL;
   }
   break;
  case ACCB_COPY_FROM:
   if(area!=ACCB_SP16_DL||!((pageoff==0&&bytes==8)||(pageoff==8&&bytes==16)))
    return -EINVAL;
   break;
  case ACCB_COPY_TO:
   if(area!=ACCB_SP16_UL||pageoff!=8||bytes!=12)return -EINVAL;
   memcpy(request,buffer,12);
   sp16_request(expected,sp16_wire_u32(request+4),request[10]);
   if(memcmp(request,expected,12))return -EINVAL;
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
 if(op==ACCB_SP16_QUERY){
  accb_sp16_bank_admitted=false;
  ret=accb_bank_admission();if(ret)return ret;
  accb_sp16_bank_admitted=true;
  return 0;
 }
 if(!accb_sp16_bank_admitted)return -EACCES;
 if(op==ACCB_SP16_CHECK)return 0;
 if(op==ACCB_SP16_BARRIER){mb();return 0;}
 at=maps[index]+(area==ACCB_SP16_DL?0U:0x8000U)+off;
 switch(op){
 case ACCB_READ32:word=readl(at);memcpy(buffer,&word,4);break;
 case ACCB_WRITE32:writel(word,at);break;
 case ACCB_COPY_FROM:memcpy_fromio(buffer,at,bytes);break;
 case ACCB_COPY_TO:memcpy_toio(at,request,12);break;
 default:return -EINVAL;
 }
 return 0;
}
