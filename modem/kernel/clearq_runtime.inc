/* SPDX-License-Identifier: GPL-2.0-only */
/* Separate continuation after known complete INIT. Old cached files stay immutable. */
#include "clearq_wire.h"
static struct cq_state cq_state;
static struct ec_sample cq_samples[2];
static struct ec_event cq_events[3];
static struct eg_diag cq_diag;
static u32 cq_event_count,cq_guard_calls,cq_irq_pattern,cq_hif,cq_mdgen;
static u8 cq_runtime_check[2048];
static u8 *cq_wire,*cq_reset_wire;
static struct a22x_exp_reset_result *cq_reset_result;
static bool cq_started,cq_finalized,cq_failure_capture;
static int cq_result;
static u64 cq_reset_begin,cq_reset_end;
static int (*cq_reset_fn)(u32,const void *,size_t,int (*)(void *),void *,
                          struct a22x_exp_reset_result *);
#define ee_irq_guard cq_irq_guard
#define ee_guard cq_environment_guard
#define ee_diag cq_diag
#define ee_guard_calls cq_guard_calls
#define ee_irq_pattern cq_irq_pattern
#define ee_runtime_check cq_runtime_check
#include "ee_environment_guard.inc"
#undef ee_irq_guard
#undef ee_guard
#undef ee_diag
#undef ee_guard_calls
#undef ee_irq_pattern
#undef ee_runtime_check
static int cq_profile(void)
{
 int ret;
 ret=of_property_read_u32(ee_node,"mediatek,mdhif_type",&cq_hif);if(ret)return ret;
 ret=of_property_read_u32(ee_node,"mediatek,md_generation",&cq_mdgen);if(ret)return ret;
 return cq_hif==6&&cq_mdgen==6297?0:-EPROTO;
}
static int cq_guard(void *unused)
{
 u64 now=ktime_get_ns(),epoch;int ret;(void)unused;
 lockdep_assert_held(&post_lock);
 cq_diag.step=EG_OWNERSHIP;
 if(!cq_started||!cq_reset_fn||!cq_wire||!cq_reset_wire||!cq_reset_result||
    !smp_load_acquire(&ee_finalized)||!ee_started||ee_result||
    ee_state.phase!=8||ee_state.error||ee_event_count!=5||
    !ee_samples[0].complete||!ee_samples[1].complete)
  return eg_fail(&cq_diag,EG_OWNERSHIP,-EPROTO);
 epoch=get_unaligned_le64(ee_wire+248);
 if(!epoch||now<epoch||(!cq_state.attempted&&now-epoch>=5000000000ULL)||
    (cq_state.attempted&&(now<cq_state.start_ns||now-cq_state.start_ns>=CQ_TOTAL_NS)))
  return eg_fail(&cq_diag,EG_SOURCE,-ETIMEDOUT);
 ret=cq_profile();if(ret)return eg_fail(&cq_diag,EG_SOURCE,ret);
 ret=cq_environment_guard(NULL);if(ret)return ret;
 now=ktime_get_ns();
 if(now<epoch||(!cq_state.attempted&&now-epoch>=5000000000ULL)||
    (cq_state.attempted&&(now<cq_state.start_ns||now-cq_state.start_ns>=CQ_TOTAL_NS)))
  return eg_fail(&cq_diag,EG_SOURCE,-ETIMEDOUT);
 return 0;
}
static int cq_window(void *unused,u32 index,void *out,u32 size)
{
 void __iomem *maps[]={debug_map,ccb_diag.map,NULL,rings_map};(void)unused;
 if(index==2){
  int ret;if(!ee_exp_copy_fn||size!=EC_EXP)return -ERANGE;
  ++cq_diag.exp_reads;ret=ee_exp_copy_fn(out,size);
  if(ret&&!cq_diag.exp_error)cq_diag.exp_error=ret;
  return ret;
 }
 if(index>=ARRAY_SIZE(maps)||!maps[index]||size!=ec_win(index).size)return -ERANGE;
 memcpy_fromio(out,maps[index],size);return 0;
}
static const struct ec_io cq_capture_io={NULL,cq_guard,cq_window,ee_registers,ee_barrier,ee_clock};
static int cq_capture_cb(void *unused,u32 phase)
{
 int ret;(void)unused;if(phase>1)return -EINVAL;
 ret=ec_capture(&cq_capture_io,cq_wire,CW_SIZE,phase,&cq_samples[phase]);
 if(!ret&&!phase&&!(cq_samples[phase].equal_mask&4U))return -ESTALE;
 return ret;
}
static int cq_reset_cb(void *unused,struct cq_reset_summary *summary)
{
 const u8 *expected=cq_wire+EC_HEADER+EC_DEBUG+EC_CCB;int ret;(void)unused;
 if(!cq_samples[0].complete||!(cq_samples[0].equal_mask&4U)||cq_reset_result->schema)return -EPROTO;
 cq_reset_begin=ktime_get_ns();
 ret=cq_reset_fn(3,expected,ER_BYTES,cq_guard,NULL,cq_reset_result);
 cq_reset_end=ktime_get_ns();
 summary->attempted=cq_reset_result->attempted;summary->generation=cq_reset_result->generation;
 summary->write_attempts=cq_reset_result->write_attempts;summary->readbacks=cq_reset_result->readbacks;
 summary->post_copies=cq_reset_result->post_copies;
 summary->verified=!ret&&cq_reset_result->schema==1&&cq_reset_result->finished==1&&
  cq_reset_result->error==0&&cq_reset_result->resource_valid&&cq_reset_result->geometry_checked&&
  cq_reset_result->pre_read_complete&&cq_reset_result->pre_equal&&
  cq_reset_result->double_equal&&cq_reset_result->all_cursors_zero&&cq_reset_result->payload_unchanged;
 if(ret)return eg_fail(&cq_diag,EG_RESOURCE,ret);
 if(!summary->verified||cq_reset_result->begin_ns<cq_reset_begin||
    cq_reset_result->end_ns<cq_reset_result->begin_ns||cq_reset_result->end_ns>cq_reset_end)
  return eg_fail(&cq_diag,EG_RESOURCE,-EPROTO);
 return 0;
}
static int cq_write_allowed(u32 offset,u32 value,u32 p,u32 b)
{
 if(!cq_state.reset_verified||cq_event_count>=3)return -EPROTO;
 if(offset==4){
  if(value!=CQ_CLEARQ_ACK||cq_state.phase!=4||cq_event_count||
     (p&0xffff0000U)||(b&0xffff0000U))return -EPROTO;
 }else if(offset==0xc){
  if(value!=17||cq_state.phase!=4||cq_event_count!=1||!(b&CQ_CLEARQ_ACK)||
     (b&(0xffff0000U&~CQ_CLEARQ_ACK))||(p&0xffff0000U))return -EPROTO;
 }else if(offset==0x14){
  if(value!=CQ_ALLQ_RESET||cq_state.phase!=5||cq_event_count!=2||!cq_state.allq_seen||
     !(p&CQ_ALLQ_RESET)||(p&(0xffff0000U&~CQ_ALLQ_RESET))||
     (b&(0xffff0000U&~CQ_CLEARQ_ACK)))return -EPROTO;
 }else return -EINVAL;
 return 0;
}
static int cq_write_fixed(u32 offset,u32 value)
{
 struct ec_event *e;u32 p,b;u64 now;int ret=cq_guard(NULL);if(ret)return ret;
 ee_registers(NULL,&p,&b);
 ret=cq_write_allowed(offset,value,p,b);if(ret)return ret;
 ret=cq_guard(NULL);if(ret)return ret;
 ee_registers(NULL,&p,&b);
 ret=cq_write_allowed(offset,value,p,b);if(ret)return ret;
 now=ktime_get_ns();if(now<cq_state.start_ns||now-cq_state.start_ns>=CQ_TOTAL_NS)return -ETIMEDOUT;
 e=&cq_events[cq_event_count++];e->offset=offset;e->value=value;
 e->pending_before=p;e->busy_before=b;e->begin=now;
 e->write_attempted=1;wmb();writel(value,ccif_map+offset);mb();
 ee_registers(NULL,&e->pending_after,&e->busy_after);
 ret=cq_irq_guard(false);e->error=ret;e->end=ktime_get_ns();return ret;
}
static int cq_busy(void *ctx,u32 mask){(void)ctx;return cq_write_fixed(4,mask);}
static int cq_trigger(void *ctx,u32 channel){(void)ctx;return cq_write_fixed(0xc,channel);}
static int cq_ack(void *ctx,u32 mask){(void)ctx;return cq_write_fixed(0x14,mask);}
static int cq_admit(void)
{
 u64 epoch;int ret;
 cq_diag.step=EG_SOURCE;
 if(!smp_load_acquire(&ee_finalized)||ee_result||ee_state.phase!=8||ee_state.error||
    ee_event_count!=5||get_unaligned_le64(ee_wire+248)==0||
    memcmp(ee_wire,"A22XEE01",8)||fc_get32(ee_wire+24)!=1||fc_get32(ee_wire+28)||
    ee_state.clearq_done_seen!=1||ee_state.init_done_seen!=1||ee_events[4].value!=EE_CLEARQ_DONE||
    ee_samples[1].begin<ee_events[4].end||ee_samples[1].begin-ee_events[4].end<2000000000ULL)
  return -EPROTO;
 epoch=get_unaligned_le64(ee_wire+248);
 if(ktime_get_ns()<epoch||ktime_get_ns()-epoch>=5000000000ULL)return -ESTALE;
 ret=cq_profile();if(ret)return ret;
 cq_diag.step=EG_GEOMETRY;ret=ee_geometry();if(ret)return ret;
 ret=cq_irq_guard(true);if(ret)return ret;
 if(cq_irq_pattern!=ee_irq_pattern){
  cq_diag.irq_error=-EIO;cq_diag.irq_failed_index=~0U;
  return eg_fail(&cq_diag,EG_IRQ_INITIAL,-EIO);
 }
 return cq_guard(NULL);
}
static ssize_t cq_action_write(struct file *f,const char __user *input,size_t size,loff_t *pos)
{
 char cmd[2];int ret;u64 finalized;struct cq_io io;(void)f;(void)pos;
 if(size!=2||copy_from_user(cmd,input,2)||memcmp(cmd,"1\n",2))return -EINVAL;
 if(!mutex_trylock(&post_lock))return -EBUSY;
 if(cq_started){ret=-EALREADY;goto out;}
 cq_started=true;ret=cq_admit();if(ret)goto done;
 io=(struct cq_io){NULL,3,get_unaligned_le64(ee_wire+248),cq_guard,ee_read_pending,ee_read_busy,
  cq_reset_cb,cq_busy,cq_trigger,cq_ack,ee_barrier,cq_capture_cb,ee_clock,ee_sleep};
 ret=cq_export(&io,&cq_state);
 if(ret)eg_fail(&cq_diag,cq_diag.step,ret);
 if(ret&&!cq_samples[1].attempted&&cq_samples[0].attempted&&!cq_guard(NULL)){
  cq_failure_capture=true;(void)ec_capture(&cq_capture_io,cq_wire,CW_SIZE,1,&cq_samples[1]);
 }
done:
 eg_fail(&cq_diag,cq_diag.step,ret);cq_result=ret;finalized=ktime_get_ns();
 rw_pack(cq_reset_wire,cq_reset_result);
 cw_pack(cq_wire,&cq_state,cq_samples,cq_events,cq_event_count,&cq_diag,cq_guard_calls,
  cq_irq_pattern,cq_failure_capture,ret,finalized,get_unaligned_le64(ee_wire+248),
  cq_reset_begin,cq_reset_end,ready_count,ready_error,get_unaligned_le64(terminal_fault_wire+64),
  cq_reset_fn!=NULL,cq_hif,cq_mdgen,ee_guard_calls,ee_event_count,ee_irq_pattern);
 mb();ec_put32(cq_wire+20,1);smp_store_release(&cq_finalized,true);
out:
 mutex_unlock(&post_lock);return ret?ret:size;
}
static int cq_status_show(struct seq_file *m,void *unused)
{
 (void)unused;if(!mutex_trylock(&post_lock))return -EBUSY;
 seq_printf(m,"started=%u finished=%u result=%d phase=%u events=%u reset_attempts=%u reset_verified=%u reset_words=%u pre_complete=%u post_complete=%u control_complete=%u full_vendor_EE_completed=0 SIM1_READY=0\n",
  cq_started,cq_finalized,cq_result,cq_state.phase,cq_event_count,cq_state.reset_attempts,
  cq_state.reset_verified,cq_reset_result?cq_reset_result->write_attempts:0,
  cq_samples[0].complete,cq_samples[1].complete,cq_result==0&&cq_state.phase==8);
 mutex_unlock(&post_lock);return 0;
}
static int cq_open(struct inode *inode,struct file *file)
{return single_open(file,cq_status_show,inode->i_private);}
static const struct file_operations cq_action_fops={.owner=THIS_MODULE,.open=cq_open,
 .read=seq_read,.write=cq_action_write,.llseek=seq_lseek,.release=single_release};
