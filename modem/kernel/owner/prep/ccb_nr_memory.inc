/* SPDX-License-Identifier: GPL-2.0-only */
#include "../nr_wire.h"
static bool accb_nr_bank_admitted;

/* Fixed normal logical1 LOOP_BACK48. DLrow2 descriptors and <=68-byte reads
 * in public RAW feature16; no RAW writes, private pointers or extra mapping. */
static int accb_nr_access(u32 op,u32 area,u32 off,void *buffer,size_t bytes)
{
 unsigned int i,matches=0,index=0;
 u32 limit=0,pageoff=0,base=0,word=0;
 unsigned char request[60],expected[60];
 void __iomem *at;
 int ret;
 if(op==ACCB_NR_QUERY||op==ACCB_NR_CHECK||op==ACCB_NR_BARRIER){
  if(area||off||buffer||bytes)return -EINVAL;
 }else{
  if(!buffer)return -EINVAL;
  if(area==ACCB_NR_DL){limit=0x9000U;pageoff=off%512U;base=0x2e080U;}
  else if(area==ACCB_NR_UL){limit=0x8000U;pageoff=off%1024U;base=0x37080U;}
  else if(area==ACCB_NR_RAW){limit=0x1e00000U;base=0x200000U;}
  else return -EINVAL;
  if(off>=limit||bytes>limit-off)return -ERANGE;
  switch(op){
  case ACCB_READ32:
  case ACCB_WRITE32:
   if(area!=ACCB_NR_UL||bytes!=4||(pageoff!=0&&pageoff!=4))return -EINVAL;
   if(op==ACCB_WRITE32){
    memcpy(&word,buffer,4);
    if((pageoff==0&&word!=0x11111111U&&word!=0x22222222U)||
       (pageoff==4&&word!=0&&word!=60))return -EINVAL;
   }
   break;
  case ACCB_COPY_FROM:
   if(area==ACCB_NR_RAW){if(!bytes||bytes>68)return -EINVAL;}
   else if(area==ACCB_NR_UL){if(pageoff!=0||bytes!=68)return -EINVAL;}
   else if(area!=ACCB_NR_DL||!((pageoff==0&&bytes==8)||(pageoff==8&&bytes==204)))return -EINVAL;
   break;
  case ACCB_COPY_TO:
   if(area!=ACCB_NR_UL||pageoff!=8||bytes!=60)return -EINVAL;
   memcpy(request,buffer,60);nr_request(expected,nr_wire_u32(request+32),request+40);
   if(memcmp(request,expected,60))return -EINVAL;
   break;
  default:return -EINVAL;
  }
 }
 if(!layout||layout->count!=18||layout->total_bytes!=0x289aa80)return -EINVAL;
 for(i=0;i<layout->count;i++){
  const struct a22x_clear_span *s=&layout->spans[i];
  if(s->bank!=1||s->id!=1)continue;
  if(++matches!=1||s->ap_address!=0x8a900000U||s->size!=0x02000000U||!claimed[i]||!maps[i])return -ERANGE;
  index=i;
 }
 if(matches!=1)return -ENODEV;
 if(op==ACCB_NR_QUERY){
  accb_nr_bank_admitted=false;ret=accb_bank_admission();if(ret)return ret;
  accb_nr_bank_admitted=true;return 0;
 }
 if(!accb_nr_bank_admitted)return -EACCES;
 if(op==ACCB_NR_CHECK)return 0;
 if(op==ACCB_NR_BARRIER){mb();return 0;}
 at=maps[index]+base+off;
 switch(op){
 case ACCB_READ32:word=readl(at);memcpy(buffer,&word,4);break;
 case ACCB_WRITE32:writel(word,at);break;
 case ACCB_COPY_FROM:memcpy_fromio(buffer,at,bytes);break;
 case ACCB_COPY_TO:memcpy_toio(at,request,60);break;
 default:return -EINVAL;
 }
 return 0;
}
