/* SPDX-License-Identifier: GPL-2.0-only */ /* Queue1 service accompanies READY FS. No SIPC/DIRC response synthesis. */
#ifdef __KERNEL__
#include <linux/of.h>
#include "q1_model.h"
#include "ims_media_observer.h"
static struct ims_media_observer q1_media_trace;
static struct q1_state q1_live;
static u32 q1_values[7];
static u8 q1_snapshot[A22X_RING_SIZE(A22X_RPC_RING_NO)],q1_packet[128],q1_frame[144];
/* Where the passive notification reader (q1_scan) stands. It starts where the board-request service left the RX
 * cursor at the end of the start (q1_prepare), the first frame the modem writes after it. */
static u32 q1_scan_at;
static struct debugfs_blob_wrapper q1_blob={.data=q1_live.wire,.size=Q1_WIRE};
static u32 q1_read(void*c,enum a22x_rpc_area a,u32 o){(void)c;return readl((a==A22X_RPC_RING?rings_map+A22X_RING_OFF(A22X_RPC_RING_NO):ccif_map)+o);}
static void q1_write_io(void*c,enum a22x_rpc_area a,u32 o,u32 v){(void)c;writel(v,(a==A22X_RPC_RING?rings_map+A22X_RING_OFF(A22X_RPC_RING_NO):ccif_map)+o);}
static void q1_copy_in(void*c,u32 o,void*d,size_t n){(void)c;memcpy_fromio(d,rings_map+A22X_RING_OFF(A22X_RPC_RING_NO)+o,n);}
static void q1_copy_out(void*c,u32 o,const void*d,size_t n){(void)c;memcpy_toio(rings_map+A22X_RING_OFF(A22X_RPC_RING_NO)+o,d,n);}
static void q1_order(void*c){(void)c;mb();}
static const struct a22x_rpc_io q1_io={NULL,q1_read,q1_write_io,q1_copy_in,q1_copy_out,q1_order,fault_check};
#include "sim_pin_runtime.inc"
static void uicc_observe_terminal(const u8 *ring,u32 rd,u32 wr);
#include "sim_card_runtime.inc"
#include "uicc_runtime.inc"
#include "q1_atr_runtime.inc"
static u32 c26_commits_snapshot(void);
#include "q1_lockpolicy_runtime.inc"
#include "q1_rx_runtime.inc"
static void d17_reset(void);
static void d17_head_reset(void);
static void d17_head_step(unsigned int index);
static int q1_prepare(void)
{
 struct device_node*node;struct dentry*entry;u32 v[2],pol;int ret;
 d17_head_reset();
 q1_init(&q1_live);memset(&q1_lock_live,0,sizeof(q1_lock_live));q1_lock_store();
 memset(&uicc_live,0,sizeof(uicc_live));uicc_attempted=0;uicc_report(0);
 memset(&sim_card_live,0,sizeof(sim_card_live));
 memset(&sim_pin_live,0,sizeof(sim_pin_live));
 d17_reset();
 node=of_find_node_by_name(NULL,"md1_sim1_hot_plug_eint");if(!node)return -ENODEV;
 ret=of_property_read_u32_array(node,"interrupts",v,2);if(ret)goto done;
 q1_values[0]=v[0];pol=v[1];
 q1_values[2]=(pol&5)?1:0;q1_values[3]=(pol&3)?1:0;
 ret=of_property_read_u32_array(node,"debounce",v,2);if(ret)goto done;q1_values[1]=v[1]/1000;
 ret=of_property_read_u32_array(node,"sockettype",v,2);if(ret)goto done;q1_values[4]=v[1];
 ret=of_property_read_u32_array(node,"dedicated",v,2);if(ret)goto done;q1_values[5]=v[1];
 ret=of_property_read_u32_array(node,"src_pin",v,2);if(ret)goto done;q1_values[6]=v[1];
 if(memcmp(q1_values,a22x_sim1_values,sizeof(q1_values)))ret=-EOPNOTSUPP;
 done:of_node_put(node);if(ret)return ret;
 /* Match the already qualified guard_gpio_mapping MD-view metadata. No pin read. */
 node=of_find_compatible_node(NULL,NULL,"mediatek,gpio_usage_mapping");if(!node)return -ENODEV;
 {u32 cells[3],phandle=0;
  for(unsigned i=0;i<A22X_MD_GPIO_COUNT;i++){
   const char*name=a22x_md_gpios[i].name;
   if(of_property_count_u32_elems(node,name)!=3||of_property_read_u32_array(node,name,cells,3)||cells[1]!=a22x_md_gpios[i].pin||cells[2]||(i&&cells[0]!=phandle)){of_node_put(node);return -EOPNOTSUPP;}
   phandle=cells[0];
  }
 }
 of_node_put(node);
 for(unsigned i=0;i<7;i++)q1_put(q1_live.wire+32+4*i,q1_values[i]);
 if(q1_read(NULL,A22X_RPC_RING,8)!=a22x_hs2_q1_rx||q1_read(NULL,A22X_RPC_RING,20)!=a22x_hs2_q1_tx||q1_read(NULL,A22X_RPC_RING,24)!=a22x_hs2_q1_tx)return -EPROTO;
 q1_scan_at=a22x_hs2_q1_rx;
 entry=debugfs_create_file("sim-atr",0400,root,NULL,&c28_status_fops);
 if(IS_ERR_OR_NULL(entry))return entry?PTR_ERR(entry):-ENOMEM;
 entry=debugfs_create_file("sim-atr-window",0400,root,NULL,&c28_window_fops);
 if(IS_ERR_OR_NULL(entry))return entry?PTR_ERR(entry):-ENOMEM;
 entry=debugfs_create_file("sim-uicc-file",0400,root,NULL,&sim_uicc_file_fops);
 if(IS_ERR_OR_NULL(entry))return entry?PTR_ERR(entry):-ENOMEM;
 entry=debugfs_create_file("sim-card-presence",0400,root,NULL,&sim_card_presence_fops);
 if(IS_ERR_OR_NULL(entry))return entry?PTR_ERR(entry):-ENOMEM;
 entry=debugfs_create_file("sim-card-status",0400,root,NULL,&sim_pin_status_fops);
 if(IS_ERR_OR_NULL(entry))return entry?PTR_ERR(entry):-ENOMEM;
 entry=debugfs_create_file("sim-lockpolicy-window",0400,root,NULL,&q1_lock_window_fops);
 if(IS_ERR_OR_NULL(entry))return entry?PTR_ERR(entry):-ENOMEM;
 entry=debugfs_create_blob("ready-q1",0400,root,&q1_blob);if(IS_ERR_OR_NULL(entry))return entry?PTR_ERR(entry):-ENOMEM;
 return 0;
}
/* Timed AP script. Each entry is one SIPC frame that stock Android RIL sends on IPC0 (bytes taken from the stock
 * traces), published a fixed time after the first queue-1 tick and independent of the RX owner (unknown
 * notifications may already have stopped RX consumption). Replies stay in the RX ring for the terminal capture.
 *  1. IPC_PWR_PHONE_STATE EXEC, data 02 02 (NORMAL) - as when Android leaves flight mode; sent after SIM
 *     initialisation in LPM has finished.
 *  2. IPC_SMS_DEVICE_READY SET, no data - the only SET/EXEC that RIL sends in both stock flows (boot and
 *     flight-mode exit) between SIM initialisation and the modem's 0f36 / 0838[21 01] notifications that
 *     precede registration. */