static ssize_t cq_evidence_read(struct file *file,char __user *out,size_t n,loff_t *pos)
{
 if(!smp_load_acquire(&cq_finalized))return -EAGAIN;
 return simple_read_from_buffer(out,n,pos,cq_wire,CW_SIZE);
}
static const struct file_operations cq_evidence_fops={.owner=THIS_MODULE,.open=simple_open,
 .read=cq_evidence_read,.llseek=default_llseek};
static ssize_t cq_reset_evidence_read(struct file *file,char __user *out,size_t n,loff_t *pos)
{
 if(!smp_load_acquire(&cq_finalized))return -EAGAIN;
 return simple_read_from_buffer(out,n,pos,cq_reset_wire,RW_SIZE);
}
static const struct file_operations cq_reset_evidence_fops={.owner=THIS_MODULE,.open=simple_open,
 .read=cq_reset_evidence_read,.llseek=default_llseek};
static void cq_release(void)
{
 if(cq_reset_fn){a22x_owner_put(a22x_ccci_cycle_exp_reset);cq_reset_fn=NULL;}
 vfree(cq_wire);cq_wire=NULL;vfree(cq_reset_wire);cq_reset_wire=NULL;
 vfree(cq_reset_result);cq_reset_result=NULL;
}
static int cq_prepare(void)
{
 struct dentry *entry;
 cq_reset_fn=a22x_owner_get(a22x_ccci_cycle_exp_reset);if(!cq_reset_fn)return -ENODEV;
 cq_wire=vzalloc(CW_SIZE);cq_reset_wire=vzalloc(RW_SIZE);cq_reset_result=vzalloc(sizeof(*cq_reset_result));
 if(!cq_wire||!cq_reset_wire||!cq_reset_result)return -ENOMEM;
 entry=debugfs_create_file("clearq-action",0600,root,NULL,&cq_action_fops);
 if(IS_ERR_OR_NULL(entry))return -ENOMEM;
 entry=debugfs_create_file("clearq-evidence",0400,root,NULL,&cq_evidence_fops);
 if(IS_ERR_OR_NULL(entry))return -ENOMEM;
 entry=debugfs_create_file("clearq-reset-evidence",0400,root,NULL,&cq_reset_evidence_fops);
 return IS_ERR_OR_NULL(entry)?-ENOMEM:0;
}
