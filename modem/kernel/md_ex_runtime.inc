/* SPDX-License-Identifier: GPL-2.0-only */
/* One MD_EX reply after known complete INIT/CLEARQ. Old cached files stay immutable. */
#include "md_ex_wire.h"
static struct mc_state mc_state;
static struct ec_sample mc_samples[2];
static struct ec_event mc_events[3];
static struct eg_diag mc_diag;
static u32 mc_event_count,mc_guard_calls,mc_irq_pattern,mc_hif,mc_mdgen;
static u8 mc_runtime_check[2048];
static u8 *mc_wire,*mc_publish_wire,*mc_scratch;
static u8 *mc_early_images;
static struct mc_early_record mc_early[MC_EARLY_MAX];
static u32 mc_early_count;
static struct xc_packet mc_source_packet;
static struct a22x_exp_control_v4_result *mc_publish_result;
static bool mc_started,mc_finalized,mc_failure_capture;
static int mc_result;
static u64 mc_publish_begin,mc_publish_end;
static int (*mc_publish_fn)(u32,const void *,size_t,int (*)(void *),void *,
                          struct a22x_exp_control_v4_result *);
#define ee_irq_guard mc_irq_guard
#define ee_guard mc_environment_guard
#define ee_diag mc_diag
#define ee_guard_calls mc_guard_calls
#define ee_irq_pattern mc_irq_pattern
#define ee_runtime_check mc_runtime_check
#include "ee_environment_guard.inc"
#undef ee_irq_guard
#undef ee_guard
#undef ee_diag
#undef ee_guard_calls
#undef ee_irq_pattern
#undef ee_runtime_check
static int mc_profile(void)
{
 int ret;
 ret=of_property_read_u32(ee_node,"mediatek,mdhif_type",&mc_hif);if(ret)return ret;
 ret=of_property_read_u32(ee_node,"mediatek,md_generation",&mc_mdgen);if(ret)return ret;
 return mc_hif==6&&mc_mdgen==6297?0:-EPROTO;
}
static int mc_guard(void *unused)
{
 u64 now=ktime_get_ns(),epoch;int ret;(void)unused;
 lockdep_assert_held(&post_lock);mc_diag.step=EG_OWNERSHIP;
 if(!mc_started||!mc_publish_fn||!mc_wire||!mc_publish_wire||!mc_publish_result||!mc_scratch||
    !smp_load_acquire(&cq_finalized)||!cq_started||cq_result||cq_state.phase!=8||
    cq_state.error||cq_event_count!=3||!cq_state.reset_verified||
    !cq_reset_result||cq_reset_result->write_attempts!=64||cq_reset_result->readbacks!=64||
    !cq_samples[0].complete||!cq_samples[1].complete||
    !smp_load_acquire(&ee_finalized)||ee_result||ee_state.phase!=8)
  return eg_fail(&mc_diag,EG_OWNERSHIP,-EPROTO);
 epoch=get_unaligned_le64(cq_wire+112);
 if(!epoch||now<epoch||(!mc_state.attempted&&now-epoch>=MC_FRESH_NS)||
    (mc_state.attempted&&(now<mc_state.start_ns||now-mc_state.start_ns>=MC_TOTAL_NS)))
  return eg_fail(&mc_diag,EG_SOURCE,-ETIMEDOUT);
 ret=mc_profile();if(ret)return eg_fail(&mc_diag,EG_SOURCE,ret);
 ret=mc_environment_guard(NULL);if(ret)return ret;
 now=ktime_get_ns();
 if(now<epoch||(!mc_state.attempted&&now-epoch>=MC_FRESH_NS)||
    (mc_state.attempted&&(now<mc_state.start_ns||now-mc_state.start_ns>=MC_TOTAL_NS)))
  return eg_fail(&mc_diag,EG_SOURCE,-ETIMEDOUT);
 return 0;
}
static int mc_window(void *unused,u32 index,void *out,u32 size)
{
 void __iomem *maps[]={debug_map,ccb_diag.map,NULL,rings_map};(void)unused;
 if(index==2){
  int ret;if(!ee_exp_copy_fn||size!=EC_EXP)return -ERANGE;
  ++mc_diag.exp_reads;ret=ee_exp_copy_fn(out,size);
  if(ret&&!mc_diag.exp_error)mc_diag.exp_error=ret;
  return ret;
 }
 if(index>=ARRAY_SIZE(maps)||!maps[index]||size!=ec_win(index).size)return -ERANGE;
 memcpy_fromio(out,maps[index],size);return 0;
}
static const struct ec_io mc_capture_io={NULL,mc_guard,mc_window,ee_registers,ee_barrier,ee_clock};
static int mc_capture_cb(void *unused,u32 phase)
{
 const u8 *exp;struct xc_packet packet={0};int ret;(void)unused;
 if(phase>1)return -EINVAL;
 ret=ec_capture(&mc_capture_io,mc_wire,MW_SIZE,phase,&mc_samples[phase]);
 if(ret)return ret;
 if(!(mc_samples[phase].equal_mask&4U))return -ESTALE;
 exp=mc_wire+EC_HEADER+2U*phase*EC_PASS+EC_DEBUG+EC_CCB;
 if(!phase)return xc_admit_md_ex(exp,XC_BYTES,&mc_source_packet);
 ret=xc_observe_rec_ok(exp,XC_BYTES,(int)((mc_source_packet.channel_seq>>16)&0x7fffU),&packet);
 if(ret)return ret==XC_WAIT?-EAGAIN:ret;
 if(!mc_state.recok_seen||packet.tx_read!=32||
    packet.length!=mc_state.recok.length||packet.frame_bytes!=mc_state.recok.frame_bytes||
    packet.data0!=mc_state.recok.data0||packet.message!=mc_state.recok.message||
    packet.channel_seq!=mc_state.recok.channel_seq||packet.reserved!=mc_state.recok.reserved)
  return -ESTALE;
 return 0;
}
static int mc_publish_cb(void *unused,struct mc_publish_summary *summary)
{
 const u8 *expected=mc_wire+EC_HEADER+EC_DEBUG+EC_CCB;
 struct a22x_exp_control_v4_result *r=mc_publish_result;int ret;(void)unused;
 if(!mc_samples[0].complete||!(mc_samples[0].equal_mask&4U)||r->schema)return -EPROTO;
 mc_publish_begin=ktime_get_ns();
 ret=mc_publish_fn(3,expected,XC_BYTES,mc_guard,NULL,r);
 mc_publish_end=ktime_get_ns();
 summary->attempted=r->attempted;summary->generation=r->generation;
 summary->write_attempts=r->write_attempts;summary->readbacks=r->readbacks;
 summary->post_copies=r->post_copies;summary->rx_channel_seq=r->packet.channel_seq;
 summary->verified=!ret&&r->schema==2&&r->finished==1&&r->error==0&&r->resource_valid&&
  r->source_checked&&r->pre_read_complete&&r->pre_equal&&r->entries==10&&
  r->write_attempts==10&&r->readbacks==10&&r->post_attempted==1&&r->post_copies==2&&
  r->post_owner_valid&&r->words_match&&r->unrelated_unchanged&&
  !memcmp(&r->packet,&mc_source_packet,sizeof(r->packet));
 if(ret)return eg_fail(&mc_diag,EG_RESOURCE,ret);
 if(!summary->verified||r->begin_ns<mc_publish_begin||r->end_ns<r->begin_ns||
    r->end_ns>mc_publish_end||r->end_ns-r->begin_ns>=XC_BUDGET_NS)
  return eg_fail(&mc_diag,EG_RESOURCE,-EPROTO);
 return 0;
}
/* Every early RX pending admission keeps a fresh CPU snapshot, its result
 * and acquisition interval. These bytes never authorize an AP MD-field write. */
