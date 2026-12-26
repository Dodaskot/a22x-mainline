/* SPDX-License-Identifier: GPL-2.0-only */ /* Call audio. The modem's speech engine is controlled over ring queue 0 (stock port "ccci_aud": CCCI channel 5 to the
 * modem, 4 from it); the voice itself goes between the modem and the audio front end directly. The message protocol is
 * spoken by the phone side (a22x-voice), after the description in Serlk's t2-speechd (titan2-tools, GPL-2.0+); here are
 * only the ring and the front-end switches. Nothing of this runs until a22x_sms/aud-on is set. */
#include <linux/regmap.h>
#include <linux/mfd/syscon.h>
#include "usip_area.h"
#define AUD_SLOTS 16U
#define AUD_MAX 512U
static bool aud_on;
static u32 aud_state,aud_rxlen,aud_txlen,aud_rx_n,aud_rx_other,aud_rx_bad,aud_tx_n,aud_seq,aud_tx_seq;
static struct {u32 seq,ms;u16 n;u8 d[AUD_MAX];} aud_q[AUD_SLOTS];
static u8 aud_out[AUD_MAX];static u32 aud_out_n;
static u32 aud_odd,aud_full;	/* a message which had to wait: the modem's cursors made no sense, or its ring had no room */
static DEFINE_SPINLOCK(aud_lock);
static u32 usip_version;	/* of the speech parameters, from the last alive message; 0: not known */
static u32 aud_r(u32 o){return readl(rings_map+o);}
static void aud_copy(int out,u32 base,u32 cap,u32 at,u8*d,u32 n)
{
 u32 first;at%=cap;first=min_t(u32,n,cap-at);
 if(out){memcpy_toio(rings_map+base+at,d,first);if(n>first)memcpy_toio(rings_map+base,d+first,n-first);}
 else{memcpy_fromio(d,rings_map+base+at,first);if(n>first)memcpy_fromio(d+first,rings_map+base,n-first);}
}
static bool aud_layout(void)
{
 if(aud_state)return aud_state==1;
 aud_rxlen=aud_r(16);aud_txlen=aud_r(28);aud_state=2;
 if(aud_r(0)!=0xee0000ee||aud_r(4)!=0xee0000ee||aud_rxlen<0x1000||aud_rxlen>A22X_RING_RX(A22X_Q0_RING)+A22X_RING_TX(A22X_Q0_RING)||(aud_rxlen&7)||aud_txlen<0x1000||aud_txlen>A22X_RING_RX(A22X_Q0_RING)+A22X_RING_TX(A22X_Q0_RING)||(aud_txlen&7)||A22X_RING_HEAD+aud_rxlen+aud_txlen>A22X_RING_SIZE(A22X_Q0_RING))return false;
 if(aud_r(32+aud_rxlen+aud_txlen)!=0xff0000ff||aud_r(36+aud_rxlen+aud_txlen)!=0xff0000ff)return false;
 aud_state=1;return true;
}
static void aud_deliver(void *ctx,const u8 *p,u32 n,u64 now)
{
 u32 i,take=min_t(u32,n,AUD_MAX);
 u32 version;
 (void)ctx;
 if(usip_alive(p,n,&version))WRITE_ONCE(usip_version,version);
 spin_lock(&aud_lock);
 i=aud_seq++%AUD_SLOTS;
 aud_q[i].seq=aud_seq;
 aud_q[i].ms=(u32)div_u64(now,1000000);
 aud_q[i].n=(u16)take;
 memcpy(aud_q[i].d,p,take);
 spin_unlock(&aud_lock);
 aud_rx_n++;
}
static void aud_tx(void)
{
 static u8 f[AUD_MAX+32];u32 n,ext,rd,wr,room,busy,next_tx;
 spin_lock(&aud_lock);n=aud_out_n;if(n)memcpy(f+8,aud_out,n);spin_unlock(&aud_lock);
 if(!n)return;
 rd=aud_r(20);wr=aud_r(24);
 /* looked at again next time, not for ever: the calls after this one need the ring too */
 if(rd>=aud_txlen||wr>=aud_txlen||((rd|wr)&7)){aud_odd++;return;}
 ext=(n+23)&~7U;room=(rd+aud_txlen-wr-8)%aud_txlen;
 if(ext>room){aud_full++;return;}
 if(fault_check(NULL))return;
 /* the mailbox form keeps its own second word, a payload carries its length there */
 if(q1_u32(f+8)!=0xffffffffU)q1_put(f+12,n);
 q1_put(f+16,5U|0x80000000U|((aud_tx_seq&32767)<<16));
 q1_put(f,0xaabbaabb);q1_put(f+4,n);memset(f+8+n,0,ext-16-n);q1_put(f+ext-8,0xccddeeff);q1_put(f+ext-4,0xccddeeff);
 aud_copy(1,32+aud_rxlen,aud_txlen,wr,f,ext);mb();
 next_tx=(wr+ext)%aud_txlen;
 writel(next_tx,rings_map+24);mb();
 if(q0_enabled&&q0_live.prepared)q0_live.tx=next_tx;
 busy=readl(ccif_map+4);
 if(!(busy&1)){writel(1,ccif_map+4);writel(0,ccif_map+12);}
 aud_tx_seq++;aud_tx_n++;
 spin_lock(&aud_lock);aud_out_n=0;spin_unlock(&aud_lock);
}
static bool aud_tick(u64 now)
{
 (void)now;
 if(!READ_ONCE(aud_on)||!aud_layout())return false;
 aud_tx();
 return aud_state==1&&(aud_r(8)!=aud_r(12)||READ_ONCE(aud_out_n));
}
/* Front end: both modem PCM interfaces to the codec and back; the one the modem does not use is silent. Bits as in the
 * mt8192 AFE driver. The codec and the ADDA interface are powered by ordinary streams that the phone side keeps open. */
