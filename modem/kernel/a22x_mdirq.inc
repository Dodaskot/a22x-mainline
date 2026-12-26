/* SPDX-License-Identifier: GPL-2.0-only */ /* Interrupt-driven modem service. The scheme is the one of Serlk's mainline CCCI driver for the Unihertz Titan 2
 * (titan2-linux, drivers/net/wwan/mtk_ccci, GPL-2.0): the interrupt handler acknowledges every raised CCIF channel and
 * one thread then empties the rings.
 *
 * The handlers also run while the phone sleeps (IRQF_NO_SUSPEND). In suspend-to-idle the thread answers the modem's
 * file requests and reads its notifications without waking the rest of the system; only a message for the user (SMS,
 * call) or received data ends the sleep. */
#include <linux/irqdesc.h>
#include <linux/pm_wakeup.h>
#include <linux/suspend.h>
#include <linux/of_irq.h>
static DECLARE_WAIT_QUEUE_HEAD(md_wq);
static u32 md_kick,md_irq_ok,md_dpm_irq,md_irq_n,md_dpm_n,md_idle_n,md_odd,md_wakes,md_sleeps,md_asleep_irqs;
static bool md_asleep,md_dpm_off;
static u32 md_busy_n,md_busy_last,md_sleep_irq,md_sleep_rx,md_sleep_ch[ARRAY_SIZE(dpm_ch_n)];	/* the last three: of the latest sleep */
static int md_irq_rc=-1,md_screen=-1;
static struct wakeup_source *md_ws;
static void md_wake_thread(void){WRITE_ONCE(md_kick,1);wake_up(&md_wq);}
/* a packet on the way into a sleep: the thread has to take the wake-up event of the data block back again */
static void md_sent(void){if(READ_ONCE(md_asleep))md_wake_thread();}
/* Something the user has to see: keep the phone awake for ms, ending a sleep in progress. */
static void md_wake_phone(u32 ms)
{
 if(READ_ONCE(md_asleep))md_wakes++;
 if(md_ws)pm_wakeup_ws_event(md_ws,ms,READ_ONCE(md_asleep));
}
static irqreturn_t md_ccif_isr(int irq,void *cookie)
{
 u32 p=readl(ccif_map+0x10);
 if(!p)return IRQ_NONE;
 writel(p&0x17fU,ccif_map+0x14);
 /* an exception channel is left raised for fault_check(); the line then stays high and is polled instead */
 if(p&~0x17fU){md_odd|=p;WRITE_ONCE(md_irq_ok,0);disable_irq_nosync(irq);}
 md_irq_n++;if(READ_ONCE(md_asleep))md_asleep_irqs++;
 md_wake_thread();
 return IRQ_HANDLED;
}
/* What wakes a sleeping SoC for received data is not the interrupt but the "IP busy" event of the block. It stays raised
 * until it is written back, and then the next packet raises nothing: a call during a sleep waited in the ring until
 * something else woke the phone (25.12, 22 s). Stock writes it back in the handler and after every reading of the ring
 * ("clear IP busy register wake up cpu case"); before, it was done only at the set-up. The ring has to be looked at
 * after this, never before. Sent packets raise the event as well. */
