/* SPDX-License-Identifier: GPL-2.0-only */
#include "../exp_control_api.h"
static u32 xc_offset(u32 i)
{return i==0?8:i==9?24:XC_TX0+4*(i-1);}
static u32 xc_value(u32 i)
{return i==0||i==9?32:xc_reply_word(i-1);}
static int xc_deadline(struct a22x_exp_control_v4_result *r,int(*guard_fn)(void *),void *ctx)
{
 u64 before=ktime_get_ns(),after;int ret;
 if(before<r->begin_ns||before-r->begin_ns>=XC_BUDGET_NS)return -ETIMEDOUT;
 ret=guard_fn(ctx);if(ret)return ret<0?ret:-EPROTO;
 after=ktime_get_ns();
 return after<before||after-r->begin_ns>=XC_BUDGET_NS?-ETIMEDOUT:0;
}
int a22x_smem_exp_control_v4(const void *expected,size_t bytes,int(*guard_fn)(void *),void *ctx,
                         struct a22x_exp_control_v4_result *r)
{
 const u8 *pre=expected;u8 __iomem *map=NULL;u32 i;int ret;
 if(!pre||bytes!=XC_BYTES||!guard_fn||!r)return -EINVAL;
 ret=a22x_smem_exp_copy(NULL,XC_BYTES);if(ret)return ret;r->resource_valid=1;
 for(i=0;i<layout->count;i++)if(!layout->spans[i].bank&&layout->spans[i].id==20){map=maps[i];break;}
 if(!map)return -ENODEV;
 ret=xc_admit_md_ex(pre,bytes,&r->packet);if(ret)return ret;r->source_checked=1;
 ret=xc_deadline(r,guard_fn,ctx);if(ret)return ret;
 rmb();memcpy_fromio(r->before,map,XC_BYTES);rmb();r->pre_read_complete=1;
 if(memcmp(r->before,pre,XC_BYTES))return -ESTALE;
 r->pre_equal=1;
 for(i=0;i<XC_WORDS;i++){
  struct a22x_exp_control_event *e=&r->events[i];
  ret=xc_deadline(r,guard_fn,ctx);if(ret)return ret;
  e->offset=xc_offset(i);e->value=xc_value(i);e->before=readl(map+e->offset);
  e->begin_ns=ktime_get_ns();r->entries=i+1;
  if(e->before!=xc_u32(pre+e->offset)){
   e->error=-ESTALE;e->end_ns=ktime_get_ns();return -ESTALE;
  }
  ret=xc_deadline(r,guard_fn,ctx);
  if(ret){e->error=ret;e->end_ns=ktime_get_ns();return ret;}
  /* RX read32 first is the valid worker-after-RX-advance interleaving.
   * The eight fixed frame words precede the final TX write publication. */
  e->attempted=1;++r->write_attempts;wmb();writel(e->value,map+e->offset);wmb();
  e->after=readl(map+e->offset);++r->readbacks;e->end_ns=ktime_get_ns();
  if(e->end_ns<e->begin_ns||e->end_ns-r->begin_ns>=XC_BUDGET_NS){e->error=-ETIMEDOUT;return -ETIMEDOUT;}
  if(e->after!=e->value){e->error=-EIO;return -EIO;}
 }
 ret=xc_deadline(r,guard_fn,ctx);if(ret)return ret;
 r->post_attempted=1;rmb();memcpy_fromio(r->after[0],map,XC_BYTES);rmb();r->post_copies=1;
 ret=xc_deadline(r,guard_fn,ctx);if(ret)return ret;
 rmb();memcpy_fromio(r->after[1],map,XC_BYTES);rmb();r->post_copies=2;
 /* Raw equality is recorded independently of source-qualified ownership.
  * MD may consume TX and publish a complete REC_OK before we return. */
 r->double_equal=!memcmp(r->after[0],r->after[1],XC_BYTES);
 for(i=0;i<XC_WORDS;i++)if(xc_u32(r->after[0]+xc_offset(i))!=xc_value(i)||
                          xc_u32(r->after[1]+xc_offset(i))!=xc_value(i))return -EIO;
 r->words_match=1;
 ret=xp_pair(pre,r->after[0],r->after[1],XC_BYTES,r->post);if(ret)return ret;
 r->post_owner_valid=1;
 r->unrelated_unchanged=1;
 return xc_deadline(r,guard_fn,ctx);
}
