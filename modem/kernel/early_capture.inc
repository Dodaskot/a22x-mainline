/* SPDX-License-Identifier: GPL-2.0-only */ /* Passive failure evidence for the opt-in continuation before READY starts.
 * Include after svc_* declarations and terminal_runtime.inc. The caller owns
 * post_lock. terminal_prepare was performed once before runtime publication.
 * Only the existing qualified fixed mappings/read callbacks are used. */
static u32 svc_pre_ready_failure,svc_early_fault_complete,svc_early_rings_complete;
static int svc_early_capture_error,svc_early_fault_error,svc_early_rings_error;
static u64 svc_early_capture_begin,svc_early_capture_end;
static void svc_capture_pre_ready_failure(int error)
{
 u32 pending,rx,tx;
 if(!service_continuity_enable||!error||ready_started||svc_pre_ready_failure)return;
 lockdep_assert_held(&post_lock);
 svc_pre_ready_failure=1;svc_early_capture_begin=ktime_get_ns();
 /* An admission failure remains distinct from a completed passive capture.
  * Never call fault_check here: an actual exception is what we must preserve. */
 if(error>=0||!svc_prepared||!svc_terminal_armed||!cycle_owned||result||
    strcmp(stage,"hs2")||!nv_hs2||
    !svc_hs2_ns||svc_hs2_ns>svc_early_capture_begin||
    !debug_map||!rings_map||!ccif_map||IS_ERR_OR_NULL(terminal_entry)||
    IS_ERR_OR_NULL(terminal_fault_entry)||fc_get32(terminal_fault_wire+24)){
  svc_early_capture_error=-EPROTO;goto done;
 }
 pending=readl(ccif_map+16);
 rx=readl(rings_map+A22X_FS_RING_OFFSET+8);
 tx=readl(rings_map+A22X_FS_RING_OFFSET+24);
 /* Preserve fault bytes first. No PCMon/BUSMON/EE operation is admitted here.
  * Count and last_success remain0: this is not a READY execution receipt. */
 terminal_fault_capture(svc_hs2_ns,0,error,0,0,pending,rx,tx);
 svc_early_fault_error=-(int)fc_get32(terminal_fault_wire+28);
 svc_early_fault_complete=fc_get32(terminal_fault_wire+20);
 svc_early_rings_error=tp_capture(&terminal_io,terminal_wire,sizeof(terminal_wire),svc_hs2_ns,0);
 svc_early_rings_complete=tp_get32(terminal_wire+20);
 svc_early_capture_error=svc_early_fault_error?svc_early_fault_error:svc_early_rings_error;
done:
 svc_early_capture_end=ktime_get_ns();
}
