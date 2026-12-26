/* SPDX-License-Identifier: GPL-2.0-only */ /* T03 CCISM continuation of the serialized Q0 service (see ccism0.h). Enabled
 * only with the native continuity profile. The SCP side is reached solely
 * through the optional provider contract a22x_scp_svc_api.h; without a running
 * provider the stock precondition for 0x119 is false and Q0 is left untouched.
 * No GPIO, voltage or private MD-memory access is added: the only new mapping
 * is the AP view of the declared CCISM smem region. */
#ifdef __KERNEL__
#include "ccism0.h"
#include "ccism_profile.h"
#include "a22x_scp_svc_api.h"
static struct c0_state ccism0_live;
static struct debugfs_blob_wrapper ccism0_blob={.data=ccism0_live.wire,.size=C0_WIRE};
static void __iomem *ccism0_map;
static u32 ccism0_enabled;
static int (*ccism0_post_fn)(u32,u32);
static int (*ccism0_view_fn)(struct a22x_scp_svc_view*);
static void ccism0_bind(void)
{
 /* Both references pin the provider module until this module unmaps. */
 if(!ccism0_view_fn)ccism0_view_fn=symbol_get(a22x_scp_svc_apccci_view);
 if(ccism0_view_fn&&!ccism0_post_fn)ccism0_post_fn=symbol_get(a22x_scp_svc_apccci_post);
}
static int ccism0_zero(void*c)
{
 u32 off;(void)c;
 if(!ccism0_map)return -ENODEV;
 memset_io(ccism0_map,0,A22X_CCISM_BYTES);mb();
 for(off=0;off<A22X_CCISM_BYTES;off+=4)if(readl(ccism0_map+off))return -EIO;
 return 0;
}
static int ccism0_scp_post(void*c,u32 op,u32 data)
{
 (void)c;ccism0_bind();
 return ccism0_post_fn?ccism0_post_fn(op,data):-ENODEV;
}
static void ccism0_scp_view(void*c,struct c0_scp_view*out)
{
 struct a22x_scp_svc_view v;
 (void)c;memset(out,0,sizeof(*out));ccism0_bind();
 if(!ccism0_view_fn||!ccism0_post_fn||ccism0_view_fn(&v)||v.version!=A22X_SCP_SVC_VERSION)return;
 out->valid=1;out->running=v.running;out->ipi_ready=v.ipi_ready;out->posted=v.posted;out->started=v.started;
 out->done=v.done;out->last_rc=v.last_rc;out->last_op=v.last_op;out->last_data=v.last_data;out->rx7_count=v.rx7_count;
 out->scp_state_count=v.scp_state_count;out->scp_state=v.scp_state;out->last_rx7[0]=v.last_rx7[0];out->last_rx7[1]=v.last_rx7[1];
 out->release_ns=v.release_ns;out->ready_ns=v.ready_ns;out->ipi_ready_ns=v.ipi_ready_ns;out->last_post_ns=v.last_post_ns;
 out->last_set_ns=v.last_set_ns;out->last_done_ns=v.last_done_ns;out->last_rx7_ns=v.last_rx7_ns;
}
static struct c0_ops ccism0_ops={NULL,0,A22X_CCISM_BYTES,ccism0_zero,ccism0_scp_post,ccism0_scp_view};
static int ccism0_preload(void)
{
 struct dentry*entry;
 if(!svc_timing_enabled())return 0;
 if(!a22x_mem.valid)return -ENODATA;
 if(ccism0_enabled)return -EALREADY;
 ccism0_ops.ap_phys=A22X_CCISM_AP_PHYS;
 ccism0_map=ioremap_wc(A22X_CCISM_AP_PHYS,A22X_CCISM_BYTES);
 if(!ccism0_map)return -ENOMEM;
 c0_init(&ccism0_live,&ccism0_ops);
 entry=debugfs_create_blob("ready-ccism0",0400,root,&ccism0_blob);
 if(IS_ERR_OR_NULL(entry)){iounmap(ccism0_map);ccism0_map=NULL;return entry?PTR_ERR(entry):-ENOMEM;}
 ccism0_enabled=1;return 0;
}
static void ccism0_tick(void)
{
 if(!ccism0_enabled)return;
 c0_tick(&system0_io,&ccism0_ops,&ccism0_live,A22X_READY_CCIF_MASK(),system0_live.phase);
}
static bool ccism0_is_active(void)
{
 return ccism0_enabled&&ccism0_live.phase==C0_ACTIVE;
}
static void ccism0_release(void)
{
 ccism0_enabled=0;
 if(ccism0_post_fn){symbol_put(a22x_scp_svc_apccci_post);ccism0_post_fn=NULL;}
 if(ccism0_view_fn){symbol_put(a22x_scp_svc_apccci_view);ccism0_view_fn=NULL;}
 if(ccism0_map){iounmap(ccism0_map);ccism0_map=NULL;}
}
#else
static int ccism0_preload(void){return 0;}
static void ccism0_tick(void){}
static bool ccism0_is_active(void){return false;}
static void ccism0_release(void){}
#endif