static u32 md_dpm_busy_clear(void)
{
 u32 v=dpm_r(dpm_pd,MS+0x60);
 if(v){dpm_w(dpm_pd,MS+0x60,v);WRITE_ONCE(md_busy_last,v);md_busy_n++;}
 return v;
}
static irqreturn_t md_dpm_isr(int irq,void *cookie)
{
 disable_irq_nosync(irq);WRITE_ONCE(md_dpm_off,true);md_dpm_n++;
 md_dpm_busy_clear();
 md_wake_thread();
 return IRQ_HANDLED;
}
static int md_pm(struct notifier_block *nb,unsigned long event,void *data)
{
 static u32 irq0,rx0,ch0[ARRAY_SIZE(dpm_ch_n)];u32 i;
 if(event==PM_SUSPEND_PREPARE){
  irq0=md_dpm_n;rx0=dpm_rx_msg;memcpy(ch0,dpm_ch_n,sizeof(ch0));
  md_sleeps++;md_screen=0;WRITE_ONCE(md_asleep,true);
 }else if(event==PM_POST_SUSPEND){
  md_screen=1;WRITE_ONCE(md_asleep,false);
  md_sleep_irq=md_dpm_n-irq0;md_sleep_rx=dpm_rx_msg-rx0;
  for(i=0;i<ARRAY_SIZE(ch0);i++)md_sleep_ch[i]=dpm_ch_n[i]-ch0[i];
 }
 else return NOTIFY_DONE;
 md_wake_thread();
 return NOTIFY_OK;
}
static struct notifier_block md_pm_nb={.notifier_call=md_pm};
/* The handshake stage (owner/start, n103: in this module) has requested the CCIF interrupt and keeps it disabled;
 * nothing else is left for it to do there. Only that action of this module is freed, no other driver's. */
static void md_irq_start(void)
{
 struct irq_data *d=irq_get_irq_data(irqs[1]);struct irqaction *a=d?irq_data_to_desc(d)->action:NULL;
 struct device_node *np;int irq;
 md_ws=wakeup_source_register(NULL,"a22x-modem");
 register_pm_notifier(&md_pm_nb);
 if(!a||a->next||!a22x_owner_hs1_irq_ours(irqs[1],a->dev_id)){md_irq_rc=-ENODEV;return;}
 md_irq_owned=true;
 free_irq(irqs[1],a->dev_id);
 md_irq_rc=request_irq(irqs[1],md_ccif_isr,IRQF_NO_SUSPEND|IRQF_NO_AUTOEN|IRQF_NO_THREAD,"a22x-modem",&md_wq);
 if(md_irq_rc)return;
 WRITE_ONCE(md_irq_ok,1);
 enable_irq(irqs[1]);
 np=of_find_compatible_node(NULL,NULL,"mediatek,dpmaif");
 irq=np?of_irq_get(np,0):-ENODEV;of_node_put(np);
 if(!dpm_ready||irq<=0)return;
 /* downlink "queue done" only */
 dpm_w(dpm_pd,MS+0x50,~0U);dpm_w(dpm_ao,0x94,1);dpm_m(dpm_ao,AD+0x0c,1,0);
 if(!request_irq(irq,md_dpm_isr,IRQF_NO_SUSPEND|IRQF_NO_THREAD,"a22x-modem-data",&md_wq))md_dpm_irq=(u32)irq;
}
static void md_irq_stop(void)
{
 unregister_pm_notifier(&md_pm_nb);
 if(md_dpm_irq){dpm_w(dpm_ao,0x98,~0U);free_irq(md_dpm_irq,&md_wq);md_dpm_irq=0;}
 /* the CCIF interrupt stays requested, disabled, as before the service */
 if(md_irq_ok){WRITE_ONCE(md_irq_ok,0);disable_irq(irqs[1]);}
 if(md_ws){wakeup_source_unregister(md_ws);md_ws=NULL;}
}
/* Tells the modem that the screen is off or on, as the stock RIL does (IPC 0a0f): off stops the routine notifications. */
static void md_screen_tick(u64 now)
{
 static u8 v;static struct q1_ap_step st={0,0x0a,0x0f,5,1,&v};
 if(md_screen<0)return;
 v=(u8)md_screen;
 if(q1_ap_publish(&st,now))md_screen=-1;
}
/* A short pause of the service thread which the modem's next interrupt ends (n108). In suspend-to-idle every CPU
 * freezes its tick and the last one timekeeping (tick_freeze), so CLOCK_MONOTONIC stands still: a usleep_range()
 * the thread was in when the last CPU went idle ended only once other interrupts had kept the CPUs awake that long,
 * and the handlers' wake_up(&md_wq) did not reach it, so an SMS or call could wait in the rings until something else
 * woke the phone (the suspected chain of n106 on eo, 20.12: SIM2 SMS and call during a 117 s sleep, woken by USB only).
 * Same task state and length as the usleep_range() it replaces; the caller has cleared md_kick before its checks. */