static int mc_early_read(u32 pending,u32 busy,struct xc_packet *packet)
{
 struct mc_early_record *e;struct xp_post post[2];u8 *image;const u8 *anchor;int ret;
 if((mc_state.phase!=4&&mc_state.phase!=5)||!mc_state.publish_verified||
    !(pending&1U)||!ee_exp_copy_fn||!mc_early_images||mc_early_count>=MC_EARLY_MAX)return -EPROTO;
 anchor=mc_publish_result->after[1];
 if(mc_early_count){
  const struct mc_early_record *prior=&mc_early[mc_early_count-1];
  if(!prior->owner_valid||prior->observed||prior->error)return -EPROTO;
  anchor=mc_early_images+(mc_early_count-1)*XC_BYTES;
 }
 e=&mc_early[mc_early_count];image=mc_early_images+mc_early_count*XC_BYTES;++mc_early_count;
 e->attempted=1;e->phase=mc_state.phase;e->event_count=mc_event_count;
 e->pending=pending;e->busy=busy;e->begin_ns=ktime_get_ns();
 ++mc_diag.exp_reads;ret=ee_exp_copy_fn(image,XC_BYTES);
 if(ret){if(!mc_diag.exp_error)mc_diag.exp_error=ret;ret=ret<0?ret:-EPROTO;}
 else{
  e->complete=1;
  ret=xp_pair(mc_publish_result->before,anchor,image,XC_BYTES,post);
  if(!ret){
   e->owner_valid=1;e->packet=post[1].peer;*packet=e->packet;
   e->observed=post[1].recok_present?0:XC_WAIT;ret=e->observed;
  }
 }
 e->end_ns=ktime_get_ns();
 if(e->end_ns<e->begin_ns||e->end_ns<mc_state.start_ns||
    e->end_ns-mc_state.start_ns>=MC_TOTAL_NS)ret=-ETIMEDOUT;
 e->error=ret<0?ret:0;return ret;
}
static int mc_observe_cb(void *unused,struct xc_packet *packet)
{
 int ret;(void)unused;
 if(!mc_state.publish_verified||!ee_exp_copy_fn)return -EPROTO;
 if(mc_state.phase==4)return mc_early_read(mc_state.last_pending,mc_state.last_busy,packet);
 if(mc_state.phase!=6)return -EPROTO;
 ++mc_diag.exp_reads;ret=ee_exp_copy_fn(mc_scratch,XC_BYTES);
 if(ret){if(!mc_diag.exp_error)mc_diag.exp_error=ret;return ret;}
 if(mc_state.early_recok_seen||mc_publish_result->post[1].recok_present){
  struct xp_post post[2];const u8 *anchor=mc_publish_result->after[1];
  if(mc_state.early_recok_seen){
   const struct mc_early_record *e;
   if(!mc_early_count||!mc_early_images)return -EPROTO;
   e=&mc_early[mc_early_count-1];if(!e->owner_valid||e->observed||e->error)return -EPROTO;
   anchor=mc_early_images+(mc_early_count-1)*XC_BYTES;
  }
  ret=xp_pair(mc_publish_result->before,anchor,mc_scratch,XC_BYTES,post);if(ret)return ret;
  *packet=post[1].peer;return post[1].recok_present?0:XC_WAIT;
 }
 return xc_observe_rec_ok(mc_scratch,XC_BYTES,
   (int)((mc_source_packet.channel_seq>>16)&0x7fffU),packet);
}
static int mc_write_allowed(u32 offset,u32 value,u32 p,u32 b)
{
 struct xc_packet packet={0};int ret;
 if(mc_event_count>=3||(p&0xffff0000U)||(b&0xffff0000U))return -EPROTO;
 if(offset==0x14){
  if(value!=1||mc_state.phase!=3||mc_event_count||!(p&1U)||(b&1U)||
     !mc_samples[0].complete)return -EPROTO;
 }else if(offset==4){
  if(value!=1||mc_state.phase!=5||mc_event_count!=1||!mc_state.publish_verified||
     (b&1U))return -EPROTO;
 }else if(offset==0xc){
  if(value||mc_state.phase!=5||mc_event_count!=2||!mc_state.publish_verified||
     !(b&1U))return -EPROTO;
 }else return -EINVAL;
 if(offset!=0x14&&(p&1U)){
  ret=mc_early_read(p,b,&packet);if(ret)return ret<0?ret:-EPROTO;
  ret=mc_pre_send_recok(&mc_state,&packet);if(ret)return ret;
 }
 return 0;
}
static int mc_write_fixed(u32 offset,u32 value)
{
 struct ec_event *e;u32 p,b;u64 now;int ret=mc_guard(NULL);if(ret)return ret;
 ee_registers(NULL,&p,&b);
 ret=mc_write_allowed(offset,value,p,b);if(ret)return ret;
 ret=mc_guard(NULL);if(ret)return ret;
 ee_registers(NULL,&p,&b);
 ret=mc_write_allowed(offset,value,p,b);if(ret)return ret;
 now=ktime_get_ns();if(now<mc_state.start_ns||now-mc_state.start_ns>=MC_TOTAL_NS)return -ETIMEDOUT;
 e=&mc_events[mc_event_count++];e->offset=offset;e->value=value;
 e->pending_before=p;e->busy_before=b;e->begin=now;
 e->write_attempted=1;wmb();writel(value,ccif_map+offset);mb();
 ee_registers(NULL,&e->pending_after,&e->busy_after);
 ret=mc_irq_guard(false);e->error=ret;e->end=ktime_get_ns();return ret;
}
static int mc_busy(void *ctx,u32 mask){(void)ctx;return mc_write_fixed(4,mask);}
static int mc_trigger(void *ctx,u32 channel){(void)ctx;return mc_write_fixed(0xc,channel);}
static int mc_ack(void *ctx,u32 mask){(void)ctx;return mc_write_fixed(0x14,mask);}
static int mc_admit(void)
{
 u64 epoch,now;int ret;mc_diag.step=EG_SOURCE;
 if(!smp_load_acquire(&cq_finalized)||cq_result||cq_state.phase!=8||cq_state.error||
    !cq_state.reset_verified||cq_state.allq_seen!=1||cq_event_count!=3||
    memcmp(cq_wire,"A22XCQ01",8)||fc_get32(cq_wire+20)!=1||fc_get32(cq_wire+24)||
    cq_events[0].offset!=4||cq_events[0].value!=0x20000||
    cq_events[1].offset!=0xc||cq_events[1].value!=17||
    cq_events[2].offset!=0x14||cq_events[2].value!=0x80000||
    !cq_reset_result||cq_reset_result->schema!=1||cq_reset_result->error||
    !cq_reset_result->finished||cq_reset_result->post_copies!=2||
    !cq_reset_result->double_equal||!cq_reset_result->all_cursors_zero||
    !cq_reset_result->payload_unchanged)return -EPROTO;
 epoch=get_unaligned_le64(cq_wire+112);now=ktime_get_ns();
 if(!epoch||now<epoch||now-epoch>=MC_FRESH_NS)return -ESTALE;
 ret=mc_profile();if(ret)return ret;
 mc_diag.step=EG_GEOMETRY;ret=ee_geometry();if(ret)return ret;
 ret=mc_irq_guard(true);if(ret)return ret;
 if(mc_irq_pattern!=cq_irq_pattern||mc_irq_pattern!=ee_irq_pattern){
  mc_diag.irq_error=-EIO;mc_diag.irq_failed_index=~0U;
  return eg_fail(&mc_diag,EG_IRQ_INITIAL,-EIO);
 }
 return mc_guard(NULL);
}
static ssize_t mc_action_write(struct file *f,const char __user *input,size_t size,loff_t *pos)
{
 char cmd[2];int ret;u64 finalized;struct mc_io io;(void)f;(void)pos;
 if(size!=2||copy_from_user(cmd,input,2)||memcmp(cmd,"1\n",2))return -EINVAL;
 if(!mutex_trylock(&post_lock))return -EBUSY;
 if(mc_started){ret=-EALREADY;goto out;}
 mc_started=true;ret=mc_admit();if(ret)goto done;
 io=(struct mc_io){NULL,3,get_unaligned_le64(cq_wire+112),mc_guard,ee_read_pending,ee_read_busy,
  mc_publish_cb,mc_ack,mc_busy,mc_trigger,mc_observe_cb,mc_capture_cb,ee_barrier,ee_clock,ee_sleep};
 ret=mc_export(&io,&mc_state);
 if(ret)eg_fail(&mc_diag,mc_diag.step,ret);
 if(ret&&!mc_samples[1].attempted&&mc_samples[0].attempted&&!mc_guard(NULL)){
  mc_failure_capture=true;(void)ec_capture(&mc_capture_io,mc_wire,MW_SIZE,1,&mc_samples[1]);
 }
done:
 eg_fail(&mc_diag,mc_diag.step,ret);mc_result=ret;finalized=ktime_get_ns();
 pw_pack(mc_publish_wire,mc_publish_result,mc_early,mc_early_count,mc_early_images);
 mw_pack(mc_wire,&mc_state,mc_samples,mc_events,mc_event_count,&mc_diag,mc_guard_calls,
  mc_irq_pattern,mc_failure_capture,ret,finalized,get_unaligned_le64(cq_wire+112),
  mc_publish_begin,mc_publish_end,ready_count,ready_error,get_unaligned_le64(terminal_fault_wire+64),
  mc_publish_fn!=NULL,mc_hif,mc_mdgen,cq_guard_calls,cq_event_count,cq_irq_pattern,mc_early_count);
 mb();ec_put32(mc_wire+20,1);smp_store_release(&mc_finalized,true);
out:
 mutex_unlock(&post_lock);return ret?ret:size;
}
static int mc_status_show(struct seq_file *m,void *unused)
{
 (void)unused;if(!mutex_trylock(&post_lock))return -EBUSY;
 seq_printf(m,"started=%u finished=%u result=%d phase=%u events=%u publish_attempts=%u publish_verified=%u publish_words=%u pre_complete=%u post_complete=%u RECOK_seen=%u RECOK_export_complete=%u full_vendor_EE_completed=0 SIM1_READY=0\n",
  mc_started,mc_finalized,mc_result,mc_state.phase,mc_event_count,mc_state.publish_attempts,
  mc_state.publish_verified,mc_publish_result?mc_publish_result->write_attempts:0,
  mc_samples[0].complete,mc_samples[1].complete,mc_state.recok_seen,mc_result==0&&mc_state.phase==9);
 mutex_unlock(&post_lock);return 0;
}
static int mc_open(struct inode *inode,struct file *file)
{return single_open(file,mc_status_show,inode->i_private);}
static const struct file_operations mc_action_fops={.owner=THIS_MODULE,.open=mc_open,
 .read=seq_read,.write=mc_action_write,.llseek=seq_lseek,.release=single_release};
