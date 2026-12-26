/* SPDX-License-Identifier: GPL-2.0-only */
/* Separate, opt-in partial stock exception protocol. Never alters READY/FS. */
#include "ee_capture.h"
#include "ee_guard_diag.h"
#include <linux/ioport.h>
#include <linux/mm.h>
static struct ee_init_state ee_state;
static struct ec_sample ee_samples[2];
static struct ec_event ee_events[EC_EVENTS];
static u32 ee_event_count,ee_guard_calls,ee_irq_pattern;
static bool ee_started,ee_finalized,ee_failure_capture;
static int ee_result;
static struct eg_diag ee_diag;
static u8 ee_guard_wire[EG_SIZE];
static u8 *ee_wire;
static u8 ee_runtime_check[2048];
static void __iomem *ee_secure_map;
static int (*ee_exp_copy_fn)(void *out, size_t bytes);
/* ccb_diag_stopped clears its borrowed DT/callback pointers. EE owns a
 * separate reference from prepare until release, under the runtime lifetime.
 */
static struct device_node *ee_node;

#include "ee_environment_guard.inc"
static int ee_geometry(void)
{
 struct device_node *parent,*node;struct resource r;
 unsigned int matches=0;bool bad=false;
 parent=of_find_node_by_path("/reserved-memory");if(!parent)return -ENODEV;
 for_each_child_of_node(parent,node){
  unsigned int i;
  for(i=0;of_get_address(node,i,NULL,NULL);i++){
   if(of_address_to_resource(node,i,&r)){bad=true;continue;}
   if(r.start<=(u64)a22x_mem.exp_rings_ap+a22x_mem.exp_rings_size-1&&r.end>=a22x_mem.exp_rings_ap){
    ++matches;
    if(r.start!=a22x_mem.nc_ap_base||resource_size(&r)!=a22x_mem.nc_total||
       !of_property_read_bool(node,"no-map"))bad=true;
   }
  }
 }
 of_node_put(parent);
 if(matches!=1||bad||region_intersects(a22x_mem.exp_rings_ap,EC_EXP,
     IORESOURCE_SYSTEM_RAM,IORES_DESC_NONE)!=REGION_DISJOINT)return -ERANGE;
 return 0;
}
static int ee_read_pending(void *unused,u32 *out)
{(void)unused;*out=readl(ccif_map+0x10);return 0;}
static int ee_read_busy(void *unused,u32 *out)
{(void)unused;*out=readl(ccif_map+4);return 0;}
static int ee_registers(void *unused,u32 *pending_value,u32 *busy_value)
{ee_read_pending(unused,pending_value);return ee_read_busy(unused,busy_value);}
static void ee_barrier(void *unused){(void)unused;mb();}
static u64 ee_clock(void *unused){(void)unused;return ktime_get_ns();}
static void ee_sleep(void *unused,u32 ms){(void)unused;msleep(ms);}
static int ee_window(void *unused,u32 index,void *out,u32 size)
{
 void __iomem *maps[]={debug_map,ccb_diag.map,NULL,rings_map};
 (void)unused;
 if(index==2){
  int ret;
  if(!ee_exp_copy_fn||size!=EC_EXP)return -ERANGE;
  ++ee_diag.exp_reads;ret=ee_exp_copy_fn(out,size);
  if(ret&&!ee_diag.exp_error)ee_diag.exp_error=ret;
  return ret;
 }
 if(index>=ARRAY_SIZE(maps)||!maps[index]||size!=ec_win(index).size)return -ERANGE;
 memcpy_fromio(out,maps[index],size);return 0;
}
static const struct ec_io ee_capture_io={NULL,ee_guard,ee_window,ee_registers,ee_barrier,ee_clock};
static int ee_capture_cb(void *unused,u32 phase)
{
 int ret;(void)unused;
 if(phase>1)return -EINVAL;
 ret=ec_capture(&ee_capture_io,ee_wire,EC_SIZE,phase,&ee_samples[phase]);
 if(!ret&&!phase){
  const u8 *expected=terminal_fault_wire+FC_HEADER+FC_MDSS_OFFSET;
  const u8 *a=ee_wire+EC_HEADER+FC_MDSS_OFFSET;
  /* Exact same-run exception before the first ACK. Later MD changes are
   * captured rather than compared with an old exception record.
   */
  if(memcmp(a,expected,FC_MDSS_SIZE)||memcmp(a+EC_PASS,expected,FC_MDSS_SIZE)){
   return -ESTALE;
  }
 }
 return ret;
}
static int ee_write_fixed(u32 offset,u32 value)
{
 struct ec_event *e;int ret=ee_guard(NULL);u32 p,b;
 u64 now;
 if(ret)return ret;
 now=ktime_get_ns();
 if(now<ee_state.start_ns||now-ee_state.start_ns>=
    (ee_state.phase==5?6000000000ULL:8500000000ULL))return -ETIMEDOUT;
 if(ee_event_count>=EC_EVENTS)return -ENOSPC;
 ee_registers(NULL,&p,&b);
 if(p&(EE_ALLQ_RESET|0xfff00000U))return -EPROTO;
 if(offset==0x14){
  if((value!=EE_INIT&&value!=EE_INIT_DONE&&value!=EE_CLEARQ_DONE)||
     !(p&value)||(value==EE_INIT&&(p&0xfffe0000U))||
     (value!=EE_INIT&&(p&EE_INIT))||
     (value==EE_CLEARQ_DONE&&(p&EE_INIT_DONE)))return -EPROTO;
 }else if(offset==4){
  if(value!=EE_INIT||(b&0xffff0000U)||(p&EE_INIT))return -EBUSY;
 }else if(offset==0x0c){
  if(value!=16||!(b&EE_INIT)||(b&0xfffe0000U)||(p&EE_INIT))return -EPROTO;
 }else return -EINVAL;
 e=&ee_events[ee_event_count++];
 e->offset=offset;e->value=value;e->begin=ktime_get_ns();
 e->pending_before=p;e->busy_before=b;
 /* Intent is persisted in BSS before a possibly applied write; no retry. */
 e->write_attempted=1;wmb();writel(value,ccif_map+offset);mb();
 ee_registers(NULL,&e->pending_after,&e->busy_after);
 ret=ee_irq_guard(false);e->error=ret;e->end=ktime_get_ns();return ret;
}
static int ee_ack(void *unused,u32 mask){(void)unused;return ee_write_fixed(0x14,mask);}
static int ee_busy(void *unused,u32 mask){(void)unused;return ee_write_fixed(4,mask);}
static int ee_trigger(void *unused,u32 channel){(void)unused;return ee_write_fixed(0x0c,channel);}
static const struct ee_init_io ee_io={NULL,ee_guard,ee_read_pending,ee_read_busy,
 ee_ack,ee_busy,ee_trigger,ee_barrier,ee_capture_cb,ee_clock,ee_sleep};