static void md_nap(u32 us)
{
 wait_event_hrtimeout(md_wq,READ_ONCE(md_kick),ns_to_ktime((u64)us*NSEC_PER_USEC));
}
/* The same for the file loop (the modem has not yet taken the previous reply), which has not cleared md_kick itself. */
static void md_pause(u32 us)
{
 WRITE_ONCE(md_kick,0);smp_mb();
 md_nap(us);
}
#include "transfer_wait.h"
/* Nothing to do for the file queue: sleep until the modem raises an interrupt. */
static void md_idle(u32 fs_rx)
{
 static struct dds_window transfer;static u32 busy_again;bool busy=false;
 u64 now=ktime_get_ns();u32 wr;long wait;bool aud_busy;
 bool lookup=d17_lookup_pending();
 bool setting=s2_pending();
 bool other=(setting || lookup) && (READ_ONCE(md_screen)>=0 || READ_ONCE(call_want) || d17_lookup_peer());
 d17_local_tick();
 md_screen_tick(now);call_tick(now);aud_busy=aud_tick(now);
 if(lookup)d17_lookup_tick(other||aud_busy);
 if(setting)s2_tick(lookup||other||aud_busy);
 sl_tick(now,lookup||setting);
 WRITE_ONCE(md_kick,0);smp_mb();
 /* n108: the data interrupt first, so that no early return below leaves it off (it ends a sleep for a received packet) */
 if(md_dpm_off&&dpm_ready){
  dpm_w(dpm_pd,MS+0x50,~0U);
  md_dpm_busy_clear();
  if((dpm_r(dpm_ao,AD+0x28)&0xffff)!=dpm_rd)return;
  WRITE_ONCE(md_dpm_off,false);enable_irq(md_dpm_irq);
 }
 /* go to sleep with the event down; what was sent last raises it a moment later, so look again a few times */
 if(READ_ONCE(md_asleep)&&dpm_ready){busy=md_dpm_busy_clear()&&busy_again<5;busy_again=busy?busy_again+1:0;}
 if(!READ_ONCE(md_irq_ok)){md_nap(4000);return;}
 /* a lookup or a setting is still under way: come back soon, but do not spin */
 if(d17_lookup_pending()||s2_pending()||sl_pending()){md_nap(200);return;}
 if(readl(rings_map+A22X_FS_RING_OFFSET+12)!=fs_rx)return;
 /* queue 0 holds its requests while replies wait for the modem (back-pressure): a short sleep, not a spin */
 if(system0_enabled&&readl(rings_map+12)!=q0_live.rx){if(q0_live.tx_q_count)md_nap(500);return;}
 wr=q1_read(NULL,A22X_RPC_RING,12);
 if((wr!=q1_live.rx&&!q1_live.blocked)||wr!=q1_scan_at){md_nap(500);return;}
 /* the boot phase and the data session have timed steps */
 wait=pdn_phase<5||now-q1_ap_first_ns<60000000000ULL||md_screen>=0?msecs_to_jiffies(8):HZ;
 /* A fast ACK can arrive while pdn_next still belongs to the last tick.
  * The old session remains up (phase 5) until the handover is accepted. */
 if(dds_timed_work(&transfer,smp_load_acquire(&d18_want),now))
  wait=min_t(long,wait,msecs_to_jiffies(8));
 if(smp_load_acquire(&call_want)==4 && mode_command(call_raw[0],call_raw[1]))
  wait=min_t(long,wait,msecs_to_jiffies(8));
 if(dpm_ready&&!md_dpm_irq)wait=min_t(long,wait,msecs_to_jiffies(8));
 if(busy)wait=min_t(long,wait,msecs_to_jiffies(8));
 if(aud_busy||sl_left_n)wait=min_t(long,wait,msecs_to_jiffies(8));
 md_idle_n++;
 wait_event_idle_timeout(md_wq,READ_ONCE(md_kick),wait);
}