#define Q1_AP_SCRIPT 40U
/*  0. The static boot configuration frames that RIL sends at SIPC start (ap_script_data.h), here at 14 s. */
#include "ap_script_data.h"
static u8 q1_ap_frame[1056],q1_ap_check[1056];
/* RX ring write-cursor progress: when each modem message arrived, independent of RX consumption. */
#define Q1_WR_LOG 128U
static u32 q1_wr_at[Q1_WR_LOG],q1_wr_ms[Q1_WR_LOG],q1_wr_n,q1_wr_last;
static u64 q1_ap_first_ns,q1_sat_scan_ns;static u32 q1_ap_next,q1_sat_done,q1_ap_profile_done;
/* A long session fills the 128 evidence records: the last eight are then reused, service goes on. */
static u32 q1_recycled;
static void q1_room(void){if(q1_live.count>=Q1_MAX-2){q1_live.count=Q1_MAX-10;q1_recycled+=8;}}
/* IPC1 owns independent counters. q1_cap_plan already used both zeroes
 * for its first capability request. The only post-capability writer is
 * q1_ap_publish. Keep the port closed until the matching response commits.
 * Uncertain publication must not reuse a possibly consumed pair. */
static u32 q1_ipc1_tx_next=1,q1_ipc1_master_next=1,q1_ipc1_sent;
static bool q1_ipc1_uncertain;
static bool q1_ipc1_available(void)
{
 return READ_ONCE(q1_live.cap.ipc1_phase)==Q1_CAP_DONE &&
        !READ_ONCE(q1_live.blocked) && !READ_ONCE(q1_ipc1_uncertain);
}
#include "voice_pref_observer.h"
static struct voice_pref_tracker q1_voice_pref;
static DEFINE_SPINLOCK(q1_voice_lock);
#include "ims_equipment.h"
static struct ims_me q1_me;
static DEFINE_SPINLOCK(q1_me_lock);
#include <linux/seq_file.h>
#include "d17_pdn_path.h"
/* Home-network receipt is metadata only. Both observations are required. */
#include "d17_home.h"
#include "mode_window.h"
static struct a22x_mode_ticket mode_ticket;
static u32 mode_wait_ticks, mode_drops, mode_late, home_late;
static u32 mode_reallocated[2], mode_exhausted[2], mode_rolled[2];
static bool n86_number(unsigned int lane, u8 *number);
static enum mode_admission n86_admit(unsigned int lane);
static bool n86_begin(const u8 *frame, u32 size, unsigned int lane);
static void n86_done(unsigned int lane, u8 seq, u8 sub);
static void n86_rx(const u8 *p, u32 n, u32 word);
static void ims1_session_rx(const u8 *p, u32 n, u32 word);
static void pdn_primary_status(u32 value, u32 cursor);
static void d18_resume_commit(u32 cursor, const u8 *p, u32 n, u32 word);
static void ims2_session_rx(const u8 *p, u32 n, u32 word);
static void dds_published(const struct q1_ap_step *st);
static void dds_committed(const u8 *p, u32 n, u32 word);
static DEFINE_SPINLOCK(d17_home_lock);
static struct home_request d17_home[2];
static unsigned int home_last_failure[2];
static bool d17_home_begin(unsigned int lane, unsigned int id, int is_get);
static void d17_home_done(unsigned int lane, unsigned int id);
static void d17_home_rx(unsigned int at, unsigned int word, unsigned int n,
			unsigned int master, unsigned int reply, unsigned int type,
			unsigned int side, unsigned int index);
static int q1_ap_publish(const struct q1_ap_step*st,u64 now)
{
 u8 *frame=q1_ap_frame,*check=q1_ap_check,*r;u32 end,busy,mark,size,extent;struct q1_state*s=&q1_live;
 bool pref_get,me_get,home_get;
 /* Consume an already queued request without publishing it if the
  * second port stopped between acceptance and this serialized tick. */
 if(st->ipc1 && !q1_ipc1_available())return 1;
 q1_room();size=16+7+st->data_len;extent=(size+23)&~7U;
 if(extent>sizeof(q1_ap_frame))return 0;
 if(s->count>=Q1_MAX||(s->tx&7)||s->tx>=Q1_TX)return 0;
 /* The modem must have drained every earlier AP frame; the TX cursor must still be ours. */
 if(q1_read(NULL,A22X_RPC_RING,24)!=s->tx||q1_read(NULL,A22X_RPC_RING,20)!=s->tx)return 0;
 if(fault_check(NULL))return 0;
 d17d_ap(st->ipc1,st->main,st->sub,0);
 end=(s->tx+extent)%Q1_TX;memset(frame,0,extent);
 q1_put(frame,0xaabbaabb);q1_put(frame+4,size);
 q1_put(frame+12,size);q1_put(frame+16,(st->ipc1?196U:194U)|0x80000000U|(((st->ipc1?q1_ipc1_tx_next:s->cap.tx_next)&32767)<<16));
 frame[24]=(u8)(7+st->data_len);frame[25]=(u8)((7+st->data_len)>>8);frame[26]=(u8)(st->ipc1?q1_ipc1_master_next:s->cap.master_next);
 if(mode_command(st->main,st->sub) && !n86_number(st->ipc1,frame+26))return 1;
 frame[28]=st->main;frame[29]=st->sub;frame[30]=st->type;
 if(st->data_len)memcpy(frame+31,st->data,st->data_len);
 q1_put(frame+extent-8,0xccddeeff);q1_put(frame+extent-4,0xccddeeff);
 q1_ring(&q1_io,1,32+Q1_RX,Q1_TX,s->tx,frame,extent);mb();
 q1_ring(&q1_io,0,32+Q1_RX,Q1_TX,s->tx,check,extent);
 if(memcmp(frame,check,extent))return 1;   /* 1: never attempted twice */
 home_get=st->main==10 && st->sub==2 && st->type==2 && !st->data_len;
 /* A frame in staging is not visible until the TX cursor advances. If RX
  * changed during readback, consume the request once, without publication. */
 if(home_get && !d17_home_begin(st->ipc1,frame[26],1)){
  WRITE_ONCE(home_late,home_late+1);
  return 1;
 }
 if(!n86_begin(frame, size, st->ipc1)){
  WRITE_ONCE(mode_late,mode_late+1);
  return 1;
 }
 if(!home_get && st->ipc1<=1 && READ_ONCE(d17_home[st->ipc1].phase)!=HOME_IDLE &&
    READ_ONCE(d17_home[st->ipc1].tx)==frame[26])
  d17_home_begin(st->ipc1,frame[26],0);
 me_get=ims_me_query(frame,size);
 if(me_get){
  bool empty=s->cap.phase==Q1_CAP_DONE && q1_read(NULL,A22X_RPC_RING,12)==s->rx;
  spin_lock(&q1_me_lock);
  ims_me_start(&q1_me,frame[26],empty,s->cap.owner_epoch,ktime_get_boottime_ns());
  spin_unlock(&q1_me_lock);
 }
 pref_get=voice_pref_get(frame,size);
 if(pref_get){
  bool empty=s->cap.phase==Q1_CAP_DONE && q1_read(NULL,A22X_RPC_RING,12)==s->rx;
  spin_lock(&q1_voice_lock);
  voice_pref_start(&q1_voice_pref,frame[26],empty,s->cap.owner_epoch,ktime_get_boottime_ns());
  spin_unlock(&q1_voice_lock);
 }
 if(st->ipc1)WRITE_ONCE(q1_ipc1_uncertain,true);
 q1_write_io(NULL,A22X_RPC_RING,24,end);mb();
 if(q1_read(NULL,A22X_RPC_RING,24)!=end)return 1;
 busy=q1_read(NULL,A22X_RPC_CCIF,4);
 if(busy&~A22X_READY_CCIF_MASK())return 1;
 if(!(busy&2)){q1_write_io(NULL,A22X_RPC_CCIF,4,2);q1_write_io(NULL,A22X_RPC_CCIF,12,1);mark=1;}else mark=2;
 r=s->wire+64+s->count*Q1_RECORD;
 memset(r,0,Q1_RECORD);q1_put(r,s->rx);q1_put(r+4,s->rx);
 q1_put(r+8,s->tx);q1_put(r+12,end);q1_put(r+20,size);q1_put(r+24,Q1_AP_SCRIPT);
 q1_put(r+28,2);q1_put(r+32,s->sequence);q1_put(r+36,mark);
 put_unaligned_le64(now-q1_ap_first_ns,r+40);
 memcpy(r+192,frame+8,min_t(u32,size,24)); /* CCCI and SIPC header only */
 d17d_ap(st->ipc1,st->main,st->sub,1);
 if (ims_media_tx(&q1_media_trace, st->ipc1, frame[26], st->main, st->sub, st->type))
  pr_info_ratelimited("a22x_ims_media tx=%u\n", (unsigned int)st->ipc1 + 1U);
 if(home_get)d17_home_done(st->ipc1,frame[26]);
 if(st->main == 8)n86_done(st->ipc1, frame[26], st->sub);
 /* q1 is the sole writer. Watch for an intervening reuse of this IPC0 number. */
 if(me_get || (!st->ipc1 && READ_ONCE(q1_me.events.last.phase)==VP_WAIT && q1_me.events.last.seq==frame[26])){
  spin_lock(&q1_me_lock);
  voice_pref_published(&q1_me.events.last,frame[26],me_get);
  spin_unlock(&q1_me_lock);
 }
 if(pref_get || (!st->ipc1 && q1_voice_pref.last.phase==VP_WAIT && q1_voice_pref.last.seq==frame[26])){
  spin_lock(&q1_voice_lock);
  voice_pref_published(&q1_voice_pref.last,frame[26],pref_get);
  spin_unlock(&q1_voice_lock);
 }
 if(st->ipc1){
  /* The 13 validated wire streams roll SIPC 254 to 0; 255 is skipped. */
  q1_ipc1_master_next=frame[26]==254?0:(u32)frame[26]+1;
  if(!q1_ipc1_master_next)WRITE_ONCE(mode_rolled[1],mode_rolled[1]+1);
  q1_ipc1_tx_next=(q1_ipc1_tx_next+1)&32767;
  q1_ipc1_sent++;
  WRITE_ONCE(q1_ipc1_uncertain,false);
 }
 else{
  s->cap.master_next=((u32)frame[26]+1)&255;
  if(!s->cap.master_next)WRITE_ONCE(mode_rolled[0],mode_rolled[0]+1);
  s->cap.tx_next=(s->cap.tx_next+1)&32767;
 }
 s->tx=end;s->count++;q1_put(s->wire+12,s->count);q1_put(s->wire+16,s->rx);q1_put(s->wire+20,s->tx);q1_put(s->wire+24,s->sequence);
 dds_published(st);
 return 1;
}
/* SAT: the SIM's first proactive command is SET UP EVENT LIST, command details 01 05 00. Stock RIL answers it with
 * one 0e03 frame (513 data bytes) that is identical in all 15 stock traces: TERMINAL RESPONSE with the same command
 * details, devices 82 81 and result 00. Only that exact command, unconsumed in the RX ring, is answered. */
