/* SPDX-License-Identifier: GPL-2.0-only */ /* One serialized optional transition, retaining all original prefix evidence.
 * Default off. Source/host qualification is not device admission. */
static u32 svc_prepared,svc_attempted,svc_finished,svc_bound;
static int svc_error;
static u64 svc_preload_begin,svc_preload_end,svc_hs2_ns,svc_guard_end;
static u64 svc_bind_end,svc_post_end,svc_ready_end;
#include "early_capture.inc"
static int svc_status_show(struct seq_file *m,void *unused)
{
 (void)unused;
 seq_printf(m,"enabled=%u prepared=%u attempted=%u finished=%u bound=%u result=%d\n",
  service_continuity_enable,svc_prepared,svc_attempted,svc_finished,svc_bound,svc_error);
 seq_printf(m,"preload_begin_ns=%llu preload_end_ns=%llu hs2_ns=%llu guard_end_ns=%llu bind_end_ns=%llu post_end_ns=%llu ready_end_ns=%llu\n",
  svc_preload_begin,svc_preload_end,svc_hs2_ns,svc_guard_end,svc_bind_end,svc_post_end,svc_ready_end);
 seq_printf(m,"pre_ready_failure=%u early_capture_error=%d early_fault_complete=%u early_fault_error=%d early_rings_complete=%u early_rings_error=%d early_begin_ns=%llu early_end_ns=%llu\n",
  svc_pre_ready_failure,svc_early_capture_error,svc_early_fault_complete,svc_early_fault_error,
  svc_early_rings_complete,svc_early_rings_error,svc_early_capture_begin,svc_early_capture_end);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(svc_status);
static void t18_early(void);
#include "a22x_dpmaif.inc"
static bool aud_tick(u64 now);
static void sl_tick(u64 now,bool busy);
static bool sl_pending(void);
static u32 sl_left_n;
static void d17_local_tick(void);
static void s2_tick(bool busy);
static bool s2_pending(void);
static bool d17_lookup_pending(void);
static bool d17_lookup_peer(void);
static void d17_lookup_tick(bool busy);
#include "a22x_mdirq.inc"
#include "a22x_aud.inc"
#include "sim_lock.inc"
static void primary_ps_show(struct seq_file *, u32, u8, u8, u8);
/* Live state for the phone side: no identifiers, no addresses. */
static int session_show(struct seq_file *m,void *v)
{
 u32 n=READ_ONCE(q1_reg_n),r=n?n-1:0,registered=READ_ONCE(q1_reg_ok);
 u8 domain=READ_ONCE(q1_reg[r].dom),state=READ_ONCE(q1_reg[r].state),act=READ_ONCE(q1_reg[r].act);
 seq_printf(m,"fs=%u stop=%u frames=%u seq=%u fs_total=%llu finished=%u error=%d\n",ready_count,(u32)ready_stop,(u32)rt_frames,(u32)rt_sequence,ready_dropped+ready_count,svc_finished,svc_error);
 seq_printf(m,"q1=%u blocked=%u sunk=%u rx=%u tx=%u recycled=%u moved=%u calls2=%u secs=%u sat2=%u sat2_ms=%u\n",q1_live.count,q1_live.blocked,q1_sunk,q1_live.rx,q1_live.tx,q1_recycled,c26_moved_total,READ_ONCE(call1_seq),READ_ONCE(sec_seq),q1_sat2_n,q1_sat2_ms);
 seq_printf(m,"registered=%u domain=%u state=%u act=%u scg=%u rsrp=%d nr_rsrp=%d\n",registered,domain,state,act,q1_scg,q1_rsrp,q1_nr_rsrp);
 seq_printf(m,"calls=%u call=0x%x ",q1_call_n,q1_call_cmd);seq_printf(m,"irq=%u irq_rc=%d data_irq=%u idle=%u odd=0x%x sleeps=%u asleep_irqs=%u wakes=%u\n",md_irq_n,md_irq_rc,md_dpm_n,md_idle_n,md_odd,md_sleeps,md_asleep_irqs,md_wakes);
 seq_printf(m,"busy_n=%u busy_last=0x%x sleep_data_irq=%u sleep_rx=%u sleep_ch0=%u sleep_ch1=%u sleep_ch2=%u sleep_ch3=%u sleep_ch4=%u sleep_ch5=%u sleep_ch6=%u sleep_ch7=%u\n",md_busy_n,md_busy_last,md_sleep_irq,md_sleep_rx,md_sleep_ch[0],md_sleep_ch[1],md_sleep_ch[2],md_sleep_ch[3],md_sleep_ch[4],md_sleep_ch[5],md_sleep_ch[6],md_sleep_ch[7]);
 seq_printf(m,"dpm_lost=%u ",dpm_lost);seq_printf(m,"pdn=%u dpm_ready=%u dpm_rc=%d sms_seen=%u sms_acked=%u sms_in=%u sms_bad=%u\n",(u32)pdn_phase,(u32)dpm_ready,dpm_rc,sms_box_seq,sms_box_acked,sms_in_n,sms_box_bad);
 seq_printf(m,"d17q_v=1 d17q_defer=%u d17q_resume=%u d17q_expired=%u\n",
            READ_ONCE(d17q.defer),READ_ONCE(d17q.resume),READ_ONCE(d17q.expired));
 seq_printf(m,"d17q_discard=%u d17q_reader=%u d17q_range=%u\n",
            READ_ONCE(d17q.discard),READ_ONCE(d17q.reader),READ_ONCE(d17q.range));
 seq_printf(m,"d17q_clock=%u d17q_frame=%u d17q_gap=%u\n",
            READ_ONCE(d17q.clock),READ_ONCE(d17q.frame),READ_ONCE(d17q.gap));
 seq_printf(m,"d17q_settled=%u d17q_bad0=%u d17q_bad1=%u\n",
            READ_ONCE(d17q.settled),READ_ONCE(d17q.bad[0]),READ_ONCE(d17q.bad[1]));
 seq_printf(m,"d17q_seq0=%u d17q_seq1=%u d17q_card0=%u\n",
            READ_ONCE(d17q.seq[0]),READ_ONCE(d17q.seq[1]),READ_ONCE(d17q.card[0]));
 seq_printf(m,"d17q_card1=%u d17q_reg0=%u d17q_reg1=%u\n",
            READ_ONCE(d17q.card[1]),READ_ONCE(d17q.reg[0]),READ_ONCE(d17q.reg[1]));
 seq_printf(m,"d17b_start0=%u d17b_start1=%u d17b_unmatched=%u d17b_owner=%u d17b_early=%u\n",
            READ_ONCE(d17b.joined[0]),READ_ONCE(d17b.joined[1]),READ_ONCE(d17b.unmatched),
            READ_ONCE(d17b.owner),READ_ONCE(d17b.early));
 /* n059: when the modem came up (ms since boot: first AP command, registration) and the data session's steps
  * (ms after the first AP command: define, activate, IP configuration, first RS, RA, the interface up) */
 seq_printf(m,"t_first=%u t_reg=%u t_def=%u t_act=%u t_cfg=%u t_rs=%u t_ra=%u t_up=%u\n",(u32)div_u64(q1_ap_first_ns,1000000),(u32)div_u64(q1_reg_since,1000000),
  pdn_ms[0],pdn_ms[1],pdn_ms[2],pdn_ms[3],pdn_ms[4],pdn_ms[5]);
 /* Local vetoes only. Independent fields cannot attest an atomic CP cut. */
 seq_printf(m,"d17c_ready=%u d17c_uncertain=%u\n",
            (u32)q1_ipc1_available(),(u32)READ_ONCE(q1_ipc1_uncertain));
 d17e_show(m,READ_ONCE(q1_ap_first_ns),dpm_ch_n,READ_ONCE(dpm_ims_ch));
 d17d_show(m,READ_ONCE(q1_ap_first_ns),
  (!!READ_ONCE(dpm_net)) | ((!!READ_ONCE(dpm_ims)) << 1) |
  ((!!READ_ONCE(ims_phase)) << 2) | ((!!READ_ONCE(pdn_apn_pending)) << 3) |
  ((!!READ_ONCE(pdn_apn_reopen)) << 4) | ((!!READ_ONCE(dpm_ready)) << 5) |
  ((!READ_ONCE(dpm_ims_ch)) << 6),
  READ_ONCE(pdn_apn_set),READ_ONCE(pdn_reopen));
 primary_ps_show(m,registered,domain,state,act);
 return 0;
}
static int session_open(struct inode *inode,struct file *f){return single_open(f,session_show,NULL);}
static const struct file_operations session_fops={.owner=THIS_MODULE,.open=session_open,.read=seq_read,.llseek=seq_lseek,.release=single_release};
#include <linux/hex.h>
static int calls_show(struct seq_file *m,void *v)
{
 u32 i,k;
 spin_lock(&call_lock);
 for(i=call_seq>CALL_EV?call_seq-CALL_EV:0;i<call_seq;i++){
  seq_printf(m,"%u %u ",call_ev[i%CALL_EV].seq,call_ev[i%CALL_EV].ms);
  for(k=0;k<call_ev[i%CALL_EV].n;k++)seq_printf(m,"%02x",call_ev[i%CALL_EV].d[k]);
  seq_putc(m,'\n');
 }
 spin_unlock(&call_lock);
 return 0;
}
static int calls_open(struct inode *inode,struct file *f){return single_open(f,calls_show,NULL);}
static int calls1_show(struct seq_file *m,void *v)
{
 u32 i,k;
 spin_lock(&call_lock);
 for(i=call1_seq>CALL_EV?call1_seq-CALL_EV:0;i<call1_seq;i++){
  seq_printf(m,"%u %u ",call1_ev[i%CALL_EV].seq,call1_ev[i%CALL_EV].ms);
  for(k=0;k<call1_ev[i%CALL_EV].n;k++)seq_printf(m,"%02x",call1_ev[i%CALL_EV].d[k]);
  seq_putc(m,'\n');
 }
 spin_unlock(&call_lock);
 return 0;
}
static int calls1_open(struct inode *inode,struct file *f){return single_open(f,calls1_show,NULL);}
static const struct file_operations calls1_fops={.owner=THIS_MODULE,.open=calls1_open,.read=seq_read,.llseek=seq_lseek,.release=single_release};
static ssize_t calls_write(struct file *f,const char __user *u,size_t n,loff_t *o)
{
 static DEFINE_MUTEX(lock);static char c[720];size_t l,i,all=n;guard(mutex)(&lock);
 if(n<4||n>=sizeof(c))return -EINVAL;
 if(copy_from_user(c,u,n))return -EFAULT;
 c[n]=0;if(c[n-1]=='\n')c[--n]=0;
 if(READ_ONCE(call_want))return -EBUSY;
 if(!strcmp(c,"answer")){call_ipc1=0;WRITE_ONCE(call_want,2);}
 else if(!strcmp(c,"hangup")){call_ipc1=0;WRITE_ONCE(call_want,3);}
 /* d18: the same commands on SIM2's port */
 else if(!strcmp(c,"answer1")||!strcmp(c,"hangup1")){if(!q1_ipc1_available())return -EAGAIN;call_ipc1=1;WRITE_ONCE(call_want,c[0]=='a'?2:3);}
 else if(!strncmp(c,"imsch ",6)){u32 ch;if(kstrtou32(c+6,0,&ch)||ch>7)return -EINVAL;WRITE_ONCE(dpm_ims_ch,ch);return all;}
 else if(!strncmp(c,"raw ",4)||!strncmp(c,"raw1 ",5)){ /* raw[1] MMSSTT[DATA...]: one SIPC command in hex; raw1: on SIM2's port */
  size_t at=c[3]=='1'?5:4;l=n-at;if(l<6||(l&1)||l/2>sizeof(call_raw)||hex2bin(call_raw,c+at,l/2))return -EINVAL;
  if(call_raw[0]==5 && call_raw[2]==3 && (call_raw[1]==2 || call_raw[1]==3 || (call_raw[1]==1 && (at==5 || (l/2>5 && call_raw[5]))))){	/* only with sim_lock_v1; a PUK also for SIM1: older services put it into the wrong place */
   memzero_explicit(c,sizeof(c));memzero_explicit(call_raw,sizeof(call_raw));return -EINVAL;
  }
  if(at==5 && !q1_ipc1_available())return -EAGAIN;
  if(mode_command(call_raw[0],call_raw[1])){
   struct d17_pair pair;
   unsigned int lane=at==5;
   if(d17_view(&pair,lane))return -EAGAIN;
   mode_ticket.key=n86_key(&pair,lane);
   if(!mode_key_valid(mode_ticket.key))return -EAGAIN;
   mode_ticket.accepted_ns=ktime_get_boottime_ns();
  }
  call_raw_n=(u32)(l/2-3);call_raw_ipc1=at==5;smp_store_release(&call_want,4U);
 }else if(!strncmp(c,"dial ",5)||!strncmp(c,"dial1 ",6)){u32 at1=c[4]=='1'?1:0;if(at1&&!q1_ipc1_available())return -EAGAIN;call_ipc1=at1;if(at1){memmove(c+5,c+6,n-5);n--;}
  l=n-5;if(l<1||l>30)return -EINVAL;
  for(i=0;i<l;i++)if(!((c[5+i]>='0'&&c[5+i]<='9')||c[5+i]=='*'||c[5+i]=='#'||(c[5+i]=='+'&&!i)))return -EINVAL;
  memset(call_dial,0,sizeof(call_dial));call_dial[1]=1;call_dial[3]=(u8)l;call_dial[4]=c[5]=='+'?0x11:0x21;memcpy(call_dial+5,c+5,l);
  smp_wmb();WRITE_ONCE(call_want,1);
 }else return -EINVAL;
 memzero_explicit(c,sizeof(c));
 md_wake_thread();
 return all;
}
static const struct file_operations calls_fops={.owner=THIS_MODULE,.open=calls_open,.read=seq_read,.llseek=seq_lseek,.release=single_release,.write=calls_write};
/* n059: the access point of the internet session. Write "TYPE APN [USER PASS] [reopen]": TYPE ip, ipv6 or ipv4v6
 * (0d01 type 02/05/06, as the stock RIL's IpcTxDefinePdpContext maps them), "-" for an empty user or password;
 * "reopen" closes an open session so that it opens again with it. Read: the current one, credentials as lengths. */
static int apn_show(struct seq_file *m,void *v)
{
 char a[101];unsigned long f;u32 ulen,plen;
 const u8 *def,*act;u8 type,auth;
 spin_lock_irqsave(&pdn_apn_lock,f);
 /* This file is about SIM1, also while SIM2 has the session. */
 def=READ_ONCE(pdn_lane)&&d18_saved?d18_save_def:pdn_define;act=def==pdn_define?pdn_activate:d18_save_act;
 memcpy(a,def+3,100);a[100]=0;type=def[2];auth=act[2];ulen=strnlen((const char*)act+6,100);plen=strnlen((const char*)act+106,100);
 spin_unlock_irqrestore(&pdn_apn_lock,f);
 seq_printf(m,"type=0x%02x apn=%s auth=0x%02x user_len=%u pass_len=%u pending=%u set=%u reopen=%u\n",type,a,auth,ulen,plen,
            READ_ONCE(pdn_apn_pending),pdn_apn_set,READ_ONCE(pdn_apn_reopen));
 return 0;
}
static int apn_open(struct inode *inode,struct file *f){return single_open(f,apn_show,NULL);}
static ssize_t apn_write(struct file *f,const char __user *u,size_t n,loff_t *o)
{
 char c[320],*p=c,*w[5];u32 k=0,i,reopen=0;u8 type;unsigned long fl;
 if(!n||n>=sizeof(c))return -EINVAL;
 if(copy_from_user(c,u,n))return -EFAULT;
 c[n]=0;
 while(k<5&&(w[k]=strsep(&p," \t\n"))){if(*w[k])k++;}
 if(k&&!strcmp(w[k-1],"reopen")){reopen=1;k--;}
 if(k!=2&&k!=4)return -EINVAL;
 if(!strcmp(w[0],"ip"))type=0x02;else if(!strcmp(w[0],"ipv6"))type=0x05;else if(!strcmp(w[0],"ipv4v6"))type=0x06;else return -EINVAL;
 for(i=1;i<k;i++){
  size_t l=strlen(w[i]);u32 j;
  if(!l||l>99)return -EINVAL;
  for(j=0;j<l;j++)if(w[i][j]<0x21||w[i][j]>0x7e)return -EINVAL;
 }
 spin_lock_irqsave(&pdn_apn_lock,fl);
 if(smp_load_acquire(&d18_want)||READ_ONCE(d18_named_open)){
  spin_unlock_irqrestore(&pdn_apn_lock,fl);
  memzero_explicit(c,sizeof(c));return -EBUSY;
 }
 memset(&pdn_apn_new,0,sizeof(pdn_apn_new));pdn_apn_new.type=type;/* "-" names none: the network gives its default for the card */
 if(strcmp(w[1],"-"))strscpy(pdn_apn_new.apn,w[1],sizeof(pdn_apn_new.apn));
 if(k==4){
  if(strcmp(w[2],"-"))strscpy(pdn_apn_new.user,w[2],sizeof(pdn_apn_new.user));
  if(strcmp(w[3],"-"))strscpy(pdn_apn_new.pass,w[3],sizeof(pdn_apn_new.pass));
 }
 pdn_apn_new.auth=(pdn_apn_new.user[0]||pdn_apn_new.pass[0])?0x13:0;
 WRITE_ONCE(pdn_apn_pending,1);if(reopen)WRITE_ONCE(pdn_apn_reopen,1);
 spin_unlock_irqrestore(&pdn_apn_lock,fl);
 memzero_explicit(c,sizeof(c));
 return n;
}
/* d18: "1 TYPE APN [USER PASS]" selects SIM2 for the internet session, "0" SIM1 again. Read: the state, no addresses. */
static int d18_show(struct seq_file *m,void *v)
{
 seq_printf(m,"lane=%u cid=%u netif=%u phase=%u want=%u step=%u fail=%u switches=%u get=%x/%u verdict=%x/%u map=%u/%u st=%u",
  READ_ONCE(pdn_lane),pdn_cid,READ_ONCE(pdn_netif),pdn_phase,READ_ONCE(d18_want),d18_step,d18_fail,d18_switches,
  READ_ONCE(d18_rx_get),d18_rx_get_n,READ_ONCE(d18_rx_verdict),d18_rx_verdict_n,READ_ONCE(d18_map_netif),d18_map_n,d18_st_n);
 {u32 i,k=min(d18_st_n,8U);for(i=0;i<k;i++)seq_printf(m," %06x",d18_st[(d18_st_n-k+i)%8]);}
 {u64 t=READ_ONCE(d18_sig2_ns),now=ktime_get_boottime_ns();
  seq_printf(m," ims2=%u/%u/%u map3=%u/%u",dpm_ims2?1U:0U,READ_ONCE(dpm_ims2_ch),READ_ONCE(ims2_cfg_n),READ_ONCE(d18_map3_netif),d18_map3_n);
  seq_printf(m," sms2=%u sig2=%u/%u/%u/%u/%llu",d18_sms2_n,d18_sig2_count,d18_sig2_n,d18_sig2_gsm,d18_sig2_lte,t&&now>=t?div_u64(now-t,1000000):~0ULL);}
 d18_named_show(m);
 seq_putc(m,'\n');return 0;
}
static int d18_open(struct inode *inode,struct file *f){return single_open(f,d18_show,NULL);}
static ssize_t d18_write(struct file *f,const char __user *u,size_t n,loff_t *o)
{
 static DEFINE_MUTEX(writer);
 char c[320],*p=c,*w[5];u32 k=0,i;
 if(!n||n>=sizeof(c))return -EINVAL;
 if(copy_from_user(c,u,n))return -EFAULT;
 c[n]=0;
 guard(mutex)(&writer);
 if(smp_load_acquire(&d18_want))return -EBUSY;
 if(memchr(c,0,n))return -EINVAL;
 if(n>2&&c[0]=='0'&&c[1]==' '){
  int ret=primary_words(c,n,w)?d18_submit_primary(w[0],w[1],w[2]):-EINVAL;
  memzero_explicit(c,sizeof(c));
  if(ret)return ret;
  return n;
 }
 while(k<5&&(w[k]=strsep(&p," \t\n"))){if(*w[k])k++;}
 /* "reopen": close SIM2's open session and open it again. SIM1's has its own command, see apn. */
 if(k==1&&!strcmp(w[0],"reopen")){
  if(!READ_ONCE(pdn_lane)||READ_ONCE(pdn_phase)<4||READ_ONCE(d18_step))return -EAGAIN;
  WRITE_ONCE(d18_reopen,1);md_wake_thread();return n;
 }
 if(k==1&&!strcmp(w[0],"0")){smp_store_release(&d18_want,2U);md_wake_thread();return n;}
 if((k!=3&&k!=5)||strcmp(w[0],"1"))return -EINVAL;
 memset(&d18_new,0,sizeof(d18_new));
 if(!strcmp(w[1],"ip"))d18_new.type=0x02;else if(!strcmp(w[1],"ipv6"))d18_new.type=0x05;else if(!strcmp(w[1],"ipv4v6"))d18_new.type=0x06;else return -EINVAL;
 for(i=2;i<k;i++){size_t l=strlen(w[i]);u32 j;if(!l||l>99)return -EINVAL;for(j=0;j<l;j++)if(w[i][j]<0x21||w[i][j]>0x7e)return -EINVAL;}
 strscpy(d18_new.apn,w[2],sizeof(d18_new.apn));
 if(k==5){if(strcmp(w[3],"-"))strscpy(d18_new.user,w[3],sizeof(d18_new.user));if(strcmp(w[4],"-"))strscpy(d18_new.pass,w[4],sizeof(d18_new.pass));}
 d18_new.auth=(d18_new.user[0]||d18_new.pass[0])?0x13:0;
 memzero_explicit(c,sizeof(c));
 if(!q1_ipc1_available())return -EAGAIN;
 smp_store_release(&d18_want,1U);md_wake_thread();
 return n;
}
static const struct file_operations d18_fops={.owner=THIS_MODULE,.open=d18_open,.read=seq_read,.llseek=seq_lseek,.release=single_release,.write=d18_write};
static const struct file_operations apn_fops={.owner=THIS_MODULE,.open=apn_open,.read=seq_read,.llseek=seq_lseek,.release=single_release,.write=apn_write};
static int cmds_show(struct seq_file *m,void *v)
{
 u32 i;
 for(i=0;i<CMD_SEEN&&cmd_seen[i].n;i++)seq_printf(m,"%u %04x/%u n=%u first=%u last=%u\n",cmd_seen[i].key>>24,(cmd_seen[i].key>>8)&0xffff,cmd_seen[i].key&0xff,cmd_seen[i].n,cmd_seen[i].first,cmd_seen[i].last);
 return 0;
}
static int card_log_show(struct seq_file *m,void *v)
{
 u32 i;
 spin_lock(&call_lock);
 for(i=card_log_seq>CARD_LOG?card_log_seq-CARD_LOG:0;i<card_log_seq;i++){
  u32 k=i%CARD_LOG;
  seq_printf(m,"%u ms=%u channel=%u %02x%02x/%u n=%u mseq=%u aseq=%u word=%02x part=%02x\n",i+1,card_log[k].ms,card_log[k].port,
             card_log[k].main,card_log[k].sub,card_log[k].type,card_log[k].n,card_log[k].mseq,card_log[k].aseq,card_log[k].word,card_log[k].part);
 }
 spin_unlock(&call_lock);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(card_log);
static int cmds_open(struct inode *inode,struct file *f){return single_open(f,cmds_show,NULL);}
static const struct file_operations cmds_fops={.owner=THIS_MODULE,.open=cmds_open,.read=seq_read,.llseek=seq_lseek,.release=single_release};
/* One read for the local IMS service. No seekable seq_file cache. */
static ssize_t ims_me_read(struct file *f,char __user *dst,size_t n,loff_t *offset)
{
 char out[64];
 unsigned int len;
 ssize_t result;

 if(*offset || !n)return 0;
 if(n<sizeof(out))return -EINVAL;
 spin_lock(&q1_me_lock);
 len=ims_me_take(&q1_me,READ_ONCE(q1_live.cap.owner_epoch),ktime_get_boottime_ns(),out);
 spin_unlock(&q1_me_lock);
 result=simple_read_from_buffer(dst,n,offset,out,len);
 memzero_explicit(out,sizeof(out));
 return result;
}
static const struct file_operations ims_me_fops={.owner=THIS_MODULE,.open=nonseekable_open,.read=ims_me_read};
static int voice_pref_show(struct seq_file *m,void *unused)
{
 struct voice_pref_result r;
 unsigned int phase;
 spin_lock(&q1_voice_lock);
 r=q1_voice_pref.last;
 spin_unlock(&q1_voice_lock);
 phase=voice_pref_phase_at(&r,READ_ONCE(q1_live.cap.owner_epoch),ktime_get_boottime_ns());
 seq_printf(m,"id=%llu mseq=%u phase=%u eutran=%d utran=%d sent_ns=%llu received_ns=%llu\n",
            r.id,r.seq,phase,phase==VP_REPLY?(int)r.eutran:-1,phase==VP_REPLY?(int)r.utran:-1,
            r.sent_ns,r.received_ns);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(voice_pref);
static int vops_show(struct seq_file *m,void *unused)
{
 struct reg_vops domains[2];
 unsigned int i;
 spin_lock(&q1_vops_lock);
 memcpy(domains,q1_vops,sizeof(domains));
 spin_unlock(&q1_vops_lock);
 for(i=0;i<ARRAY_SIZE(domains);i++)
  seq_printf(m,"domain=%u registration=%d volte_support=%d\n",
             i+2,domains[i].registration,domains[i].support);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(vops);
/* Read-only, aggregate path samples. Never touch MMIO, payload,
 * addresses, APN, or other reports from this reader. The poll and
 * activation fields can advance independently of the locked TX cut. */
static int dpm_path_v1_show(struct seq_file *m,void *unused)
{
 struct dpm_path_samples p;
 struct dpm_addr_samples a;
 u32 tx,errors,lost;

 spin_lock_bh(&dpm_lock);
 p=dpm_path;
 a=dpm_addr;
 tx=pdn_tx_n;
 errors=pdn_tx_err;
 lost=dpm_lost;
 spin_unlock_bh(&dpm_lock);

 seq_printf(m,"v=1 tx=%u tx_err=%u lost=%u pre_empty=%u pre_busy=%u pre_unsynced=%u pre_used=%u\n",
            tx,errors,lost,p.empty,p.busy,p.unsynced,p.last_used);
 seq_printf(m,"isolated_drained=%u isolated_waiting=%u late4=%u late6=%u\n",
            p.isolated_drained,p.isolated_waiting,READ_ONCE(pdn_late4),READ_ONCE(pdn_late6));
 seq_printf(m,"rx=%u bad=%u multi=%u polls=%u reorder=%u reload=%u reopen=%u renewed=%u unanswered=%u\n",
            READ_ONCE(dpm_rx_pd),READ_ONCE(dpm_rx_bad),READ_ONCE(dpm_rx_multi),
            READ_ONCE(dpm_polls),READ_ONCE(dpm_ig),READ_ONCE(dpm_reload),READ_ONCE(pdn_reopen),READ_ONCE(pdn_renewed),
            READ_ONCE(pdn_unanswered));
 seq_printf(m,"lane=%u phase=%u cfg4=%u cfg6=%u prefix=%u rs=%u ra=%u\n",
            READ_ONCE(pdn_lane),READ_ONCE(pdn_phase),READ_ONCE(pdn_v4_ok),
            READ_ONCE(pdn_v6_ok),READ_ONCE(pdn_prefix_ok),READ_ONCE(pdn_rs),READ_ONCE(pdn_ra));
 seq_printf(m,"published=%u alias_err=%u bound=%u selected_pio=%u pio=%u withdrawn=%u deprecated=%u invalid=%u no_auto=%u drift=%u post=%u\n",
            a.published,a.alias_err,a.bound,a.selected_pio,a.pio,a.withdrawn,
            a.deprecated,a.invalid,a.no_auto,a.drift,a.post);
 seq_printf(m,"same6=%u other6=%u unknown6=%u v4=%u unclassified=%u tx_ch=%u ra_ch=%u\n",
            a.same6,a.other6,a.unknown6,a.v4,a.unclassified,a.tx_ch,a.ra_ch);
 seq_printf(m,"rx_buffers=%u hold=%u hold_max=%u late=%u late_passed=%u twice=%u sn_lost=%u sn_holes=%u\n",READ_ONCE(dpm_bat_n),READ_ONCE(dpm_bat_rel.done),
            READ_ONCE(dpm_bat_rel.hold),READ_ONCE(dpm_rx_dp),READ_ONCE(dpm_late_up),
            READ_ONCE(dpm_rx_twice),READ_ONCE(dpm_sn_lost),READ_ONCE(dpm_sn_holes));
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(dpm_path_v1);

static int reports_show(struct seq_file *m,void *v)
{
 u32 i,k;
 spin_lock(&call_lock);
 for(i=rep_seq>REP_N?rep_seq-REP_N:0;i<rep_seq;i++){
  seq_printf(m,"%u %u %04x ",rep_ev[i%REP_N].seq,rep_ev[i%REP_N].ms,rep_ev[i%REP_N].cmd);
  for(k=0;k<rep_ev[i%REP_N].n;k++){u8 c=rep_ev[i%REP_N].d[k];if(c>=32&&c<127)seq_putc(m,c);else if(c)seq_printf(m,"\\%02x",c);else if(k>8)break;}
  seq_putc(m,'\n');
 }
 spin_unlock(&call_lock);
 for(i=pdn_hist_n>16?pdn_hist_n-16:0;i<pdn_hist_n;i++)seq_printf(m,"pdn %u status=%06x rx=%u\n",pdn_hist[i%16].ms,pdn_hist[i%16].v,pdn_hist[i%16].rx);
 seq_printf(m,"dpm rx=%u bad=%u lost=%u polls=%u reorder=%u reload=%u reopen=%u\n",dpm_rx_pd,dpm_rx_bad,dpm_lost,dpm_polls,dpm_ig,dpm_reload,pdn_reopen);
 seq_printf(m,"ims phase=%u opens=%u ch=%u rx_by_ch=%u,%u,%u,%u,%u,%u,%u,%u\n",ims_phase,ims_opens,dpm_ims_ch,dpm_ch_n[0],dpm_ch_n[1],dpm_ch_n[2],dpm_ch_n[3],dpm_ch_n[4],dpm_ch_n[5],dpm_ch_n[6],dpm_ch_n[7]);
 for(i=0;i<q1_reg_n;i++)seq_printf(m,"reg %u domain=%u state=%u act=%u cause=%u\n",q1_reg[i].ms,q1_reg[i].dom,q1_reg[i].state,q1_reg[i].act,q1_reg[i].cause);
 return 0;
}
static int reports_open(struct inode *inode,struct file *f){return single_open(f,reports_show,NULL);}
static int sec_show(struct seq_file *m,void *v)
{
 u32 i,k;
 spin_lock(&call_lock);
 for(i=sec_seq>SEC_N?sec_seq-SEC_N:0;i<sec_seq;i++){
  seq_printf(m,"%u %u ipc%u %02x%02x/%u ",sec_ev[i%SEC_N].seq,sec_ev[i%SEC_N].ms,sec_ev[i%SEC_N].port,sec_ev[i%SEC_N].main,sec_ev[i%SEC_N].sub,sec_ev[i%SEC_N].type);
  for(k=0;k<sec_ev[i%SEC_N].n;k++)seq_printf(m,"%02x",sec_ev[i%SEC_N].d[k]);
  seq_putc(m,'\n');
 }
 spin_unlock(&call_lock);
 return 0;
}
static int sec_open(struct inode *inode,struct file *f){return single_open(f,sec_show,NULL);}
static const struct file_operations sec_fops={.owner=THIS_MODULE,.open=sec_open,.read=seq_read,.llseek=seq_lseek,.release=single_release};
static const struct file_operations reports_fops={.owner=THIS_MODULE,.open=reports_open,.read=seq_read,.llseek=seq_lseek,.release=single_release};
#include "d17_show.inc"
#include "primary_ps_show.inc"
#include "d17_nr_show.inc"
#include "d17_radio_show.inc"
#include "mode_show.inc"
static int query_guard_v1_show(struct seq_file *m, void *unused)
{
 unsigned int error[2],phase[2];
 (void)unused;
 spin_lock(&d17_home_lock);
 error[0]=home_last_failure[0];error[1]=home_last_failure[1];
 phase[0]=d17_home[0].phase;phase[1]=d17_home[1].phase;
 spin_unlock(&d17_home_lock);
 seq_printf(m,"version=1 wait_ticks=%u dropped=%u mode_late=%u home_late=%u "
            "home1=%u home2=%u last_reject1=%u last_reject2=%u\n",
            READ_ONCE(mode_wait_ticks),READ_ONCE(mode_drops),READ_ONCE(mode_late),
            READ_ONCE(home_late),phase[0],phase[1],error[0],error[1]);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(query_guard_v1);
static int data_start_v1_show(struct seq_file *m, void *unused)
{
 unsigned long flags;
 bool closed,staged,taken;
 u32 reason,released;
 u64 age,held;
 (void)unused;
 spin_lock_irqsave(&pdn_apn_lock,flags);
 staged=!!d18_first.accepted;
 closed=!!d18_first.closed;
 taken=!!d18_first_taken;
 reason=d18_first.reason;
 age=d18_first.age_ns;
 held=d18_first.held_ns;
 released=d18_first.released;
 spin_unlock_irqrestore(&pdn_apn_lock,flags);
 seq_printf(m,"version=1 staged=%u closed=%u taken=%u rolled1=%u rolled2=%u "
            "reassigned1=%u reassigned2=%u denied1=%u denied2=%u early=%u early_ms=%u "
            "first_reason=%u first_age_ms=%u first_held_ms=%u first_released=%u\n",
            staged,closed,taken,READ_ONCE(mode_rolled[0]),READ_ONCE(mode_rolled[1]),
            READ_ONCE(mode_reallocated[0]),READ_ONCE(mode_reallocated[1]),
            READ_ONCE(mode_exhausted[0]),READ_ONCE(mode_exhausted[1]),
            READ_ONCE(d18_early_count),READ_ONCE(d18_early_ms),
            reason,(u32)min_t(u64,div_u64(age,1000000),~0U),
            (u32)min_t(u64,div_u64(held,1000000),~0U),released);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(data_start_v1);
#include "ims1_session_show.inc"
#include "ims2_session_show.inc"
#include "dds_observer_show.inc"
#include "d17_home_show.inc"
#include "d17_head_show.inc"
#include "d17_local.inc"
#include "d17_lookup.inc"
#include "d17_settings.inc"
static void session_files(void)
{
 if(IS_ERR_OR_NULL(sms_dir))return;
 debugfs_create_file("state",0400,sms_dir,NULL,&session_fops);
 debugfs_create_file("sim2_v2",0400,sms_dir,NULL,&sim2_v2_fops);
 debugfs_create_file("sim2_signal_v1",0400,sms_dir,NULL,&sim2_signal_v1_fops);
 debugfs_create_file("sim2_nr_v1",0400,sms_dir,NULL,&sim2_nr_v1_fops);
 debugfs_create_file("radio_evidence_v1",0400,sms_dir,NULL,&radio_evidence_v1_fops);
 debugfs_create_file("net_mode1_v1",0400,sms_dir,NULL,&net_mode1_v1_fops);
 debugfs_create_file("net_mode2_v1",0400,sms_dir,NULL,&net_mode2_v1_fops);
 debugfs_create_file("net_nr_config1_v1",0400,sms_dir,NULL,&net_nr_config1_v1_fops);
 debugfs_create_file("net_nr_config2_v1",0400,sms_dir,NULL,&net_nr_config2_v1_fops);
 debugfs_create_file("ims1_session_v1",0400,sms_dir,NULL,&ims1_session_v1_fops);
 debugfs_create_file("ims1_guard_v1",0400,sms_dir,NULL,&ims1_guard_v1_fops);
 debugfs_create_file("ims2_session_v1",0400,sms_dir,NULL,&ims2_session_v1_fops);
 debugfs_create_file("dual_v1",0400,sms_dir,NULL,&dual_v1_fops);
 debugfs_create_file("home_v1",0400,sms_dir,NULL,&home_v1_fops);
 debugfs_create_file("home_head_v1",0400,sms_dir,NULL,&home_head_v1_fops);
 debugfs_create_file("home_request_v1",0200,sms_dir,NULL,&d17_lookup_fops);
 debugfs_create_file("sim2_verify_v1",0200,sms_dir,NULL,&d17_local_fops);
 debugfs_create_file("sim2_settings_v1",0200,sms_dir,NULL,&s2_settings_fops);
 debugfs_create_file("sim2_result_v1",0400,sms_dir,NULL,&sim2_result_v1_fops);
 debugfs_create_file("sim_lock_v1",0600,sms_dir,NULL,&sim_lock_fops);
 aud_files();
 debugfs_create_file("dpm_path_v1",0400,sms_dir,NULL,&dpm_path_v1_fops);
 debugfs_create_file("reports",0400,sms_dir,NULL,&reports_fops);
 debugfs_create_file("ims_me",0400,sms_dir,NULL,&ims_me_fops);
 debugfs_create_file("voice_pref",0400,sms_dir,NULL,&voice_pref_fops);
 debugfs_create_file("vops",0400,sms_dir,NULL,&vops_fops);
 debugfs_create_file("sec",0400,sms_dir,NULL,&sec_fops);
 debugfs_create_file("cmds",0400,sms_dir,NULL,&cmds_fops);
 debugfs_create_file("card_reports",0400,sms_dir,NULL,&card_log_fops);
 debugfs_create_file("calls",0600,sms_dir,NULL,&calls_fops);
 debugfs_create_file("apn",0600,sms_dir,NULL,&apn_fops);
 debugfs_create_file("data_lane",0600,sms_dir,NULL,&d18_fops);
 debugfs_create_file("first_internet_v1",0600,sms_dir,NULL,&first_internet_fops);
 debugfs_create_file("resume_internet_v1",0600,sms_dir,NULL,&resume_internet_fops);
 debugfs_create_file("resume_status_v1",0400,sms_dir,NULL,&resume_status_fops);
 debugfs_create_file("dds_events_v1",0400,sms_dir,NULL,&dds_events_v1_fops);
 debugfs_create_file("query_guard_v1",0400,sms_dir,NULL,&query_guard_v1_fops);
 debugfs_create_file("data_start_v1",0400,sms_dir,NULL,&data_start_v1_fops);
 debugfs_create_file("calls1",0400,sms_dir,NULL,&calls1_fops);
 debugfs_create_bool("stop",0600,sms_dir,&session_stop);
}
static int svc_preload(void)
{
 struct dentry *d;int ret;
 if(!service_continuity_enable)return 0;
 if(svc_prepared||rt_loaded||ready_started||post_started)return -EPROTO;
 svc_preload_begin=ktime_get_ns();
 /* This module holds no file of any phone. Without the image which the
  * starter reads from the phone's own partitions there is nothing to serve. */
 if(!nv_general){pr_err("a22x_nv: no image of the phone's modem files, the modem cannot be served\n");return -ENODATA;}
 d=debugfs_create_file("service-continuity",0400,root,NULL,&svc_status_fops);
 if(IS_ERR_OR_NULL(d))return d?PTR_ERR(d):-ENOMEM;
 ret=terminal_prepare();if(ret)return ret;
 svc_terminal_armed=1;
 ret=system0_preload();if(ret)return ret;
 q0_live.on_aud_rx=aud_deliver;
 ret=ccism0_preload();if(ret)return ret;
 rt_loaded=1;svc_prepared=1;
 t18_early();
 dpm_start();sms_box_start();session_files();
 svc_preload_end=ktime_get_ns();return 0;
}
/* T16: dense read-only witness of the last moments before the modem fault.
 * A kthread samples AP-visible MMIO words every ~0.2 ms from HS2 entry to the end
 * of the READY window and keeps only changes; the list goes to the kernel log at
 * KERN_DEBUG. No register is written. Words:
 *  w0 GPIO DIN 77,78 (SIM hot-plug)        w1 GPIO DIN 120,123 (SIM2/SIM1 SRST)
 *  w2 GPIO DIN 143,144 (SRCLKENA0/1)       w3 GPIO DIN 166..187 (BPI_BUS0..21)
 *  w4 SPM SRC_REQ_STA_0 & 0x77 (MD requests) w5 SPM PCM_REG13 MD/RC bits
 *  w6 RC_FSM_STA_0  w7 RC_CMD_STA_0  w8 RC_CMD_STA_1 */
#include <linux/kthread.h>
#include <linux/i2c.h>
#include <linux/regmap.h>
#include <linux/of_platform.h>
#include <linux/mfd/mt6397/core.h>
#define T16_MAX 2000U
struct t16_ev{u64 ns;u32 w[15];};
/* T17: w9 VRF18_MON w10 VFE28_MON w11 VA09_MON w12 VPU_VOSEL_DA w13 VRFCK_MON (MT6359, regmap reads)
 * w14 MT6360 BUCK2 EN_CTRL2 (status bit2). Read only while SRCLKENA1 is low and for 80 ms after. */
static struct regmap *t17_pmic,*t17_mt6360;static struct device *t17_pdev,*t17_idev;
static struct t16_ev *t16_buf;static u32 t16_n,t16_samples,t16_drop;static u64 t16_maxgap;
static void __iomem *t16_gpio,*t16_spm,*t16_rc;static struct task_struct *t16_task;
static void t16_read(u32 *w)
{
 w[0]=readl(t16_gpio+0x220)&(BIT(13)|BIT(14));
 w[1]=readl(t16_gpio+0x230)&(BIT(24)|BIT(27));
 w[2]=readl(t16_gpio+0x240)&(BIT(15)|BIT(16));
 w[3]=readl(t16_gpio+0x250)&0x0fffffc0U;
 w[4]=readl(t16_spm+0x114)&0x77U;
 w[5]=readl(t16_spm+0x110)&(BIT(2)|BIT(5)|BIT(9)|BIT(30));
 w[6]=readl(t16_rc+0x100);w[7]=readl(t16_rc+0x104);w[8]=readl(t16_rc+0x108);
}
static void t17_read(u32 *w)
{
 static const u16 reg[5]={0x1bb0,0x14a8,0x1c44,0x14a6,0x1d20}; /* T18: w10 is VPU_MON */unsigned int v,i;
 for(i=0;i<5;i++)w[9+i]=(t17_pmic&&!regmap_read(t17_pmic,reg[i],&v))?v:0xdead0000U;
 w[14]=(t17_mt6360&&!regmap_read(t17_mt6360,0x127,&v))?v:0xdead0000U;
}
static void t17_bind(void)
{
 struct device_node *node;struct platform_device *pdev;struct mt6397_chip *chip;
 for_each_compatible_node(node,NULL,"mediatek,mt6359"){
  if(!of_device_is_available(node))continue;
  pdev=of_find_device_by_node(node);if(!pdev)continue;
  if(!pdev->dev.driver||strcmp(pdev->dev.driver->name,"mt6397")||t17_pdev){put_device(&pdev->dev);continue;}
  t17_pdev=&pdev->dev;
 }
 if(t17_pdev){chip=dev_get_drvdata(t17_pdev);if(chip&&chip->regmap)t17_pmic=chip->regmap;}
 node=of_find_node_by_path("/i2c@11e01000/pmic@34");
 if(node){t17_idev=bus_find_device_by_of_node(&i2c_bus_type,node);of_node_put(node);}
 if(t17_idev)t17_mt6360=dev_get_regmap(t17_idev,NULL);
}
static int t16_fn(void *unused)
{
 u32 last[15]={0},cur[15]={0};u64 prev=ktime_get_ns(),hot=0;bool first=true;
 (void)unused;
 while(!kthread_should_stop()){
  u64 now;t16_read(cur);now=ktime_get_ns();
  if(!(cur[2]&BIT(16)))hot=now+80000000ULL;
  if(first||now<hot){t17_read(cur);now=ktime_get_ns();}
  if(now-prev>t16_maxgap)t16_maxgap=now-prev;
  prev=now;t16_samples++;
  if(first||memcmp(cur,last,sizeof(cur))){
   if(t16_n<T16_MAX){t16_buf[t16_n].ns=now;memcpy(t16_buf[t16_n].w,cur,sizeof(cur));t16_n++;}else t16_drop++;
   memcpy(last,cur,sizeof(cur));first=false;
  }
  usleep_range(150,250);
 }
 return 0;
}
/* T19: bind and the single stock PMIC setting are done in the preload phase, long before HS2,
 * with no console output on the HS2 path (T18b showed the first post-HS2 request order is sensitive
 * to a few ms there). Values are printed at the end. */
static unsigned int t18_en,t18_mode,t18_cfg0,t18_cfg1;static int t18_rc[3]={-1,-1,-1};static u64 t18_ns;
static void t18_early(void)
{
 t17_bind();
 if(!t17_pmic)return;
 regmap_read(t17_pmic,0x1494,&t18_en);regmap_read(t17_pmic,0x14a0,&t18_mode);t18_rc[0]=regmap_read(t17_pmic,0x149a,&t18_cfg0);
 t18_rc[1]=regmap_update_bits(t17_pmic,0x149a,0x0002,0x0002);t18_rc[2]=regmap_read(t17_pmic,0x149a,&t18_cfg1);t18_ns=ktime_get_ns();
}
static void t16_start(void)
{
 if(t16_task||t16_buf)return;
 t16_buf=kvcalloc(T16_MAX,sizeof(*t16_buf),GFP_KERNEL);
 t16_gpio=ioremap(0x10005000,0x400);t16_spm=ioremap(0x10006000,0x200);t16_rc=ioremap(0x1000f800,0x200);
 if(!t16_buf||!t16_gpio||!t16_spm||!t16_rc){pr_info("a22x_t16 setup failed\n");return;}
 (void)t16_fn; /* the boot diagnostics sampler is not run by the everyday service */
}
static void t16_stop(void)
{
 u32 i;
 dpm_stop();sms_box_stop();usip_close();
 if(t16_task){kthread_stop(t16_task);t16_task=NULL;}
 {u32 k;for(k=0;k<q1_wr_n;k+=8){char l[160];int m=0;u32 j;for(j=k;j<k+8&&j<q1_wr_n;j++)m+=scnprintf(l+m,sizeof(l)-m," %u:%u",q1_wr_ms[j],q1_wr_at[j]);printk(KERN_DEBUG "a22x_t20 q1wr%s\n",l);}}
 {u32 k;for(k=0;k<q1_reg_n;k+=6){char l[200];int m=0;u32 j;for(j=k;j<k+6&&j<q1_reg_n;j++)m+=scnprintf(l+m,sizeof(l)-m," %u:d%u/s%u/a%u/c%u",q1_reg[j].ms,q1_reg[j].dom,q1_reg[j].state,q1_reg[j].act,q1_reg[j].cause);pr_info("a22x_t20 reg%s\n",l);}}
 pr_info("a22x_t20 sink count=%u unrecorded=%u q1_count=%u blocked=%u rx=%u\n",q1_sunk,q1_sunk_unrecorded,q1_live.count,q1_live.blocked,q1_live.rx);
 pr_info("a22x_t20 sms_box seen=%u acked=%u full=%u bad=%u ack_code=0x%x\n",sms_box_seq,sms_box_acked,sms_box_full,sms_box_bad,sms_box_code);
 pr_info("a22x_t20 sms_in count=%u\n",sms_in_n);
 pr_info("a22x_t20 sms phase=%u get_ms=%lld\n",sms_phase,sms_get_ns?div_s64(sms_get_ns-q1_ap_first_ns,1000000):-1LL);
 pr_info("a22x_t18 VPU early_ns=%llu bind pmic=%d mt6360=%d op_en=0x%x op_mode=0x%x op_cfg before=0x%x after=0x%x rc=%d/%d/%d\n",t18_ns,t17_pmic!=NULL,t17_mt6360!=NULL,t18_en,t18_mode,t18_cfg0,t18_cfg1,t18_rc[0],t18_rc[1],t18_rc[2]);
 if(t16_buf&&t16_n){
  printk(KERN_INFO "a22x_t16 hs2_ns=%llu events=%u samples=%u dropped=%u maxgap_ns=%llu\n",svc_hs2_ns,t16_n,t16_samples,t16_drop,t16_maxgap);
  {
   /* Bounded dump: the first 40 changes, then the window around the last served FS request
    * (2 s before to 0.5 s after), at most 700 lines in total. */
   u64 ref=terminal_last_success?terminal_last_success:ktime_get_ns();u32 printed=0;
   for(i=0;i<t16_n&&printed<500U;i++){
    const struct t16_ev *e=&t16_buf[i];
    if(i>=40U&&(e->ns+2000000000ULL<ref||e->ns>ref+500000000ULL))continue;
    printk(KERN_DEBUG "a22x_t16e %u %lld %x %x %x %x %x %x %x %x %x %x %x %x %x %x %x\n",i,(long long)(e->ns-svc_hs2_ns)/1000,
     e->w[0],e->w[1],e->w[2],e->w[3],e->w[4],e->w[5],e->w[6],e->w[7],e->w[8],e->w[9],e->w[10],e->w[11],e->w[12],e->w[13],e->w[14]);
    if((++printed%20U)==0)usleep_range(1000,1500);
   }
   printk(KERN_INFO "a22x_t16 printed=%u last_success_us=%lld\n",printed,(long long)(ref-svc_hs2_ns)/1000);
  }
 }
 if(t16_gpio){iounmap(t16_gpio);t16_gpio=NULL;}
 if(t16_spm){iounmap(t16_spm);t16_spm=NULL;}
 if(t16_rc){iounmap(t16_rc);t16_rc=NULL;}
 kvfree(t16_buf);t16_buf=NULL;t16_n=0;
 if(t17_pdev){put_device(t17_pdev);t17_pdev=NULL;}
 if(t17_idev){put_device(t17_idev);t17_idev=NULL;}
 t17_pmic=NULL;t17_mt6360=NULL;
}
static void svc_continue(void)
{
 int ret;
 if(!service_continuity_enable)return;
 svc_hs2_ns=ktime_get_ns();
 if(!mutex_trylock(&post_lock)){svc_error=-EBUSY;svc_finished=1;return;}
 if(svc_attempted||!svc_prepared||result||strcmp(stage,"hs2")||
    !cycle_owned||!nv_hs2||!nv_general){ret=-EPROTO;goto done;}
 svc_attempted=1;
 t16_start();
 ret=post_execute_locked(false);svc_post_end=ktime_get_ns();if(ret)goto done;
 md_irq_start();
 ret=ready_execute_locked();svc_ready_end=ktime_get_ns();
 md_irq_stop();
 if(ret||md_odd||q0_live.exception)a22x_ee_report_capture("ready",ret,md_odd|(ready_pending&~A22X_READY_CCIF_MASK()));
done:
 t16_stop();
 svc_capture_pre_ready_failure(ret);
 svc_error=ret;svc_finished=1;mutex_unlock(&post_lock);
}
/* The modem is served from a kernel thread: loading the module returns once the modem has booted, and a sleeping phone
 * has no user process stuck in the kernel. The module stays loaded until the next reboot. */
static bool svc_threaded;
static int svc_thread(void *unused)
{
 set_user_nice(current,-10);
 svc_continue();
 pr_info("a22x_t20 service ended: error=%d fs=%u stop=%u irqs=%u odd=0x%x\n",svc_error,ready_count,(u32)ready_stop,md_irq_n,md_odd);
 if(c26.ready)c26_end();
 return 0;
}
static bool svc_start_thread(void)
{
 struct task_struct *t;
 if(!service_continuity_enable)return true;
 svc_threaded=true;__module_get(THIS_MODULE);
 t=kthread_run(svc_thread,NULL,"a22x-modem");
 if(!IS_ERR(t))return true;
 svc_threaded=false;module_put(THIS_MODULE);return false;
}
