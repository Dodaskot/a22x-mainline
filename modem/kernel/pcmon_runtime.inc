/* SPDX-License-Identifier: GPL-2.0-only */
/* Fixed stock PC Monitor observer. Disabled unless explicitly selected in a
 * fresh controller manifest. Never changes READY errno/counters or EE ACKs. */
#include "pcmon_core.h"
#include <linux/arm-smccc.h>
#include <linux/ioport.h>
#include <linux/mm.h>
static bool pcmon_capture_enable;
module_param(pcmon_capture_enable,bool,0400);
static struct pcm_state pcmon_state;
static unsigned char pcmon_wire[PCM_WIRE_BYTES];
static struct debugfs_blob_wrapper pcmon_blob={.data=pcmon_wire,.size=sizeof(pcmon_wire)};
static struct device_node *pcmon_node;
static struct regmap *pcmon_spm;
static void __iomem *pcmon_map,*pcmon_timeout,*pcmon_secure;
static struct resource *pcmon_resource,*pcmon_timeout_resource;
static u32 pcmon_irq_initial;
static bool pcmon_irq_seen;
static u8 pcmon_runtime_check[2048],pcmon_debug_check[FC_MDSS_SIZE];

static void pcmon_release_maps(void)
{
 if(pcmon_map){iounmap(pcmon_map);pcmon_map=NULL;}
 if(pcmon_timeout){iounmap(pcmon_timeout);pcmon_timeout=NULL;}
 if(pcmon_secure){iounmap(pcmon_secure);pcmon_secure=NULL;}
 if(pcmon_resource){release_mem_region(0x0d11c000,0x21b0);pcmon_resource=NULL;}
 if(pcmon_timeout_resource){release_mem_region(0x0d10111c,4);pcmon_timeout_resource=NULL;}
 of_node_put(pcmon_node);pcmon_node=NULL;pcmon_spm=NULL;
}
static int pcmon_irq_guard(void)
{
 unsigned int i;u32 pattern=0;int ret;bool masked,active,pending_irq;
 for(i=0;i<3;i++){
  ret=irq_get_irqchip_state(irqs[i],IRQCHIP_STATE_MASKED,&masked);if(ret)return ret;
  ret=irq_get_irqchip_state(irqs[i],IRQCHIP_STATE_ACTIVE,&active);if(ret)return ret;
  ret=irq_get_irqchip_state(irqs[i],IRQCHIP_STATE_PENDING,&pending_irq);if(ret)return ret;
  if(!masked||active)return -EBUSY;
  if(pending_irq)pattern|=1U<<i;
 }
 /* Preserve WDT pending; data/control pending can change at exception time.
  * Same ownership rule as the established EE guard; no pending bit is cleared. */
 if(!pcmon_irq_seen){pcmon_irq_initial=pattern&1U;pcmon_irq_seen=true;}
 return (pattern&1U)==pcmon_irq_initial?0:-EIO;
}
static int pcmon_guard(void *unused)
{
 int ret;(void)unused;lockdep_assert_held(&post_lock);
 if(!pcmon_capture_enable||!cycle_managed||!cycle_owned||!cycle_claim_fn||!cycle_release_fn||
    !pcmon_node||!pcmon_spm||!pcmon_map||!pcmon_timeout||!pcmon_secure||
    !pcmon_resource||!pcmon_timeout_resource||!ccif_map||!runtime_map||!debug_map||
    !ready_started||!rt_loaded||!post_finished||post_result||!post_ack.verified||
    result||strcmp(stage,"hs2")||!nv_hs2||
    !ccb_diag.owned||!ccb_diag.finalized||ccb_diag.begin_error||ccb_diag.tx.error||
    ccb_diag.node||ccb_diag.io||ccb_diag.guard_device)return -EPROTO;
 ret=guard_device(pcmon_node);if(ret)return ret;
 ret=pcmon_irq_guard();if(ret)return ret;
 if(readl(pcmon_secure)!=a22x_mem.nc_secure_md||readl(pcmon_secure+4)!=a22x_mem.nc_secure_size||
    readl(ccif_map+0x2f8)!=FC_MD_BASE||readl(ccif_map+0x2fc)!=FC_MDSS_SIZE)return -EPROTO;
 rmb();memcpy_fromio(pcmon_runtime_check,runtime_map,sizeof(pcmon_runtime_check));rmb();
 if(memcmp(pcmon_runtime_check,ap,sizeof(ap)))return -ESTALE;
 /* Cleanup still requires the same exclusive claim/power/RAM/IRQ context.
  * It need not wait for unchanged exception bytes: MD may finish diagnostics
  * while we restore the already stopped monitor and our own request bit. */
 if(pcmon_state.phase!=PCM_CLEANUP){
  if((readl(ccif_map+0x10)&~0x17fU)!=0x10000U)return -EPROTO;
  rmb();memcpy_fromio(pcmon_debug_check,debug_map+FC_MDSS_OFFSET,FC_MDSS_SIZE);rmb();
  if(memcmp(pcmon_debug_check,terminal_fault_wire+FC_HEADER+FC_MDSS_OFFSET,FC_MDSS_SIZE))return -ESTALE;
 }
 return 0;
}
static int pcmon_read_reg(void *unused,enum pcm_register reg,pcm_u32 *out)
{
 (void)unused;
 /* SMC changes this register outside regmap. Always observe hardware, even if
  * a future provider enables caching; cleanup must not trust a cached bit0. */
 if(reg==PCM_SPM_REQUEST)return regmap_read_bypassed(pcmon_spm,0x430,out);
 if(reg==PCM_TIMEOUT_REG){*out=readl(pcmon_timeout);return 0;}
 return -EINVAL;
}
static int pcmon_smc(void *unused,enum pcm_command command,struct pcm_reply *out)
{
 struct arm_smccc_res result;unsigned long operation,index,value;
 (void)unused;
 switch(command){
 case PCM_REQUEST:operation=5;index=0;value=1;break;
 case PCM_SETTLE:operation=5;index=2;value=0;break;
 case PCM_TIMEOUT:operation=0;index=0;value=0x8001e848;break;
 case PCM_STOP:operation=0;index=1;value=0x2222;break;
 case PCM_RESTART:operation=0;index=1;value=0x1111;break;
 case PCM_RELEASE:operation=5;index=0;value=0;break;
 default:return -EINVAL;
 }
 arm_smccc_smc(0xc2000505,operation,index,value,0,0,0,0,&result);
 out->a[0]=result.a0;out->a[1]=result.a1;out->a[2]=result.a2;out->a[3]=result.a3;
 return 0; /* Reply words are evidence; core qualifies a0 separately. */
}
static int pcmon_read_block(void *unused,unsigned index,pcm_u32 *out,unsigned bytes)
{
 unsigned word;(void)unused;
 if(index>=PCM_RANGES||bytes!=pcm_ranges[index].bytes||!pcmon_map)return -ERANGE;
 for(word=0;word<bytes/4;word++)out[word]=readl(pcmon_map+pcm_ranges[index].offset+4*word);
 return 0;
}
static pcm_u64 pcmon_now(void *unused){(void)unused;return ktime_get_ns();}
static void pcmon_sleep(void *unused,unsigned ms){(void)unused;msleep(ms);}
static void pcmon_order(void *unused){(void)unused;mb();}
static const struct pcm_io pcmon_io={NULL,pcmon_guard,pcmon_read_reg,pcmon_smc,
 pcmon_read_block,pcmon_now,pcmon_sleep,pcmon_order};
