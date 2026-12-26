/* SPDX-License-Identifier: GPL-2.0-only */
/* Fixed stock MT6833 AP ranges; optional terminal-only selector writes.
 * No private MD mapping or history enable restore.
 * Default-off and mutually exclusive with the other optional observers. */
#include "busmon_core.h"
static bool busmon_capture_enable = true;
module_param(busmon_capture_enable,bool,0400);
static struct bm_state busmon_state;
static unsigned char busmon_wire[BM_WIRE_BYTES];
static struct debugfs_blob_wrapper busmon_blob={.data=busmon_wire,.size=sizeof(busmon_wire)};
static struct device_node *busmon_node;
static struct regmap *busmon_spm;
static void __iomem *busmon_map[2],*busmon_timeout,*busmon_secure;
static struct resource *busmon_resource[2],*busmon_timeout_resource;
static u32 busmon_irq_initial;
static bool busmon_irq_seen;
static u8 busmon_runtime_check[2048],busmon_debug_check[FC_MDSS_SIZE];

static void busmon_release_maps(void)
{
 unsigned i;
 for(i=0;i<2;i++){
  if(busmon_map[i]){iounmap(busmon_map[i]);busmon_map[i]=NULL;}
  if(busmon_resource[i]){release_mem_region(bm_banks[i],0xf00);busmon_resource[i]=NULL;}
 }
 if(busmon_timeout){iounmap(busmon_timeout);busmon_timeout=NULL;}
 if(busmon_secure){iounmap(busmon_secure);busmon_secure=NULL;}
 if(busmon_timeout_resource){release_mem_region(0x0d10111c,4);busmon_timeout_resource=NULL;}
 of_node_put(busmon_node);busmon_node=NULL;busmon_spm=NULL;
}
static int busmon_irq_guard(void)
{
 unsigned i;u32 pattern=0;int ret;bool masked,active,pending_irq;
 for(i=0;i<3;i++){
  ret=irq_get_irqchip_state(irqs[i],IRQCHIP_STATE_MASKED,&masked);if(ret)return ret;
  ret=irq_get_irqchip_state(irqs[i],IRQCHIP_STATE_ACTIVE,&active);if(ret)return ret;
  ret=irq_get_irqchip_state(irqs[i],IRQCHIP_STATE_PENDING,&pending_irq);if(ret)return ret;
  if(!masked||active)return -EBUSY;
  if(pending_irq)pattern|=1U<<i;
 }
 if(!busmon_irq_seen){busmon_irq_initial=pattern&1U;busmon_irq_seen=true;}
 return (pattern&1U)==busmon_irq_initial?0:-EIO;
}
static int busmon_guard(void *unused,enum bm_guard_mode mode,struct bm_detail *d)
{
 int ret;(void)unused;lockdep_assert_held(&post_lock);
 d->kind=BM_CONTEXT;
 if(!busmon_capture_enable||pcmon_capture_enable||dhl_peer_enable||spn_peer_enable||nrn_peer_enable||seq_peer_enable||
    !cycle_managed||!cycle_owned||!cycle_claim_fn||!cycle_release_fn||
    !busmon_node||!busmon_spm||!busmon_map[0]||!busmon_map[1]||!busmon_timeout||!busmon_secure||
    !busmon_resource[0]||!busmon_resource[1]||!busmon_timeout_resource||!ccif_map||!runtime_map||!debug_map||
    !ready_started||!rt_loaded||!post_finished||post_result||!post_ack.verified||
    result||strcmp(stage,"hs2")||!nv_hs2||
    !ccb_diag.owned||!ccb_diag.finalized||ccb_diag.begin_error||ccb_diag.tx.error||
    ccb_diag.node||ccb_diag.io||ccb_diag.guard_device)return -EPROTO;
 d->kind=BM_POWER;ret=guard_device(busmon_node);if(ret)return ret;
 d->kind=BM_IRQ;ret=busmon_irq_guard();if(ret)return ret;
 d->kind=BM_METADATA;
 if(readl(busmon_secure)!=a22x_mem.nc_secure_md||readl(busmon_secure+4)!=a22x_mem.nc_secure_size||
    readl(ccif_map+0x2f8)!=FC_MD_BASE||readl(ccif_map+0x2fc)!=FC_MDSS_SIZE)return -EPROTO;
 if(mode!=BM_RESTORE){
  d->kind=BM_PENDING;
  if((readl(ccif_map+0x10)&~0xffffU)!=0x10000U)return -EPROTO;
 }
 d->kind=BM_NONE;
 /* Two full comparisons only. Fast edge/cleanup guards still validate the
  * current exclusive claim, powered domain, IRQ and fixed RAM metadata.
  * Cleanup is allowed after MD changes its exception diagnostics. */
 if(mode==BM_FULL){
  rmb();memcpy_fromio(busmon_runtime_check,runtime_map,sizeof(busmon_runtime_check));rmb();
  ret=bm_compare(ap,busmon_runtime_check,sizeof(busmon_runtime_check),BM_AP_CHANGED,d);if(ret)return ret;
  rmb();memcpy_fromio(busmon_debug_check,debug_map+FC_MDSS_OFFSET,FC_MDSS_SIZE);rmb();
  ret=bm_compare(terminal_fault_wire+FC_HEADER+FC_MDSS_OFFSET,busmon_debug_check,FC_MDSS_SIZE,BM_MDSS_CHANGED,d);
  if(ret)return ret;
 }
 return 0;
}
static int busmon_read_reg(void *unused,enum bm_register reg,bm_u32 *out)
{
 (void)unused;
 if(reg==BM_SPM_REQUEST)return regmap_read_bypassed(busmon_spm,0x430,out);
 if(reg==BM_TIMEOUT_REG){*out=readl(busmon_timeout);return 0;}
 return -EINVAL;
}
static int busmon_smc(void *unused,enum bm_command command,struct bm_reply *out)
{
 struct arm_smccc_res reply;unsigned long operation,index,value;(void)unused;
 switch(command){
 case BM_REQUEST:operation=5;index=0;value=1;break;
 case BM_SETTLE:operation=5;index=2;value=0;break;
 case BM_TIMEOUT:operation=0;index=0;value=0x8001e848;break;
 case BM_RELEASE:operation=5;index=0;value=0;break;
 default:return -EINVAL;
 }
 arm_smccc_smc(0xc2000505,operation,index,value,0,0,0,0,&reply);
 out->a[0]=reply.a0;out->a[1]=reply.a1;out->a[2]=reply.a2;out->a[3]=reply.a3;return 0;
}
static int busmon_read_block(void *unused,unsigned index,bm_u32 *out,unsigned bytes,unsigned *words)
{
 unsigned word;const struct bm_range *r;(void)unused;
 if(index>=BM_RANGES||bytes!=bm_ranges[index].bytes||!out||!words)return -ERANGE;
 r=&bm_ranges[index];if(!busmon_map[r->bank])return -ENODEV;
 *words=0;
 for(word=0;word<bytes/4;word++){
  out[word]=readl(busmon_map[r->bank]+r->offset+4*word);++*words;
 }
 return 0;
}
static bm_u64 busmon_now(void *unused){(void)unused;return ktime_get_ns();}
static void busmon_sleep(void *unused,unsigned ms){(void)unused;msleep(ms);}
static void busmon_order(void *unused){(void)unused;mb();}

