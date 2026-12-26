/* SPDX-License-Identifier: GPL-2.0-only */ static int ee_irq_guard(bool initial)
{
 unsigned int i;u32 pattern=0;bool masked=false,active=false,pending_irq=false;int ret=0;
 struct eg_irq_row rows[3]={0};
 if(initial){++ee_diag.irq_initial_calls;ee_diag.step=EG_IRQ_INITIAL;}
 else{++ee_diag.irq_repeat_calls;ee_diag.step=EG_IRQ_REPEAT;}
 for(i=0;i<3;i++){
  rows[i].irq=irqs[i];
  ret=irq_get_irqchip_state(irqs[i],IRQCHIP_STATE_MASKED,&masked);rows[i].error[0]=ret;if(ret)goto done;
  rows[i].valid|=1;rows[i].flags|=masked?1:0;
  ret=irq_get_irqchip_state(irqs[i],IRQCHIP_STATE_ACTIVE,&active);rows[i].error[1]=ret;if(ret)goto done;
  rows[i].valid|=2;rows[i].flags|=active?2:0;
  ret=irq_get_irqchip_state(irqs[i],IRQCHIP_STATE_PENDING,&pending_irq);rows[i].error[2]=ret;if(ret)goto done;
  rows[i].valid|=4;rows[i].flags|=pending_irq?4:0;
  if(!masked||active){ret=-EBUSY;goto done;}
  if(pending_irq)pattern|=1U<<i;
 }
 /* Stock MT6833/6297 uses DT1 for CCIF data and DT2 for CCIF control/EE.
  * ACK INIT clears control IRQ pending; later control stages can assert it.
  * Preserve the admitted WDT pending state and every masked/active/API gate.
  * Do not call the ordinary fault_check and suppress its error.
  */
 if(initial)ee_irq_pattern=pattern&EG_PENDING_STABLE_MASK;
 else if((pattern&EG_PENDING_STABLE_MASK)!=ee_irq_pattern)ret=-EIO;
done:
 if(initial)memcpy(ee_diag.initial,rows,sizeof(rows));
 else if(!ee_diag.irq_repeat_failed)memcpy(ee_diag.repeat,rows,sizeof(rows));
 if(ret&&!ee_diag.irq_error){ee_diag.irq_error=ret;ee_diag.irq_failed_index=i<3?i:~0U;}
 if(ret&&!initial)ee_diag.irq_repeat_failed=true;
 return eg_fail(&ee_diag,initial?EG_IRQ_INITIAL:EG_IRQ_REPEAT,ret);
}
static int ee_guard(void *unused)
{
 int ret;(void)unused;++ee_guard_calls;
 ee_diag.step=EG_OWNERSHIP;
 lockdep_assert_held(&post_lock);
 if(!cycle_managed||!cycle_owned||!cycle_claim_fn||!cycle_release_fn||
    !ccif_map||!runtime_map||!rings_map||!debug_map||!ee_secure_map||
    !ee_node||!ee_exp_copy_fn||!ccb_diag.owned||ccb_diag.node||ccb_diag.io||ccb_diag.guard_device||
    !ccb_diag.map||!ccb_diag.resource_owned||
    !ccb_diag.finalized||ccb_diag.begin_error||ccb_diag.tx.error||
    !ready_started||!ready_finished||
    (ready_error!=-EIO&&ready_error!=-EPROTO)||ready_stop||
    (ready_error==-EPROTO&&(ready_pending&~0x17fU)!=EE_INIT)||
    !ready_count||!post_finished||post_result||!post_ack.verified||result||
    strcmp(stage,"hs2")||!nv_hs2)return eg_fail(&ee_diag,EG_OWNERSHIP,-EPROTO);
 ee_diag.step=EG_DEVICE;++ee_diag.device_attempts;
 ret=guard_device(ee_node);
 if(ret){if(!ee_diag.device_error){ee_diag.device_error=ret;ee_diag.device_error_guard_call=ee_guard_calls;}return eg_fail(&ee_diag,EG_DEVICE,ret);}
 ret=ee_irq_guard(false);if(ret)return ret;
 ee_diag.step=EG_RUNTIME;
 if(readl(ee_secure_map)!=a22x_mem.nc_secure_md||readl(ee_secure_map+4)!=a22x_mem.nc_secure_size||
    readl(ccif_map+0x2f8)!=FC_MD_BASE||readl(ccif_map+0x2fc)!=FC_MDSS_SIZE)return eg_fail(&ee_diag,EG_RUNTIME,-EPROTO);
 rmb();memcpy_fromio(ee_runtime_check,runtime_map,sizeof(ee_runtime_check));rmb();
 if(memcmp(ee_runtime_check,ap,sizeof(ap)))return eg_fail(&ee_diag,EG_RUNTIME,-ESTALE);
 return 0;
}