static const u8 q1_sat_head[]={0xd0,0x0d,0x81,0x03,0x01,0x05,0x00,0x82,0x02,0x81,0x82};
static const u8 q1_sat_reply[513]={0x0c,0x81,0x03,0x01,0x05,0x00,0x82,0x02,0x82,0x81,0x83,0x01,0x00};
static const struct q1_ap_step q1_sat_step={0,0x0e,0x03,2,sizeof(q1_sat_reply),q1_sat_reply};
static u32 q1_sat_seen;
static int q1_sat_pending(void){return q1_sat_seen!=0;}
/* The second SIM sends the same commands on its own port, and stock answers them there. Without an answer the modem
 * did not register SIM2 before its radio was restarted. Only SET UP EVENT LIST and SET UP MENU, whose whole answer is
 * "done". The command details are copied. Never blocks: without a free port the next pass tries again. */
#define Q1_SAT2_MAX 6U
static u8 q1_sat2_cmd[3],q1_sat2_reply[513];static u32 q1_sat2_wait,q1_sat2_n,q1_sat2_ms;
static bool q1_sat2_match(const u8 *h,u32 n)
{
 u8 len=h[34];
 return n==281&&h[28]==0x0e&&h[29]==3&&h[30]==1&&!h[32]&&h[31]==len+2U&&len>=11&&len<0x80&&h[33]==0xd0&&
        h[35]==0x81&&h[36]==3&&(h[38]==0x05||h[38]==0x25)&&!h[39]&&h[40]==0x82&&h[41]==2&&h[42]==0x81&&h[43]==0x82;
}
static void q1_sat2_tick(u64 now)
{
 static struct q1_ap_step st={0,0x0e,0x03,2,sizeof(q1_sat2_reply),q1_sat2_reply,1};u8 *r=q1_sat2_reply;u32 sent=q1_ipc1_sent;
 if(!READ_ONCE(q1_sat2_wait)||q1_sat2_n>=Q1_SAT2_MAX||!q1_ipc1_available())return;
 memset(r,0,sizeof(q1_sat2_reply));r[0]=0x0c;r[1]=0x81;r[2]=3;memcpy(r+3,q1_sat2_cmd,3);
 r[6]=q1_sat2_cmd[1]==0x05?0x82:0x02;r[7]=2;r[8]=0x82;r[9]=0x81;r[10]=0x83;r[11]=1;
 if(q1_ap_publish(&st,now)&&q1_ipc1_sent==sent+1U){WRITE_ONCE(q1_sat2_wait,0);q1_sat2_n++;q1_sat2_ms=(u32)div_u64(now-q1_ap_first_ns,1000000);}
}
/* Passive reader of modem notifications still in the RX ring (headers and first data bytes only); it never moves the
 * RX cursor. It follows IPC_NET_REGIST, reads the SMSC once (GET SMSC 040a) and hands incoming SMS to the inbox. */
#include "ims_v4.h"
static u32 ims2_closed;	/* CID 6 of SIM2 was closed since its last configuration */
static void pdn_config(const u8 *d,u32 flags,const u8 *v4);static void ims_config(const u8 *ll,const u8 *p1,const u8 *p2);static void ims2_config(const u8 *ll,const u8 *p1,const u8 *p2);static void pdn_status(u32 v);
/* Packet registration survives rotation of the diagnostic log. A CS-only
 * indication cannot promote packet service to LTE. Both are consumed by
 * the same worker as pdn_tick(). */
static bool q1_packet_lte;
static u32 q1_packet_epoch;
#define Q1_REG_LOG 48U
static struct {u32 ms;u8 act,dom,state,cause;} q1_reg[Q1_REG_LOG];
static u32 q1_reg_n,q1_reg_ok,sms_phase;
static u64 q1_scan_ns,q1_reg_since,sms_get_ns;
static u32 sms_in_n;
/* Incoming SMS. A message waits here until the phone has written it to disk and confirmed its number; only then is it
 * acknowledged to the network (which otherwise sends it again). Contents leave the module only through the root-only
 * file a22x_sms/inbox and are never logged. */
#include <linux/seq_file.h>
#define SMS_BOX 16U
/* The modem always sends a 1020-byte data field; byte 5 says how much of it is the message. */
#define SMS_RAW 261U
static struct {u32 seq;u16 n;u8 state,lane,d[SMS_RAW];} sms_box[SMS_BOX];	/* d18: lane 1 = from SIM2 (port 195), acknowledged there */ /* state: 0 free, 1 waits for storage, 2 stored */
static u32 sms_box_seq,sms_box_full,sms_box_bad,sms_box_acked,sms_box_code=~0U;
static DEFINE_SPINLOCK(sms_box_lock);static struct dentry *sms_dir;
static void md_wake_thread(void);static void md_wake_phone(u32 ms);
static u32 q1_call_n,q1_call_cmd;
/* Which messages the modem has sent: channel, command, type, how often, when last and the first data bytes of commands
 * that carry no personal data. */