#include "history_runtime.inc"
static const struct bm_io busmon_io={NULL,busmon_guard,busmon_read_reg,busmon_smc,
 busmon_read_block,busmon_now,busmon_sleep,busmon_order,busmon_history_capture};
static int busmon_prepare(void)
{
 struct device_node *spm_node;struct resource resource;struct dentry *entry;unsigned i;int ret;
 if(!busmon_capture_enable)return busmon_history_enable?-EPROTO:0;
 /* Called before any optional observer's prepare or READY start. */
 if(pcmon_capture_enable||dhl_peer_enable||spn_peer_enable||nrn_peer_enable||seq_peer_enable)return -EPROTO;
 if(busmon_node||busmon_map[0]||busmon_state.attempted)return -EALREADY;
 if(!cycle_managed||!cycle_owned||!nv_hs2||
    !post_finished||post_result||!post_ack.verified)return -EPROTO;
 busmon_node=of_find_compatible_node(NULL,NULL,"mediatek,mddriver");
 if(!busmon_node)return -ENODEV;
 ret=guard_device(busmon_node);if(ret)goto fail;
 spm_node=of_find_compatible_node(NULL,NULL,"mediatek,mt6833-modem-power");
 if(!spm_node){ret=-ENODEV;goto fail;}
 busmon_spm=syscon_regmap_lookup_by_phandle(spm_node,"mediatek,spm");
 {struct device_node *target=of_parse_phandle(spm_node,"mediatek,spm",0);
  ret=target?of_address_to_resource(target,0,&resource):-ENODEV;of_node_put(target);}
 of_node_put(spm_node);
 if(ret)goto fail;
 if(IS_ERR(busmon_spm)){ret=PTR_ERR(busmon_spm);busmon_spm=NULL;goto fail;}
 if(resource.start!=0x10006000||resource_size(&resource)<0x434){ret=-ERANGE;goto fail;}
 for(i=0;i<2;i++){
  if(region_intersects(bm_banks[i],0xf00,IORESOURCE_SYSTEM_RAM,IORES_DESC_NONE)!=REGION_DISJOINT){ret=-ERANGE;goto fail;}
  busmon_resource[i]=request_mem_region(bm_banks[i],0xf00,"a22x-busmon");
  if(!busmon_resource[i]){ret=-EBUSY;goto fail;}
  busmon_map[i]=ioremap(bm_banks[i],0xf00);if(!busmon_map[i]){ret=-ENOMEM;goto fail;}
 }
 /* MT6833 SoC constants (W12 item 6, n102): 0x0d10111c is on the modem's bus; the AP device tree has no node for them */
 if(region_intersects(0x0d10111c,4,IORESOURCE_SYSTEM_RAM,IORES_DESC_NONE)!=REGION_DISJOINT||
    region_intersects(A22X_SECURE_PAIR,8,IORESOURCE_SYSTEM_RAM,IORES_DESC_NONE)!=REGION_DISJOINT){ret=-ERANGE;goto fail;}
 busmon_timeout_resource=request_mem_region(0x0d10111c,4,"a22x-busmon-timeout");
 if(!busmon_timeout_resource){ret=-EBUSY;goto fail;}
 busmon_timeout=ioremap(0x0d10111c,4);busmon_secure=ioremap(A22X_SECURE_PAIR,8);
 if(!busmon_timeout||!busmon_secure){ret=-ENOMEM;goto fail;}
 entry=debugfs_create_blob("terminal-busmon",0400,root,&busmon_blob);
 if(IS_ERR_OR_NULL(entry)){ret=entry?PTR_ERR(entry):-ENOMEM;goto fail;}
 if(busmon_history_enable){
  entry=debugfs_create_blob("terminal-busmon-history",0400,root,&busmon_history_blob);
  if(IS_ERR_OR_NULL(entry)){ret=entry?PTR_ERR(entry):-ENOMEM;goto fail;}
 }
 return 0;
fail:
 busmon_release_maps();return ret;
}
static void busmon_after_fault(u64 run_start,u64 last_success,int error,u32 stop,u32 count)
{
 struct bm_event event;
 if(!busmon_capture_enable)return;
 if(!busmon_map[0]||!busmon_map[1]||memcmp(terminal_fault_wire,"A22XTF01",8)||
    fc_get32(terminal_fault_wire+20)!=1||fc_get32(terminal_fault_wire+24)!=1||
    fc_get32(terminal_fault_wire+28)||fc_get32(terminal_fault_wire+152)!=3){
  busmon_state.attempted=1;busmon_state.error=-ENODATA;busmon_state.phase=BM_FINISHED;
  busmon_state.start=busmon_state.end=ktime_get_ns();goto encode;
 }
 event=(struct bm_event){run_start,last_success,get_unaligned_le64(terminal_fault_wire+64),
  readl(ccif_map+16),fs_count,nv_hs2?2U:0U,post_ack.verified,count,stop,error};
 (void)bm_capture(&busmon_io,&busmon_state,&event);
encode:
 (void)bm_encode(&busmon_state,busmon_wire,sizeof(busmon_wire));
 if(busmon_history_enable)(void)bh_encode(&busmon_history_state,busmon_history_wire,sizeof(busmon_history_wire));
}
