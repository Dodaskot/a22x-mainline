/* SPDX-License-Identifier: GPL-2.0-only */ /* Generic Q0 control/system dispatcher and exception overview reporting,
 * adapted from Titan 2 mtk_ccci_ctl.c, mtk_ccci_hif.c, and mtk_ccci_ee.c. */
#ifdef __KERNEL__
#include "q0_ctl.h"
static bool svc_timing_enabled(void);
static bool ccism0_is_active(void);
static struct s0_state system0_live;
static struct q0_state q0_live;
static struct debugfs_blob_wrapper system0_blob={.data=system0_live.wire,.size=S0_WIRE};
static u32 system0_enabled,q0_enabled;
static char ee_report_text[Q0_EE_REPORT_MAX];
static u32 ee_report_odd,ee_report_err;
static char ee_report_when[24];
static u8 ee_mdss_scratch[0x800];
static u32 system0_read(void*c,u32 a,u32 off)
{(void)c;return readl((a==S0_RING?rings_map:ccif_map)+off);}
static void system0_write(void*c,u32 a,u32 off,u32 value)
{(void)c;writel(value,(a==S0_RING?rings_map:ccif_map)+off);}
static void system0_copy_in(void*c,u32 off,void*d,size_t n)
{(void)c;memcpy_fromio(d,rings_map+off,n);}
static void system0_copy_out(void*c,u32 off,const void*d,size_t n)
{(void)c;memcpy_toio(rings_map+off,d,n);}
static void system0_order(void*c){(void)c;mb();}
static u64 system0_clock(void*c){(void)c;return ktime_get_ns();}
static const struct s0_io system0_io={NULL,system0_read,system0_write,system0_copy_in,system0_copy_out,system0_order,fault_check,system0_clock};
static int q0_status_show(struct seq_file *m,void *unused)
{
 seq_printf(m,"enabled=%u prepared=%u rx=%u tx=%u md_read=%u rx_write=%u pending=0x%x busy=0x%x frames=%u sys_110=%u sys_110_drained=%u sys_echo=%u sys_other=%u ch4=%u status=%u ctl_other=%u other=%u tx_sent=%u tx_coalesced=%u acks=%u seq_ctl=%u seq_sys=%u tx_q=%u last_ch=%u last_msg=0x%x last_resv=0x%x last_size=%u ee=%u ee_ctl=0x%x ee_rec_ok=%u ee_pass=%u error=%d rx_held=%u\n",
  q0_enabled,q0_live.prepared,q0_live.rx,q0_live.tx,q0_live.md_read,q0_live.rx_write,
  q0_live.pending_last,q0_live.busy_last,q0_live.frames,q0_live.sys_110,q0_live.sys_110_drained,
  q0_live.sys_echo,q0_live.sys_other,q0_live.ch4_count,q0_live.status_count,q0_live.ctl_other,
  q0_live.other_count,q0_live.tx_sent,q0_live.tx_coalesced,q0_live.acks,q0_live.seq_ctl,
  q0_live.seq_sys,q0_live.tx_q_count,q0_live.last_ch,q0_live.last_msg,q0_live.last_resv,
  q0_live.last_size,q0_live.exception,q0_live.ee_ctl_seen,q0_live.ee_rec_ok,q0_live.ee_pass,
  q0_live.error,q0_live.rx_held);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(q0_status);
static int ee_report_show(struct seq_file *m,void *unused)
{
 const char *rep=ee_report_text[0]?ee_report_text:q0_live.ee_report;
 if(!rep[0]&&!ee_report_odd&&!q0_live.exception&&!q0_live.ee_ctl_seen&&!ee_report_err){
  seq_puts(m,"none\n");
  return 0;
 }
 seq_printf(m,"when=%s error=%d odd=0x%x ctl=0x%x rec_ok=%u pass=%u\n%s",
  ee_report_when[0]?ee_report_when:"-",ee_report_err,ee_report_odd,
  q0_live.ee_ctl_seen,q0_live.ee_rec_ok,q0_live.ee_pass,rep[0]?rep:"no valid overview\n");
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(ee_report);
static void ee_report_debugfs(struct dentry *dir)
{
 if(!IS_ERR_OR_NULL(dir))debugfs_create_file("ee-report",0400,dir,NULL,&ee_report_fops);
}
static void a22x_ee_report_from_pkt(const void *buf,size_t len,const char *from)
{
 (void)a22x_ee_parse_overview(buf,len,from,ee_report_text,sizeof(ee_report_text));
}
static void a22x_ee_report_capture(const char *when,int err,u32 odd)
{
 strscpy(ee_report_when,when?when:"-",sizeof(ee_report_when));
 ee_report_err=err;
 ee_report_odd=odd;
 if(q0_live.ee_report[0]){
  strscpy(ee_report_text,q0_live.ee_report,sizeof(ee_report_text));
 }else if(!ee_report_text[0]&&debug_map){
  rmb();memcpy_fromio(ee_mdss_scratch,debug_map+FC_MDSS_OFFSET,sizeof(ee_mdss_scratch));rmb();
  (void)a22x_ee_parse_overview(ee_mdss_scratch,sizeof(ee_mdss_scratch),"MDSS_DBG",ee_report_text,sizeof(ee_report_text));
 }
 pr_err("a22x_ccci: exception (%s, err=%d, odd=0x%x, ctl=0x%x): %s",
  ee_report_when,err,odd,q0_live.ee_ctl_seen,ee_report_text[0]?ee_report_text:"no valid overview\n");
}
static int system0_preload(void)
{
 struct dentry*entry;
 if(!svc_timing_enabled())return 0;
 if(system0_enabled)return -EALREADY;
 s0_init(&system0_live);
 a22x_q0_init(&q0_live);
 entry=debugfs_create_blob("ready-system0",0400,root,&system0_blob);
 if(IS_ERR_OR_NULL(entry))return entry?PTR_ERR(entry):-ENOMEM;
 entry=debugfs_create_file("q0-status",0400,root,NULL,&q0_status_fops);
 if(IS_ERR_OR_NULL(entry))return entry?PTR_ERR(entry):-ENOMEM;
 system0_enabled=1;q0_enabled=1;return 0;
}
static int system0_prepare(void)
{
 int ret;
 if(!system0_enabled)return 0;
 if(q0_enabled){
  ret=a22x_q0_prepare(&system0_io,&q0_live,A22X_READY_CCIF_MASK());
  if(ret){system0_live.error=ret;system0_live.phase=S0_FAILED;s0_encode(&system0_live);return ret;}
  system0_live.prepared=1;system0_live.phase=S0_ARMED;s0_encode(&system0_live);
  return 0;
 }
 return s0_prepare(&system0_io,&system0_live,A22X_READY_CCIF_MASK());
}
static int system0_tick(void)
{
 int ret;
 if(!system0_enabled)return 0;
 if(ccism0_is_active())return 0;
 if(q0_enabled){
  ret=a22x_q0_tick(&system0_io,&q0_live,A22X_READY_CCIF_MASK());
  if(ret){system0_live.error=ret;system0_live.phase=S0_FAILED;s0_encode(&system0_live);return ret;}
  if(q0_live.sys_110_drained){system0_live.drained=1;system0_live.phase=S0_DRAINED;}
  else if(q0_live.sys_110_seen){system0_live.published=1;system0_live.phase=S0_COMMITTED;}
  s0_encode(&system0_live);
  return 0;
 }
 return s0_tick(&system0_io,&system0_live,A22X_READY_CCIF_MASK());
}
#else
/* FS-only host harnesses do not own Q0; its actual model/IO is tested apart. */
static void ee_report_debugfs(struct dentry *dir){(void)dir;}
static void a22x_ee_report_capture(const char *when,int err,u32 odd){(void)when;(void)err;(void)odd;}
static int system0_preload(void){return 0;}
static int system0_prepare(void){return 0;}
static int system0_tick(void){return 0;}
#endif