static int ee_admit(void)
{
 u64 end=get_unaligned_le64(terminal_fault_wire+64),now=ktime_get_ns();int ret;
 const u8 *record=terminal_fault_wire+FC_HEADER+FC_MDSS_OFFSET;
 ee_diag.step=EG_SOURCE;
 if(!terminal_entry||!terminal_fault_entry||memcmp(terminal_fault_wire,"A22XTF01",8)||
    fc_get32(terminal_fault_wire+8)!=1||fc_get32(terminal_fault_wire+12)!=FC_SIZE||
    fc_get32(terminal_fault_wire+16)!=FC_HEADER||
    fc_get32(terminal_fault_wire+20)!=1||fc_get32(terminal_fault_wire+24)!=1||
    fc_get32(terminal_fault_wire+28)||
    fc_get32(terminal_fault_wire+104)!=(u32)ready_error||
    fc_get32(terminal_fault_wire+108)||fc_get32(terminal_fault_wire+112)!=ready_count||
    fc_get32(terminal_fault_wire+116)!=ready_pending||
    fc_get32(terminal_fault_wire+152)!=3||fc_get32(terminal_fault_wire+128)||
    fc_get32(terminal_fault_wire+132)||memcmp(terminal_wire,"A22XTP01",8)||
    tp_get32(terminal_wire+20)!=1||get_unaligned_le64(terminal_wire+24)!=
    get_unaligned_le64(terminal_fault_wire+32)||now<end||now-end>=15000000000ULL||
    (fc_get32(terminal_fault_wire+120)&~0x17fU)!=EE_INIT||
    (fc_get32(terminal_fault_wire+188)&~0x17fU)!=EE_INIT||
    fc_get32(terminal_fault_wire+120)!=fc_get32(terminal_fault_wire+124))return -ESTALE;
 /* Stock INIT admission depends on HIF stage, not ASSERT identity. Only the
  * already copied, fixed-window supported v5 SMEM profile is admitted here;
  * all cause fields remain diagnostic bytes and cannot select any MMIO.
  */
 if(fc_get32(record)!=0xab000005U||!fc_get32(record+4)||
    fc_get32(record+4)>12||record[0x9b]>2)return -EPROTO;
 ret=ccb_profile_validate(hs1,sizeof(hs1),ap,sizeof(ap),runtime_used);if(ret)return ret;
 if(caps[28].support!=2||caps[28].size!=8||
    fc_get32(caps[28].payload)!=a22x_mem.exp_rings_md||fc_get32(caps[28].payload+4)!=a22x_mem.exp_rings_size||
    caps[2].support!=2||caps[2].size!=8||fc_get32(caps[2].payload)!=a22x_mem.rings_md||
    fc_get32(caps[2].payload+4)!=a22x_mem.rings_used_size)return -EPROTO;
 ee_diag.step=EG_GEOMETRY;ret=ee_geometry();if(ret)return ret;
 ret=ee_irq_guard(true);if(ret)return ret;
 return ee_guard(NULL);
}
static ssize_t ee_action_write(struct file *f,const char __user *input,size_t size,loff_t *pos)
{
 char cmd[2];int ret;u64 finalized;(void)f;(void)pos;
 if(size!=2||copy_from_user(cmd,input,2)||memcmp(cmd,"1\n",2))return -EINVAL;
 if(!mutex_trylock(&post_lock))return -EBUSY;
 if(ee_started){ret=-EALREADY;goto out;}
 ee_started=true;
 ret=ee_admit();if(ret)goto done;
 ee_diag.step=EG_RESOURCE;ee_diag.resource_attempted=1;
 /* Existing prep owns this exact EXP resource until reboot. Its cycle-
  * serialized read-only capability validates ownership without reading DRAM.
  * Never release/reclaim that resource or create an unowned alias mapping.
  */
 ++ee_diag.exp_checks;ret=ee_exp_copy_fn(NULL,EC_EXP);
 if(ret){ee_diag.exp_error=ret;goto done;}
 ee_diag.resource_acquired=1;ee_diag.step=EG_CORE;
 ret=ee_init_export(&ee_io,&ee_state);
 if(ret)eg_fail(&ee_diag,EG_CORE,ret);
 /* Preserve a new terminal diagnostic on a known partial failure. This is
  * passive capture only, not a retry of any core action or failed snapshot.
  */
 if(ret&&!ee_samples[1].attempted&&ee_samples[0].attempted&&!ee_guard(NULL)){
  ee_failure_capture=true;
  (void)ec_capture(&ee_capture_io,ee_wire,EC_SIZE,1,&ee_samples[1]);
 }
done:
 eg_fail(&ee_diag,ee_diag.step,ret);
 ee_result=ret;ec_pack(ee_wire,&ee_state,ee_samples,ee_events,ee_event_count);
 ec_put32(ee_wire+28,(u32)ret);ec_put32(ee_wire+100,ready_started);
 ec_put32(ee_wire+104,ready_finished);ec_put32(ee_wire+108,ready_count);
 ec_put32(ee_wire+112,(u32)ready_error);ec_put32(ee_wire+116,ee_irq_pattern);
 ec_put64(ee_wire+144,get_unaligned_le64(terminal_fault_wire+32));
 ec_put64(ee_wire+152,get_unaligned_le64(terminal_fault_wire+64));
 ec_put32(ee_wire+224,ee_guard_calls);
 finalized=ktime_get_ns();
 ec_put32(ee_wire+240,ee_failure_capture);ec_put64(ee_wire+248,finalized);
 eg_pack(ee_guard_wire,&ee_diag,ee_guard_calls,ee_irq_pattern,ready_count,ready_error,
  finalized,get_unaligned_le64(terminal_fault_wire+32),get_unaligned_le64(terminal_fault_wire+64),
  ee_state.attempted,ee_state.phase,ee_event_count,ret);
 /* Finalization after all payload/state writes; evidence reads are CPU only. */
 mb();ec_put32(ee_wire+24,1);smp_store_release(&ee_finalized,true);
out:
 mutex_unlock(&post_lock);return ret?ret:size;
}
static int ee_status_show(struct seq_file *m,void *unused)
{
 (void)unused;if(!mutex_trylock(&post_lock))return -EBUSY;
 seq_printf(m,"started=%u finished=%u result=%d phase=%u events=%u pre_complete=%u post_complete=%u full_vendor_EE_completed=0 SIM1_READY=0\n",
  ee_started,ee_finalized,ee_result,ee_state.phase,ee_event_count,ee_samples[0].complete,ee_samples[1].complete);
 mutex_unlock(&post_lock);return 0;
}
static int ee_open(struct inode *inode,struct file *file)
{return single_open(file,ee_status_show,inode->i_private);}
static const struct file_operations ee_action_fops={.owner=THIS_MODULE,.open=ee_open,
 .read=seq_read,.write=ee_action_write,.llseek=seq_lseek,.release=single_release};