static ssize_t mc_evidence_read(struct file *file,char __user *out,size_t n,loff_t *pos)
{
 if(!smp_load_acquire(&mc_finalized))return -EAGAIN;
 return simple_read_from_buffer(out,n,pos,mc_wire,MW_SIZE);
}
static const struct file_operations mc_evidence_fops={.owner=THIS_MODULE,.open=simple_open,
 .read=mc_evidence_read,.llseek=default_llseek};
static ssize_t mc_reset_evidence_read(struct file *file,char __user *out,size_t n,loff_t *pos)
{
 if(!smp_load_acquire(&mc_finalized))return -EAGAIN;
 return simple_read_from_buffer(out,n,pos,mc_publish_wire,PW_SIZE);
}
static const struct file_operations mc_reset_evidence_fops={.owner=THIS_MODULE,.open=simple_open,
 .read=mc_reset_evidence_read,.llseek=default_llseek};
static void mc_release(void)
{
 if(mc_publish_fn){a22x_owner_put(a22x_ccci_cycle_exp_control_v4);mc_publish_fn=NULL;}
 vfree(mc_wire);mc_wire=NULL;vfree(mc_publish_wire);mc_publish_wire=NULL;
 vfree(mc_publish_result);mc_publish_result=NULL;vfree(mc_scratch);mc_scratch=NULL;
 vfree(mc_early_images);mc_early_images=NULL;
}
static int mc_prepare(void)
{
 struct dentry *entry;
 mc_publish_fn=a22x_owner_get(a22x_ccci_cycle_exp_control_v4);if(!mc_publish_fn)return -ENODEV;
 mc_wire=vzalloc(MW_SIZE);mc_publish_wire=vzalloc(PW_SIZE);mc_publish_result=vzalloc(sizeof(*mc_publish_result));mc_scratch=vzalloc(XC_BYTES);
 mc_early_images=vzalloc(MC_EARLY_MAX*XC_BYTES);mc_early_count=0;memset(mc_early,0,sizeof(mc_early));
 if(!mc_wire||!mc_publish_wire||!mc_publish_result||!mc_scratch||!mc_early_images)return -ENOMEM;
 entry=debugfs_create_file("md-ex-action",0600,root,NULL,&mc_action_fops);
 if(IS_ERR_OR_NULL(entry))return -ENOMEM;
 entry=debugfs_create_file("md-ex-evidence",0400,root,NULL,&mc_evidence_fops);
 if(IS_ERR_OR_NULL(entry))return -ENOMEM;
 entry=debugfs_create_file("md-ex-publish-evidence",0400,root,NULL,&mc_reset_evidence_fops);
 return IS_ERR_OR_NULL(entry)?-ENOMEM:0;
}