static int pcmon_prepare(void)
{
 struct device_node *spm_node;struct resource resource;struct dentry *entry;int ret;
 if(!pcmon_capture_enable)return 0;
 if(pcmon_node||pcmon_map)return -EALREADY;
 if(!cycle_managed||!cycle_owned||!nv_hs2||
    !post_finished||post_result||!post_ack.verified)return -EPROTO;
 pcmon_node=of_find_compatible_node(NULL,NULL,"mediatek,mddriver");
 if(!pcmon_node)return -ENODEV;
 ret=guard_device(pcmon_node);if(ret)goto fail;
 spm_node=of_find_compatible_node(NULL,NULL,"mediatek,mt6833-modem-power");
 if(!spm_node){ret=-ENODEV;goto fail;}
 pcmon_spm=syscon_regmap_lookup_by_phandle(spm_node,"mediatek,spm");
 {struct device_node *target=of_parse_phandle(spm_node,"mediatek,spm",0);
  ret=target?of_address_to_resource(target,0,&resource):-ENODEV;of_node_put(target);}
 of_node_put(spm_node);
 if(ret)goto fail;
 if(IS_ERR(pcmon_spm)){ret=PTR_ERR(pcmon_spm);pcmon_spm=NULL;goto fail;}
 if(resource.start!=0x10006000||resource_size(&resource)<0x434){ret=-ERANGE;goto fail;}
 /* MT6833 SoC constants (W12 item 6, n102): 0x0d10111c and 0x0d11c000 are on the modem's bus; the AP device tree has no node for them */
 if(region_intersects(0x0d11c000,0x21b0,IORESOURCE_SYSTEM_RAM,IORES_DESC_NONE)!=REGION_DISJOINT||
    region_intersects(0x0d10111c,4,IORESOURCE_SYSTEM_RAM,IORES_DESC_NONE)!=REGION_DISJOINT){ret=-ERANGE;goto fail;}
 pcmon_resource=request_mem_region(0x0d11c000,0x21b0,"a22x-pcmon");
 pcmon_timeout_resource=request_mem_region(0x0d10111c,4,"a22x-pcmon-timeout");
 if(!pcmon_resource||!pcmon_timeout_resource){ret=-EBUSY;goto fail;}
 pcmon_map=ioremap(0x0d11c000,0x21b0);pcmon_timeout=ioremap(0x0d10111c,4);
 pcmon_secure=ioremap(A22X_SECURE_PAIR,8);
 if(!pcmon_map||!pcmon_timeout||!pcmon_secure){ret=-ENOMEM;goto fail;}
 entry=debugfs_create_blob("terminal-pcmon",0400,root,&pcmon_blob);
 if(IS_ERR_OR_NULL(entry)){ret=entry?PTR_ERR(entry):-ENOMEM;goto fail;}
 return 0;
fail:
 pcmon_release_maps();return ret;
}
static void pcmon_after_fault(u64 run_start,u64 last_success,int error,u32 stop,u32 count)
{
 struct pcm_event event;
 if(!pcmon_capture_enable)return;
 /* Require the existing passive fixed-window observer to have completed both
  * equal copies before any new debug control. Keep its bytes and errno intact. */
 if(!pcmon_map||memcmp(terminal_fault_wire,"A22XTF01",8)||
    fc_get32(terminal_fault_wire+20)!=1||fc_get32(terminal_fault_wire+24)!=1||
    fc_get32(terminal_fault_wire+28)||fc_get32(terminal_fault_wire+152)!=3){
  pcmon_state.attempted=1;pcmon_state.error=-ENODATA;pcmon_state.phase=PCM_FINISHED;
  pcmon_state.start=pcmon_state.end=ktime_get_ns();goto encode;
 }
 event=(struct pcm_event){run_start,last_success,get_unaligned_le64(terminal_fault_wire+64),
  readl(ccif_map+16),fs_count,nv_hs2?2U:0U,post_ack.verified,count,stop,error};
 (void)pcm_capture(&pcmon_io,&pcmon_state,&event);
encode:
 (void)pcm_encode(&pcmon_state,pcmon_wire,sizeof(pcmon_wire));
}