#define CMD_SEEN 96U
static struct {u32 key,n,first,last;} cmd_seen[CMD_SEEN];
static void cmd_note(u32 ch,const u8*h,u32 n,u64 now)
{
 u32 key=ch<<24|(n>=23?(u32)h[28]<<16|(u32)h[29]<<8|h[30]:0),i,ms=(u32)div_u64(now-q1_ap_first_ns,1000000);
 for(i=0;i<CMD_SEEN&&cmd_seen[i].n&&cmd_seen[i].key!=key;i++);
 if(i==CMD_SEEN)return;
 if(!cmd_seen[i].n)cmd_seen[i].first=ms;
 cmd_seen[i].key=key;cmd_seen[i].last=ms;cmd_seen[i].n++;
}
/* Calls. Every call message of the modem (IPC 02xx and the replies to ours) is kept for the phone side in a22x_sms/calls;
 * writing there asks for "dial NUMBER", "answer" or "hangup". The frames are the ones of the stock RIL
 * (IpcProtocol41Call). Numbers appear in the root-only file, never in the log. */
#define CALL_EV 32U
static struct {u32 seq,ms;u8 n,d[64];} call_ev[CALL_EV];
static u32 call_seq;static DEFINE_SPINLOCK(call_lock);
/* The last reports about both cards, one row each: the order in which a modem sends them is not the same for each slot
 * and card. Numbers of the frame and the state or kind of the card only, none of its data. Writer: the one RX scan. */
#define CARD_LOG 32U
static struct {u32 ms;u16 n;u8 port,main,sub,type,mseq,aseq,word,part;} card_log[CARD_LOG];static u32 card_log_seq;
static void card_log_note(const u8 *h,u32 n,u32 port,u64 now)
{
 u32 i;bool state;
 /* Not 0505 and 0509, which read files of the card: they would push the few others out. */
 if(n<23||!((h[28]==5&&(h[29]==1||h[29]==2||h[29]==7||h[29]==0x0c))||(h[28]==1&&h[29]==1)))return;
 state=h[28]==5&&(h[29]==1||h[29]==7)&&h[30]==3;
 spin_lock(&call_lock);
 i=card_log_seq++%CARD_LOG;
 card_log[i].ms=(u32)div_u64(now,1000000);card_log[i].n=(u16)min_t(u32,n,0xffff);card_log[i].port=(u8)port;
 card_log[i].main=h[28];card_log[i].sub=h[29];card_log[i].type=h[30];card_log[i].mseq=h[26];card_log[i].aseq=h[27];
 card_log[i].word=state&&n>=24?h[31]:0;card_log[i].part=state&&h[29]==1&&n>=25?h[32]:0;
 spin_unlock(&call_lock);
}
static u8 call_dial[92];static u32 call_want; /* 1 dial, 2 answer, 3 hang up, 4 raw */
static u8 call_raw[3+320];static u32 call_raw_n,call_raw_ipc1;
static void q1_ring(const struct a22x_rpc_io*io,int out,u32 base,u32 cap,u32 at,u8*d,u32 n);
static void call_note(u32 at,u32 n,u64 now)
{
 u8 d[64];u32 len=n>20?min_t(u32,n-20,sizeof(d)):0,i; /* n counts the 16-byte CCCI header; the ring adds 8 bytes before it */
 if(!len)return;
 q1_ring(&q1_io,0,32,Q1_RX,(at+28)%Q1_RX,d,len);
 spin_lock(&call_lock);
 i=call_seq++%CALL_EV;call_ev[i].seq=call_seq;call_ev[i].ms=(u32)div_u64(now,1000000);call_ev[i].n=(u8)len;memcpy(call_ev[i].d,d,len);
 spin_unlock(&call_lock);
}
/* d18: SIM2's call frames (02xx), their verdicts (8001 for 02xx) and the modem's reports (0bxx) from port 195, in the
 * same form as a22x_sms/calls, for a22x_sms/calls1. Read-only observation; SIM1's calls file is unchanged. */
static struct {u32 seq,ms;u8 n,d[64];} call1_ev[CALL_EV];static u32 call1_seq,call_ipc1;
static void call1_note(u32 at,u32 n,u64 now)
{
 u8 d[64];u32 len=n>20?min_t(u32,n-20,sizeof(d)):0,i;
 if(!len)return;
 q1_ring(&q1_io,0,32,Q1_RX,(at+28)%Q1_RX,d,len);
 spin_lock(&call_lock);
 i=call1_seq++%CALL_EV;call1_ev[i].seq=call1_seq;call1_ev[i].ms=(u32)div_u64(now,1000000);call1_ev[i].n=(u8)len;memcpy(call1_ev[i].d,d,len);
 spin_unlock(&call_lock);
}
/* d18: the latest SIM2 signal report (0706/3): length, data bytes 0 (GSM magnitude) and 4 (LTE RSRP), time. */
static u32 d18_sms2_n,d18_sig2_n,d18_sig2_gsm,d18_sig2_lte,d18_sig2_count;static u64 d18_sig2_ns;
/* The modem's own reports on failures (IPC 0b0a, 0b0d: short JSON texts), for the root-only file a22x_sms/reports. */
#define REP_N 8U
#define REP_MAX 700U
static struct {u32 seq,ms,cmd;u16 n;u8 d[REP_MAX];} rep_ev[REP_N];static u32 rep_seq;
static void rep_note(u32 at,u32 n,u32 cmd,u64 now)
{
 u32 len=n>23?min_t(u32,n-23,REP_MAX):0,i;
 if(!len)return;
 spin_lock(&call_lock);
 i=rep_seq++%REP_N;rep_ev[i].seq=rep_seq;rep_ev[i].ms=(u32)div_u64(now,1000000);rep_ev[i].cmd=cmd;rep_ev[i].n=(u16)len;
 q1_ring(&q1_io,0,32,Q1_RX,(at+31)%Q1_RX,rep_ev[i].d,len);
 spin_unlock(&call_lock);
}
/* Answers for the IMS client (root-only a22x_sms/sec): SIM access 0505, IMS AKA 0509, IMS group 0x16. Whole frames
 * after the SIPC header, in hex: they carry SIM data and keys, so they are never logged. */