static ssize_t ee_evidence_read(struct file *file,char __user *out,size_t n,loff_t *pos)
{
 if(!smp_load_acquire(&ee_finalized))return -EAGAIN;
 return simple_read_from_buffer(out,n,pos,ee_wire,EC_SIZE);
}
static const struct file_operations ee_evidence_fops={.owner=THIS_MODULE,
 .open=simple_open,.read=ee_evidence_read,.llseek=default_llseek};
static ssize_t ee_guard_evidence_read(struct file *file,char __user *out,size_t n,loff_t *pos)
{
 if(!smp_load_acquire(&ee_finalized))return -EAGAIN;
 return simple_read_from_buffer(out,n,pos,ee_guard_wire,EG_SIZE);
}
static const struct file_operations ee_guard_evidence_fops={.owner=THIS_MODULE,
 .open=simple_open,.read=ee_guard_evidence_read,.llseek=default_llseek};
static void ee_release(void)
{
 if(ee_exp_copy_fn){a22x_owner_put(a22x_ccci_cycle_exp_copy);ee_exp_copy_fn=NULL;}
 if(ee_secure_map){iounmap(ee_secure_map);ee_secure_map=NULL;}
 if(ee_node){of_node_put(ee_node);ee_node=NULL;}
 vfree(ee_wire);ee_wire=NULL;
}
static int ee_prepare(struct device_node *node)
{
 struct dentry *entry;
 memset(&ee_diag,0,sizeof(ee_diag));memset(ee_guard_wire,0,sizeof(ee_guard_wire));
 ee_node=of_node_get(node);if(!ee_node)return -ENODEV;
 ee_exp_copy_fn=a22x_owner_get(a22x_ccci_cycle_exp_copy);
 if(!ee_exp_copy_fn)return -ENODEV;
 ee_diag.exp_provider_pinned=1;
 ee_wire=vzalloc(EC_SIZE);if(!ee_wire)return -ENOMEM;
 ee_secure_map=ioremap(A22X_SECURE_PAIR,8);if(!ee_secure_map)return -ENOMEM;
 entry=debugfs_create_file("ee-init-action",0600,root,NULL,&ee_action_fops);
 if(IS_ERR_OR_NULL(entry))return -ENOMEM;
 entry=debugfs_create_file("ee-init-evidence",0400,root,NULL,&ee_evidence_fops);
 if(IS_ERR_OR_NULL(entry))return -ENOMEM;
 entry=debugfs_create_file("ee-guard-evidence",0400,root,NULL,&ee_guard_evidence_fops);
 return IS_ERR_OR_NULL(entry)?-ENOMEM:0;
}