static bool aud_routed;
static int aud_route(bool on)
{
 static const struct {u16 reg,bit;} sw[]={{0x2c,9},{0x2c,14},{0x30,9},{0x30,14},{0x420,3},{0x438,4},{0x460,3},{0x464,4}};
 struct regmap *r=syscon_regmap_lookup_by_compatible("mediatek,mt6833-audsys");u32 i;int ret=0;
 if(IS_ERR(r))return PTR_ERR(r);
 if(on){
  ret=regmap_write(r,0x530,(1U<<6)|(1U<<5)|(3U<<3)|(3U<<1));if(!ret)ret=regmap_write(r,0x53c,(1U<<6)|(3U<<3)|(3U<<1));
  if(!ret)ret=regmap_update_bits(r,0x530,1,1);if(!ret)ret=regmap_update_bits(r,0x53c,1,1);
 }
 for(i=0;i<ARRAY_SIZE(sw)&&!ret;i++)ret=regmap_update_bits(r,sw[i].reg,BIT(sw[i].bit),on?BIT(sw[i].bit):0);
 if(!on&&!ret){ret=regmap_update_bits(r,0x530,1,0);if(!ret)ret=regmap_update_bits(r,0x53c,1,0);}
 if(!ret)aud_routed=on;
 return ret;
}
static int aud_show(struct seq_file *m,void *v)
{
 u32 i,k;
 seq_printf(m,"state=%u on=%u rxlen=0x%x txlen=0x%x rx=%u other=%u bad=%u tx=%u pending=%u routed=%u q0=%u/%u,%u/%u odd=%u full=%u nv_waits=%u\n",aud_state,aud_on,aud_rxlen,aud_txlen,aud_rx_n,aud_rx_other,aud_rx_bad,aud_tx_n,aud_out_n,aud_routed,aud_r(8),aud_r(12),aud_r(20),aud_r(24),aud_odd,aud_full,nv_waits);
 spin_lock(&aud_lock);
 for(i=aud_seq>AUD_SLOTS?aud_seq-AUD_SLOTS:0;i<aud_seq;i++){
  seq_printf(m,"%u %u ",aud_q[i%AUD_SLOTS].seq,aud_q[i%AUD_SLOTS].ms);
  for(k=0;k<aud_q[i%AUD_SLOTS].n;k++)seq_printf(m,"%02x",aud_q[i%AUD_SLOTS].d[k]);
  seq_putc(m,'\n');
 }
 spin_unlock(&aud_lock);
 return 0;
}
static int aud_open(struct inode *inode,struct file *f){return single_open(f,aud_show,NULL);}
static ssize_t aud_write(struct file *f,const char __user *u,size_t n,loff_t *o)
{
 u8 b[AUD_MAX/2];
 if(n<16||n>sizeof(b))return -EINVAL;
 if(copy_from_user(b,u,n))return -EFAULT;
 spin_lock(&aud_lock);
 /* the one before is still here: the service thread may be asleep for up to a second */
 if(aud_out_n){spin_unlock(&aud_lock);md_wake_thread();return -EAGAIN;}
 memcpy(aud_out,b,n);aud_out_n=(u32)n;
 spin_unlock(&aud_lock);
 md_wake_thread();return n;
}
static const struct file_operations aud_fops={.owner=THIS_MODULE,.open=aud_open,.read=seq_read,.llseek=seq_lseek,.release=single_release,.write=aud_write};
static int aud_route_set(void *d,u64 v){return aud_route(v!=0);}
static int aud_route_get(void *d,u64 *v){*v=aud_routed;return 0;}
DEFINE_DEBUGFS_ATTRIBUTE(aud_route_fops,aud_route_get,aud_route_set,"%llu\n");
#include "a22x_usip.inc"
static void aud_files(void)
{
 debugfs_create_file("aud-param",0600,sms_dir,NULL,&usip_fops);
 debugfs_create_bool("aud-on",0600,sms_dir,&aud_on);
 debugfs_create_file("aud",0600,sms_dir,NULL,&aud_fops);
 debugfs_create_file("aud-route",0600,sms_dir,NULL,&aud_route_fops);
}