#define SEC_N 8U
#define SEC_MAX 600U
static struct {u32 seq,ms;u8 main,sub,type,port;u16 n;u8 d[SEC_MAX];} sec_ev[SEC_N];static u32 sec_seq;
static void sec_note(u32 at,u32 n,const u8 *h,u8 port,u64 now)
{
 u32 len=n>23?min_t(u32,n-23,SEC_MAX):0,i;
 spin_lock(&call_lock);
 i=sec_seq++%SEC_N;sec_ev[i].seq=sec_seq;sec_ev[i].ms=(u32)div_u64(now,1000000);sec_ev[i].main=h[28];sec_ev[i].sub=h[29];sec_ev[i].type=h[30];sec_ev[i].port=port;sec_ev[i].n=(u16)len;
 if(len)q1_ring(&q1_io,0,32,Q1_RX,(at+31)%Q1_RX,sec_ev[i].d,len);
 spin_unlock(&call_lock);
 d17_head_step(sec_seq);
}
static void call_tick(u64 now)
{
 struct q1_ap_step st={0,0x02,0,1,0,NULL};
 u32 want=smp_load_acquire(&call_want);
 if(!want)return;
 if(want==4){st.main=call_raw[0];st.sub=call_raw[1];st.type=call_raw[2];st.data_len=(u16)call_raw_n;st.data=call_raw+3;st.ipc1=(u8)call_raw_ipc1;}
 else if(want==1){st.sub=0x01;st.data_len=sizeof(call_dial);st.data=call_dial;st.ipc1=(u8)call_ipc1;}else{st.sub=want==2?0x04:0x03;st.ipc1=(u8)call_ipc1;}
 if(want==4 && mode_command(st.main,st.sub)){
  switch(n86_admit(st.ipc1)){
  case MODE_DRAIN:
   WRITE_ONCE(mode_wait_ticks,mode_wait_ticks+1);
   return;
  case MODE_DROP:
   WRITE_ONCE(mode_drops,mode_drops+1);
   cmpxchg(&call_want,want,0);
   return;
  case MODE_SEND: break;
  }
 }
 if(q1_ap_publish(&st,now)){
  /* a code of a card stays nowhere in here */
  if(want==4&&st.main==5){memzero_explicit(call_raw,sizeof(call_raw));memzero_explicit(q1_ap_frame,sizeof(q1_ap_frame));memzero_explicit(q1_ap_check,sizeof(q1_ap_check));}
  cmpxchg(&call_want,want,0);
 }
}static u32 q1_scg=255U;static int q1_rsrp,q1_nr_rsrp;
static void q1_rx_copy(u32 at,void*d,u32 n){q1_ring(&q1_io,0,32,Q1_RX,at%Q1_RX,d,n);}
static void sms_box_put(u32 at,u32 n,u32 ext,const u8 *h,u8 lane)
{
 static u8 d[SMS_RAW];u8 e[8];u32 len=min_t(u32,n-23,SMS_RAW),i;
 if(n<31||ext<n+16){sms_box_bad++;return;}
 q1_rx_copy(at+31,d,len);q1_rx_copy(at+ext-8,e,8);
 if(q1_u32(e)!=0xccddeeff||q1_u32(e+4)!=0xccddeeff||(h[24]|(u32)h[25]<<8)!=n-16||d[0]!=2||d[5]<2||d[5]+6U>len){sms_box_bad++;return;}
 len=d[5]+6U;
 spin_lock(&sms_box_lock);
 for(i=0;i<SMS_BOX&&sms_box[i].state;i++);
 if(i==SMS_BOX)sms_box_full++;
 else{memcpy(sms_box[i].d,d,len);sms_box[i].n=(u16)len;sms_box[i].seq=++sms_box_seq;sms_box[i].lane=lane;sms_box[i].state=1;}
 spin_unlock(&sms_box_lock);
}
/* One line per message: number, then the IPC data (type, kind, 2 bytes, id, length, SCA + TPDU) in hex. */
static int sms_box_show(struct seq_file *m,void *v)
{
 u32 i,k;
 spin_lock(&sms_box_lock);
 for(i=0;i<SMS_BOX;i++)if(sms_box[i].state==1){
  seq_printf(m,"%u ",sms_box[i].seq);
  for(k=0;k<sms_box[i].n;k++)seq_printf(m,"%02x",sms_box[i].d[k]);
  seq_putc(m,'\n');
 }
 spin_unlock(&sms_box_lock);
 return 0;
}
static int sms_box_open(struct inode *inode,struct file *f){return single_open(f,sms_box_show,NULL);}
/* n084: same pending messages with their source SIM ("seq lane hex"; lane 1 = SIM2, port 195). The original
 * "inbox" format is unchanged for existing readers; confirmation stays a write of seq to "inbox". */
