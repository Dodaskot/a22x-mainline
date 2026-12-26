/* SPDX-License-Identifier: GPL-2.0-only */
/* Terminal-only stock BUSMON selector capability. Clock belongs to outer core. */
#include "history_core.h"
static bool busmon_history_enable = true;
module_param(busmon_history_enable,bool,0400);
static struct bh_state busmon_history_state;
static unsigned char busmon_history_wire[BH_WIRE_BYTES];
static struct debugfs_blob_wrapper busmon_history_blob={
 .data=busmon_history_wire,.size=sizeof(busmon_history_wire)};
static int busmon_history_guard(void *unused)
{
 struct bm_detail detail={0};u32 clock;int ret;(void)unused;
 if(!busmon_history_enable||!busmon_capture_enable)return -EPROTO;
 ret=busmon_guard(NULL,BM_FAST,&detail);if(ret)return ret;
 ret=regmap_read_bypassed(busmon_spm,0x430,&clock);if(ret)return ret;
 return (clock&0x11U)==0x11U?0:-EHOSTDOWN;
}
static int busmon_history_control(void *unused,unsigned bank,bh_u32 *out)
{
 (void)unused;
 if(bank>=2||!out||!busmon_map[bank])return -ERANGE;
 *out=readl(busmon_map[bank]+0x408);return 0;
}
static int busmon_history_select(void *unused,unsigned bank,unsigned index,bh_u64 out[4])
{
 struct arm_smccc_res reply;(void)unused;
 if(bank>=2||index>=8||!out||!busmon_history_enable)return -ERANGE;
 arm_smccc_smc(0xc2000505,0,bank+2,index*0x100010U,0,0,0,0,&reply);
 out[0]=reply.a0;out[1]=reply.a1;out[2]=reply.a2;out[3]=reply.a3;
 return 0;
}
static int busmon_history_entry(void *unused,unsigned bank,bh_u32 out[6],unsigned *words)
{
 unsigned i;(void)unused;
 if(bank>=2||!out||!words||!busmon_map[bank])return -ERANGE;
 *words=0;
 for(i=0;i<3;i++){out[i]=readl(busmon_map[bank]+0x830+4*i);++*words;}
 for(i=0;i<3;i++){out[i+3]=readl(busmon_map[bank]+0x860+4*i);++*words;}
 return 0;
}
static const struct bh_io busmon_history_io={NULL,busmon_history_guard,
 busmon_history_control,busmon_history_select,busmon_history_entry,busmon_now,busmon_order};
static int busmon_history_capture(void *unused,bm_u64 start,bm_u64 deadline)
{
 (void)unused;
 if(!busmon_history_enable)return 0;
 return bh_capture(&busmon_history_io,&busmon_history_state,start,deadline,1);
}

