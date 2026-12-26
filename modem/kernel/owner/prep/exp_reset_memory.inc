/* SPDX-License-Identifier: GPL-2.0-only */
#include "../exp_reset_api.h"
#ifdef __KERNEL__
#include <linux/ktime.h>
#endif
static u8 exp_reset_expected[ER_BYTES];
static u32 er_get32(const u8 *p)
{ return (u32)p[0]|((u32)p[1]<<8)|((u32)p[2]<<16)|((u32)p[3]<<24); }
static void er_put32(u8 *p,u32 v)
{ unsigned int i;for(i=0;i<4;i++)p[i]=(u8)(v>>(8*i)); }
static int er_deadline(struct a22x_exp_reset_result *r,
                       int (*guard_fn)(void *),void *ctx)
{
 u64 before=ktime_get_ns(),after;int ret;
 if(before<r->begin_ns||before-r->begin_ns>=ER_BUDGET_NS)return -ETIMEDOUT;
 ret=guard_fn(ctx);if(ret)return ret<0?ret:-EPROTO;
 after=ktime_get_ns();
 return after<before||after-r->begin_ns>=ER_BUDGET_NS?-ETIMEDOUT:0;
}
static int er_geometry(const u8 *image,u32 offsets[ER_WORDS])
{
 unsigned int q,k;u32 at=0;
 static const u32 fields[]={8,12,20,24};
 for(q=0;q<16;q++){
  u32 rx=exception_sizes[q].rx,tx=exception_sizes[q].tx;
  u32 size=40+rx+tx;
  if(at>ER_BYTES||size>ER_BYTES-at||
     er_get32(image+at)!=0xee0000eeU||er_get32(image+at+4)!=0xee0000eeU||
     er_get32(image+at+16)!=rx||er_get32(image+at+28)!=tx||
     er_get32(image+at+size-8)!=0xff0000ffU||
     er_get32(image+at+size-4)!=0xff0000ffU)return -ERANGE;
  for(k=0;k<4;k++){
   u32 length=k<2?rx:tx,v=er_get32(image+at+fields[k]);
   if((!length&&v)||(length&&v>=length))return -ERANGE;
   offsets[4*q+k]=at+fields[k];
  }
  at+=size;
 }
 return at==0x1e280U?0:-ERANGE;
}
int a22x_smem_exp_reset(const void *expected,size_t bytes,
                       int (*guard_fn)(void *),void *ctx,
                       struct a22x_exp_reset_result *r)
{
 const u8 *pre=expected;void __iomem *map=NULL;
 u32 offsets[ER_WORDS];unsigned int i;int ret;
 if(!expected||bytes!=ER_BYTES||!guard_fn||!r)return -EINVAL;
 ret=a22x_smem_exp_copy(NULL,ER_BYTES);if(ret)return ret;
 r->resource_valid=1;
 for(i=0;i<layout->count;i++)
  if(!layout->spans[i].bank&&layout->spans[i].id==20){map=maps[i];break;}
 if(!map)return -ENODEV;
 ret=er_geometry(pre,offsets);if(ret)return ret;r->geometry_checked=1;
 ret=er_deadline(r,guard_fn,ctx);if(ret)return ret;
 rmb();memcpy_fromio(r->before,map,ER_BYTES);rmb();r->pre_read_complete=1;
 if(memcmp(r->before,pre,ER_BYTES))return -ESTALE;
 r->pre_equal=1;
 for(i=0;i<ER_WORDS;i++){
  struct a22x_exp_reset_event *e=&r->events[i];
  ret=er_deadline(r,guard_fn,ctx);if(ret)return ret;
  e->offset=offsets[i];e->before=readl(map+e->offset);
  e->begin_ns=ktime_get_ns();r->entries=i+1;
  if(e->before!=er_get32(pre+e->offset)){
   e->error=-ESTALE;e->end_ns=ktime_get_ns();return -ESTALE;
  }
  ret=er_deadline(r,guard_fn,ctx);
  if(ret){e->error=ret;e->end_ns=ktime_get_ns();return ret;}
  /* Source ccci_ringbuf_reset order: RX read/write, TX read/write. */
  e->attempted=1;++r->write_attempts;wmb();
  writel(0,map+e->offset);wmb();
  e->after=readl(map+e->offset);++r->readbacks;
  e->end_ns=ktime_get_ns();
  if(e->end_ns<e->begin_ns||e->end_ns-r->begin_ns>=ER_BUDGET_NS){
   e->error=-ETIMEDOUT;return -ETIMEDOUT;
  }
  if(e->after){e->error=-EIO;return -EIO;}
 }
 ret=er_deadline(r,guard_fn,ctx);if(ret)return ret;
 r->post_attempted=1;
 rmb();memcpy_fromio(r->after[0],map,ER_BYTES);rmb();r->post_copies=1;
 ret=er_deadline(r,guard_fn,ctx);if(ret)return ret;
 rmb();memcpy_fromio(r->after[1],map,ER_BYTES);rmb();r->post_copies=2;
 if(memcmp(r->after[0],r->after[1],ER_BYTES))return -ESTALE;
 r->double_equal=1;
 for(i=0;i<ER_WORDS;i++)if(er_get32(r->after[0]+offsets[i]))return -EIO;
 r->all_cursors_zero=1;
 memcpy(exp_reset_expected,pre,ER_BYTES);
 for(i=0;i<ER_WORDS;i++)er_put32(exp_reset_expected+offsets[i],0);
 if(memcmp(exp_reset_expected,r->after[0],ER_BYTES))return -ESTALE;
 r->payload_unchanged=1;
 return er_deadline(r,guard_fn,ctx);
}