static int sms_box2_show(struct seq_file *m,void *v)
{
 u32 i,k;
 spin_lock(&sms_box_lock);
 for(i=0;i<SMS_BOX;i++)if(sms_box[i].state==1){
  seq_printf(m,"%u %u ",sms_box[i].seq,(u32)sms_box[i].lane);
  for(k=0;k<sms_box[i].n;k++)seq_printf(m,"%02x",sms_box[i].d[k]);
  seq_putc(m,'\n');
 }
 spin_unlock(&sms_box_lock);
 return 0;
}
static int sms_box2_open(struct inode *inode,struct file *f){return single_open(f,sms_box2_show,NULL);}
static const struct file_operations sms_box2_fops={.owner=THIS_MODULE,.open=sms_box2_open,.read=seq_read,.llseek=seq_lseek,.release=single_release};
static ssize_t sms_box_confirm(struct file *f,const char __user *u,size_t n,loff_t *o)
{
 u32 seq,i;int rc=kstrtouint_from_user(u,n,10,&seq);
 if(rc)return rc;
 rc=-ENOENT;spin_lock(&sms_box_lock);
 for(i=0;i<SMS_BOX;i++)if(sms_box[i].state==1&&sms_box[i].seq==seq){sms_box[i].state=2;rc=0;}
 spin_unlock(&sms_box_lock);md_wake_thread();
 return rc?rc:(ssize_t)n;
}
static const struct file_operations sms_box_fops={.owner=THIS_MODULE,.open=sms_box_open,.read=seq_read,.llseek=seq_lseek,.release=single_release,.write=sms_box_confirm};
static void sms_box_start(void){sms_dir=debugfs_create_dir("a22x_sms",NULL);if(!IS_ERR_OR_NULL(sms_dir)){debugfs_create_file("inbox",0600,sms_dir,NULL,&sms_box_fops);debugfs_create_file("inbox2",0400,sms_dir,NULL,&sms_box2_fops);}}
static void sms_box_stop(void){if(!IS_ERR_OR_NULL(sms_dir))debugfs_remove_recursive(sms_dir);sms_dir=NULL;}
#include "reg_vops_observer.h"
static struct reg_vops q1_vops[2]={REG_VOPS_UNKNOWN, REG_VOPS_UNKNOWN};
static DEFINE_SPINLOCK(q1_vops_lock);
static void sl_note(u32 at,u32 n,const u8 *h,bool second);
static void q1_scan(u64 now)
{
 u32 wr=q1_read(NULL,A22X_RPC_RING,12),k;u8 h[48];
 if(wr>=Q1_RX||(wr&7))return;
 rmb();
 for(k=0;k<8&&c26_dist(q1_scan_at,wr)>=40;k++){
  u32 n,ext,at=q1_scan_at,left=c26_dist(at,wr);u8 cls;u32 take=min_t(u32,sizeof(h),left);
  memset(h,0,sizeof(h));q1_rx_copy(at,h,take);
  n=q1_u32(h+4);ext=(n+23)&~7U;
  if(q1_u32(h)!=0xaabbaabb||n<16||n>4096||ext>left)return;
  q1_scan_at=(at+ext)%Q1_RX;
  if(reg_vops_indication(h,n)){
   spin_lock(&q1_vops_lock);
   reg_vops_note(q1_vops,h,n);
   spin_unlock(&q1_vops_lock);
  }
  cmd_note(q1_u32(h+16)&0xff,h,(q1_u32(h+16)&0xffff)==193||(q1_u32(h+16)&0xffff)==195?n:0,now);
  if((q1_u32(h+16)&0xffff)==193||(q1_u32(h+16)&0xffff)==195){card_log_note(h,n,q1_u32(h+16)&0xff,now);sl_note(at,n,h,(q1_u32(h+16)&0xffff)==195);}
  if(((q1_u32(h+16)&0xffff)==193||(q1_u32(h+16)&0xffff)==195)&&n>=23&&((h[28]==5&&(h[29]==5||h[29]==9||h[29]==2))||h[28]==0x16||(h[28]==0x0c&&h[29]==0x08)||(h[28]==0x0a&&h[29]==0x02)||(h[28]==0x80&&h[29]==1&&n>=28&&(h[31]==0x16||h[31]==0x0c||(h[31]==5&&n>=29&&h[32]==2)))))	/* and the modem's verdict on a 16xx command; n059: USSD (0c08), SIM locks (0502: D6) and their verdicts too; n063: the SIM's IMSI (0a02: home network for the access point, D5) */
   sec_note(at,n,h,(q1_u32(h+16)&0xffff)==195,now);
  if(n>=23 && h[28]==10 && h[29]==2)
   d17_home_rx(at,q1_u32(h+16),n,h[26],h[27],h[30],HOME_DECODED,sec_seq);
  /* Invalidate only the optional IMS retry view on a primary power-up
   * or card removal. The next 0805 can already be in this same scan. */
  if (q1_packet_lte && (n == 23 || n == 25) &&
      (q1_u32(h + 16) & 0xffff) == 193 && !q1_u32(h + 8) && !q1_u32(h + 20) &&
      ((!h[18] && !h[19]) || (h[19] & 0x80)) &&
      h[24] == n - 16 && !h[25] && h[27] == 255 && h[30] == 3 &&
      ((n == 23 && h[26] == 255 && h[28] == 1 && h[29] == 1) ||
       (n == 25 && h[28] == 5 && h[29] == 1 && h[31] == 128))) {
   q1_packet_lte = false;
   q1_packet_epoch++;
  }
  {u32 port=q1_u32(h+16)&0xffff;
   if((port==193||port==195)&&n>=24){
    if(h[28]==8&&h[29]==0x16&&h[30]==2){WRITE_ONCE(d18_rx_get,h[31]|(port<<8));d18_rx_get_n++;}
    if(h[28]==0x80&&h[29]==1&&n>=28&&h[31]==8&&h[32]==0x16){WRITE_ONCE(d18_rx_verdict,h[35]|(port<<8));d18_rx_verdict_n++;}
    if(h[28]==0x0d&&h[29]==0x10&&port==195){d18_st[d18_st_n%8]=h[31]|(u32)h[32]<<8|(u32)h[33]<<16;d18_st_n++;if(h[31]==6&&h[32]==3)WRITE_ONCE(ims2_closed,1);}
   }
   if(port==195&&n>=24&&(h[28]==2||h[28]==0x0b||(h[28]==4&&h[29]!=2)||(h[28]==8&&h[29]==5)||(h[28]==0x0d&&(h[29]==9||h[29]==0x10))||(h[28]==0x80&&h[29]==1&&n>=28&&(h[31]==2||h[31]==4||h[31]==0x0d))))call1_note(at,n,now);	/* n082: + SIM2 registration (0805), session config/status (0d09/0d10) and 0dxx verdicts */	/* n081: + SMS replies (040a centre, 0401 result, 8001 04xx) */
   if(port==195&&q1_sat2_match(h,n)){memcpy(q1_sat2_cmd,h+37,3);WRITE_ONCE(q1_sat2_wait,1);}
   if(port==195&&h[28]==4&&h[29]==2&&h[30]==3&&n>=36&&h[32]==1){md_wake_phone(5000);d18_sms2_n++;sms_box_put(at,n,(n+23)&~7U,h,1);}
   /* n108: SIM2's call indications end a sleep as SIM1's do below (02xx type 3 but the routine list 0216); before, only port 193 woke */
   if(port==195&&n>=24&&h[28]==2&&h[30]==3&&h[29]!=0x16)md_wake_phone(30000);
   if(port==195&&h[28]==7&&h[29]==6&&h[30]==3&&n>=36){d18_sig2_n=n;d18_sig2_gsm=h[31];d18_sig2_lte=h[35];d18_sig2_ns=ktime_get_boottime_ns();d18_sig2_count++;}
   if(port==195&&h[28]==0x0d&&h[29]==9&&h[31]==6&&(h[32]&0x80)&&n>=300-20&&ext>=8+16+7+83){u8 ll[16],p1[16],p2[16];q1_rx_copy(at+66,ll,16);q1_rx_copy(at+82,p1,16);q1_rx_copy(at+98,p2,16);ims2_config(ll,p1,p2);}
   if(port==195&&h[28]==0x0d&&h[29]==9&&h[31]==6&&n>=300-20&&ext>=8+16+7+83){u8 d[IMS_V4_SIZE];q1_rx_copy(at+32,d,sizeof(d));if(ims_v4_session(d))ims2_config(NULL,d+2,d+22);}
   if(port==195&&n>=24&&READ_ONCE(pdn_lane)==1&&h[28]==0x0d&&h[31]==pdn_cid){
    if(h[29]==9&&n>=300-20&&ext>=8+16+7+35+16){u8 ll[16],v4[12];q1_rx_copy(at+66,ll,16);q1_rx_copy(at+34,v4,12);pdn_config(ll,h[32]|(u32)h[33]<<8,v4);}
    if(h[29]==0x10)pdn_status(1|(u32)h[32]<<8|(u32)h[33]<<16);	/* reported to the session logic as the internet session */
   }
  }
  if((q1_u32(h+16)&0xffff)!=193||n<24)continue;
  cls=h[28];
  if(cls==0x0d&&h[29]==9&&h[31]==1&&!READ_ONCE(pdn_lane)&&n>=300-20&&ext>=8+16+7+35+16){u8 ll[16],v4[12];q1_rx_copy(at+66,ll,16);q1_rx_copy(at+34,v4,12);pdn_config(ll,h[32]|(u32)h[33]<<8,v4);}
  /* session 3 (IMS): link-local at data offset 35, P-CSCF addresses at 51 and 67 (flag bit 7) */
  if(cls==0x0d&&h[29]==9&&h[31]==3&&(h[32]&0x80)&&n>=300-20&&ext>=8+16+7+83){u8 ll[16],p1[16],p2[16];q1_rx_copy(at+66,ll,16);q1_rx_copy(at+82,p1,16);q1_rx_copy(at+98,p2,16);ims_config(ll,p1,p2);}
  if(cls==0x0d&&h[29]==9&&h[31]==3&&n>=300-20&&ext>=8+16+7+83){u8 d[IMS_V4_SIZE];q1_rx_copy(at+32,d,sizeof(d));if(ims_v4_session(d))ims_config(NULL,d+2,d+22);}
  if(cls==0x0d&&h[29]==0x10&&(!READ_ONCE(pdn_lane)||h[31]==3))pdn_primary_status(h[31]|(u32)h[32]<<8|(u32)h[33]<<16,at);
  if(n==281&&cls==0x0e&&h[29]==3&&h[30]==1&&h[31]==0x0f&&!h[32]&&!memcmp(h+33,q1_sat_head,sizeof(q1_sat_head)))q1_sat_seen=1;
  /* 02xx: calls. 0216 (a list at registration) is routine. */
  /* calls, and the answers to commands of the phone side: 04xx without incoming messages, 0706 is too frequent */
  if(cls==2||(cls==4&&h[29]!=2)||(cls==0x80&&h[29]==1&&(h[31]==2||h[31]==4||h[31]==0x0a)))call_note(at,n,now);
  if(cls==0x0b)rep_note(at,n,0x0b00|h[29],now);
  if(cls==2&&h[30]==3&&h[29]!=0x16){q1_call_n++;q1_call_cmd=h[29]|(u32)h[31]<<8|(u32)h[32]<<16|(u32)h[33]<<24;md_wake_phone(30000);}
  if(cls==8&&h[29]==0x36&&h[30]==3&&n>=25)q1_scg=h[32];
  /* Signal strength: data byte 4 = LTE RSRP (negated dBm), dword at 23 = NR RSRP, 0x7fffffff when there is none. */
  if(cls==7&&h[29]==6&&h[30]==3&&n==70){u8 e[4];q1_rsrp=h[35]==0xff?0:-(int)h[35];q1_rx_copy(at+54,e,4);q1_nr_rsrp=(int)q1_u32(e);if(q1_nr_rsrp>0||q1_nr_rsrp<-160)q1_nr_rsrp=0;}
  if(cls==8&&h[29]==5&&h[30]==3&&n>=34){
   if(q1_reg_n==Q1_REG_LOG){memmove(&q1_reg[0],&q1_reg[1],sizeof(q1_reg)-sizeof(q1_reg[0]));q1_reg_n--;}
   if(q1_reg_n<Q1_REG_LOG){q1_reg[q1_reg_n].ms=(u32)div_u64(now-q1_ap_first_ns,1000000);q1_reg[q1_reg_n].act=h[31];q1_reg[q1_reg_n].dom=h[32];q1_reg[q1_reg_n].state=h[33];q1_reg[q1_reg_n++].cause=h[41];}
   if(h[32]==2||h[32]==3){u32 bit=1U<<h[32],ok=h[33]==2||h[33]==6;u32 was=q1_reg_ok;if(ok)q1_reg_ok|=bit;else q1_reg_ok&=~bit;if(!was&&q1_reg_ok)q1_reg_since=now;}
   if (h[32] == 3) {
    bool lte = h[31] == 33 && (q1_reg_ok & BIT(3));

    if (q1_packet_lte && !lte)
     q1_packet_epoch++;
    q1_packet_lte = lte;
   }
  }else if(cls==4&&h[29]==0x0a&&h[30]==2&&n==35&&sms_phase==1&&h[31]>=2&&h[31]<=11&&h[32]==0x91){sms_phase=2;}
  else if(cls==4&&h[29]==2&&h[30]==3){
   /* h[31] network type, h[32] 1 = message, 2 = status report, h[35] id. Everything goes to the inbox first. */
   md_wake_phone(5000);sms_in_n++;sms_box_put(at,n,ext,h,0);
  }
  else if(cls==0x80&&h[29]==1&&h[31]==4&&h[32]==6)sms_box_code=h[34]|(u32)h[35]<<8;
 }
}
static u32 sms_get_n;
/* With slot 1 empty the answer may never come. SIM2 does not wait for ever. */
static bool sms_waits(void)
{
 return sms_phase==1&&(sms_get_n<5||ktime_get_ns()-sms_get_ns<1500000000ULL);
}
static void sms_step(u64 now)
{
 static const struct q1_ap_step get={0,0x04,0x0a,2,0,NULL};
 u64 t=now-q1_ap_first_ns;
 {u32 i;
  spin_lock(&sms_box_lock);for(i=0;i<SMS_BOX&&sms_box[i].state!=2;i++);spin_unlock(&sms_box_lock);
  if(i<SMS_BOX){u8 a[5]={2,0,0,sms_box[i].d[4],0};struct q1_ap_step ack={0,0x04,0x06,1,5,a,sms_box[i].lane};
   if(q1_ap_publish(&ack,now)){spin_lock(&sms_box_lock);sms_box[i].state=0;spin_unlock(&sms_box_lock);sms_box_acked++;}
   return;}}
 /* The SMSC address is on the SIM: read it once, after SMS_DEVICE_READY (4.3 s), without waiting for registration. */
 if(sms_phase==0&&q1_ap_next>=ARRAY_SIZE(q1_ap_steps)&&t>=5200000000ULL){if(q1_ap_publish(&get,now)){sms_phase=1;sms_get_ns=now;}return;}
 /* Everything for SIM2 waits for this answer. Ask again if it does not come. */
 if(sms_phase==1&&now-sms_get_ns>=1500000000ULL&&sms_get_n<5){if(q1_ap_publish(&get,now)){sms_get_ns=now;sms_get_n++;}return;}
}
static void radio_on_tick(void)
{
 u64 now=ktime_get_ns();
 if(!q1_ap_first_ns){q1_ap_first_ns=now;return;}
 {u32 w=q1_read(NULL,A22X_RPC_RING,12);if(w!=q1_wr_last&&q1_wr_n<Q1_WR_LOG){q1_wr_last=w;q1_wr_at[q1_wr_n]=w;q1_wr_ms[q1_wr_n++]=(u32)div_u64(now-q1_ap_first_ns,1000000);}}
 if(q1_read(NULL,A22X_RPC_RING,12)!=q1_scan_at||now-q1_scan_ns>=20000000ULL){q1_scan_ns=now;q1_scan(now);sms_step(now);}
 q1_sat2_tick(now);
 /* Rate-limited: a ring scan on every pass would slow the FS loop; the command waits in the ring. */
 if(!q1_sat_done&&now-q1_ap_first_ns>=2000000000ULL&&now-q1_sat_scan_ns>=50000000ULL&&(q1_sat_scan_ns=now,q1_sat_pending())){
  if(q1_ap_publish(&q1_sat_step,now))q1_sat_done=1;
  return;
 }
 /* Best before the registration, which starts about 5.1 s after the modem and takes the access point with it. */
 if(!q1_ap_profile_done&&((now-q1_ap_first_ns>=3900000000ULL&&now-q1_ap_first_ns<4600000000ULL&&!q1_reg_ok)||
    (q1_reg_ok&&now-q1_reg_since>=1000000000ULL)||now-q1_ap_first_ns>=20000000000ULL)){
  if(q1_ap_publish(&q1_ap_profile_step,now))q1_ap_profile_done=1;
  return;
 }
 if(q1_ap_next>=ARRAY_SIZE(q1_ap_steps)||now-q1_ap_first_ns<q1_ap_steps[q1_ap_next].delay_ns)return;
 if(q1_ap_publish(&q1_ap_steps[q1_ap_next],now))q1_ap_next++;
}
/* Sink for well-formed modem SIPC messages that no existing handler claims. The same checks as for a claimed message
 * apply (stable reread, ring markers, cursor ownership, CCIF mask, fault check); then RX advances. Nothing is answered
 * and nothing is handed to the strict phone-side reader; only a header record (kind 42) is kept, and after 96 records
 * not even that, so that RPC requests always find a free record. */
#define Q1_SINK 42U
static u8 q1_sink_frame[4128],q1_sink_check[4128];
static u32 q1_sunk,q1_sunk_unrecorded;
static void s2_receive(const u8 *p, u32 n);
static int q1_sink(void)
{
 struct c26_head h={};u32 rd=q1_live.rx,wr=q1_read(NULL,A22X_RPC_RING,12),n,ext;int rc,attempted=0;u8 *p=q1_sink_frame+8;
 if(wr>=Q1_RX||((rd|wr)&7)||c26_dist(rd,wr)<40)return -ENOMSG;
 c26_reread(&q1_io,q1_sink_frame,rd,32);n=q1_u32(q1_sink_frame+4);ext=(n+23)&~7U;
 if(q1_u32(q1_sink_frame)!=0xaabbaabb||n<23||n>4096||ext>c26_dist(rd,wr))return -ENOMSG;
 h.word=q1_u32(p+8);
 if((h.word&65535)!=193&&(h.word&65535)!=195)return -ENOMSG;
 if(((h.word&65535)==195?q1_live.cap.ipc1_phase:q1_live.cap.phase)!=Q1_CAP_DONE)return -ENOMSG;
 c26_reread(&q1_io,q1_sink_frame,rd,ext);
 if(q1_u32(q1_sink_frame+ext-8)!=0xccddeeff||q1_u32(q1_sink_frame+ext-4)!=0xccddeeff||q1_u32(p)||q1_u32(p+4)!=n||q1_u32(p+12)||(p[16]|(u32)p[17]<<8)!=n-16)return -EPROTO;
 if(!q1_cap_rx_seq_ok(&q1_live.cap,h.word))return -EPROTO;
 h.cmd=(u32)p[20]<<8|p[21];h.type=p[22];h.mseq=p[18];h.aseq=p[19];h.kind=Q1_SINK;h.rd=rd;h.size=n;h.extent=ext;h.end=(rd+ext)%Q1_RX;
 rc=c26_release(&q1_io,&h,q1_sink_frame,q1_sink_check,&attempted);
 if(rc)return attempted?-EIO:rc;
 d17d_sink(p,n,h.word);
 {
  struct ims_media_observation note;
  enum ims_media_event ev = ims_media_event_rx(p, n, h.word & 65535);
  if (ev != IMS_EV_NONE)
   pr_info_ratelimited("a22x_ims_media event=%s port=%u\n",
       ev == IMS_EV_FIRST ? "first" : ev == IMS_EV_OTHER_SESSION ? "other-session" :
       ev == IMS_EV_OTHER_RTCP ? "other-rtcp" : "bearer",
       (h.word & 65535) == 195 ? 2U : 1U);
  if (ims_media_rx(&q1_media_trace, p, n, h.word & 65535, &note))
   pr_info_ratelimited("a22x_ims_media rx=%u last=%u equal=%u reused=%u repeated=%u positive=%u\n",
       (h.word & 65535) == 195 ? 2U : 1U, note.outbound,
       note.equal, note.reused, note.repeated, note.positive);
 }
 n86_rx(p, n, h.word);
 ims1_session_rx(p, n, h.word);
 ims2_session_rx(p, n, h.word);
 dds_committed(p, n, h.word);
 d18_resume_commit(rd, p, n, h.word);
 s2_receive(p,n);
 if(h.cmd==0x0a02 && h.word==q1_u32(p+8))
  d17_home_rx(h.rd,h.word,n,h.mseq,h.aseq,h.type,HOME_DELIVERED,0);
 /* q1_sink already validated the complete frame and committed its RX cursor. */
 if((h.word&65535)==193 && h.word==q1_u32(p+8) && h.cmd==0x0a2d && h.type==2 && n==25){
  spin_lock(&q1_voice_lock);
  voice_pref_received(&q1_voice_pref,p,n,q1_live.cap.owner_epoch,ktime_get_boottime_ns());
  spin_unlock(&q1_voice_lock);
 }
 if((h.word&65535)==193 && h.word==q1_u32(p+8) && h.cmd==0x0a03 && h.type==2){
  spin_lock(&q1_me_lock);
  ims_me_rx(&q1_me,p,n,q1_live.cap.owner_epoch,ktime_get_boottime_ns());
  spin_unlock(&q1_me_lock);
 }
 q1_sunk++;
 if(q1_live.count<96U){
  u8 *r=q1_live.wire+64+q1_live.count*Q1_RECORD;memset(r,0,Q1_RECORD);
  q1_put(r,h.rd);q1_put(r+4,h.end);q1_put(r+8,q1_live.tx);q1_put(r+12,q1_live.tx);q1_put(r+16,h.size);q1_put(r+24,h.kind);q1_put(r+28,2);q1_put(r+32,q1_live.sequence);
  q1_put(r+40,h.word);q1_put(r+44,h.cmd);q1_put(r+48,h.type);q1_put(r+52,h.ack);q1_put(r+60,h.mseq|(h.aseq<<8));
  q1_live.count++;
 }else q1_sunk_unrecorded++;
 q1_cap_committed(&q1_live.cap,h.kind,q1_sink_frame+8);
 q1_live.rx=h.end;q1_put(q1_live.wire+12,q1_live.count);q1_put(q1_live.wire+16,h.end);
 return 0;
}
#include "d17_domains.inc"
#include "mode_runtime.inc"
#include "ims1_session.inc"
#include "ims2_session.inc"
#include "dds_observer.inc"
#include "d17_home_runtime.inc"
#include "d17_head_runtime.inc"
#include "d17_ask.inc"
static int q1_tick_body(void)
{
 struct a22x_rx_result d;int ret,defer;u32 extent;
 if(READ_ONCE(q1_me.events.last.phase)==VP_REPLY){
  spin_lock(&q1_me_lock);
  ims_me_expire(&q1_me,q1_live.cap.owner_epoch,ktime_get_boottime_ns());
  spin_unlock(&q1_me_lock);
 }
 q1_room();radio_on_tick();d17_ask_tick(ktime_get_ns());
 c28_note_drain();q1_lock_note_drain();
 /* Owner-driven admission must precede the empty-RX fast path. */
 ret=q1_lock_maybe_publish();if(ret)goto blocked;
 if(!d17_guard.pending && c26.ready && !q1_live.blocked && q1_live.cap.phase==Q1_CAP_DONE &&
    q1_read(NULL,A22X_RPC_RING,12)==q1_live.rx && !sim_pin_new_rx() && !uicc_unscanned())return 0;
 if(!d17_guard.pending && q1_live.blocked && !sim_pin_new_rx() && !uicc_unscanned())return 0;
 rmb();memcpy_fromio(q1_snapshot,rings_map+A22X_RING_OFF(A22X_RPC_RING_NO),sizeof(q1_snapshot));
 sim_card_observe_snapshot();
 defer=d17_capture();uicc_observe_live();
 /* n062: the lock query's observer only reads; its failure ends that query (recorded, phase invalid), not the service */
 (void)q1_lock_observe();
 if(q1_live.blocked||defer)return 0;
 ret=c26_dispatch();
 if(ret>=0){
  if(ret==1){ret=c28_maybe_publish();if(ret)goto blocked;}
  ret=q1_lock_maybe_publish();if(ret)goto blocked;return 0;
 }
 if(ret!=-ENOMSG)goto blocked;
 ret=a22x_ring_rx_peek(q1_snapshot,sizeof(q1_snapshot),Q1_RX,Q1_TX,q1_packet,sizeof(q1_packet),&d);
 if(ret==-EAGAIN)return 0;
 if(ret)goto blocked;
 extent=(d.packet_size+23)&~7U;
 if(extent>sizeof(q1_frame)){ret=-EMSGSIZE;goto blocked;}
 {u32 first=min_t(u32,extent,Q1_RX-q1_live.rx);memcpy(q1_frame,q1_snapshot+32+q1_live.rx,first);memcpy(q1_frame+first,q1_snapshot+32,extent-first);}
 ret=q1_commit(&q1_io,&q1_live,q1_frame,extent,q1_values);
 if(ret==-EAGAIN)return 0;
 if(!ret){
  d17_cap_commit();
  d17d_mapping(q1_frame+8,q1_u32(q1_frame+4));
  return 0;
 }
 blocked:
 if((ret==-EOPNOTSUPP||ret==-ENOSPC||ret==-EMSGSIZE)&&!q1_live.blocked){int sunk=q1_sink();if(!sunk||sunk==-ESTALE)return 0;/* any other sink failure only blocks queue 1, FS goes on */}
 q1_live.blocked=(u32)-ret;q1_put(q1_live.wire+28,q1_live.blocked);
 /* Unknown stays on its RX cursor. FS can finish its already qualified work;
  * terminal audit will report this unresolved queue separately. */
 return ret==-EOPNOTSUPP||ret==-ENOSPC||ret==-EMSGSIZE?0:ret;
}
static int q1_tick(void)
{
 int ret;
 d17_head_begin();
 ret=q1_tick_body();
 d17_head_end(ret);
 return ret;
}
#else
/* Existing host FS-only harness has no queue1/MMIO environment. The actual
 * q1 model/commit is exercised separately with its own mock and sanitizers. */
static void sim_card_terminal(void){}
static void c26_end(void){}
static void c28_end(void){}
static int q1_prepare(void){return 0;}
static int q1_tick(void){return 0;}
#endif
