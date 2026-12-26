/* SPDX-License-Identifier: GPL-2.0-only */
/* DPMAIF (modem user plane), stage 2: full AP-side setup in the stock order (eccci hif/dpmaif_drv.c, MT6297 branch),
 * before the modem's second handshake. Interrupts stay masked and the GIC line is not requested: the receive ring is
 * polled from the READY loop. DMA memory is never freed, because every run ends with a reboot and the block may still
 * be running when the module goes away. */
#include <linux/clk.h>
#include <linux/dma-mapping.h>
#include <linux/platform_device.h>
#include <linux/netdevice.h>
#include <linux/rtnetlink.h>
#include <linux/skbuff.h>
#include <linux/if_arp.h>
#include <linux/if_ether.h>
#include "dpm_bounds.h"
/* Ring sizes as in the stock driver for this SoC (ccci_hif_dpmaif.h, MT6297 branch): the block keeps packets which wait
 * for a late one in these buffers. */
#define DPM_BAT 8192U
#define DPM_PIT 16384U
#define DPM_CHUNK 2U	/* buffers in one piece of memory, a page: larger pieces would come out of the small CMA area */
#define DPM_FBUF 512U	/* buffers behind the DPM_BAT entries of the second ring (rest of a packet longer than one buffer):
			 * our MTU never needs it and its data are not used, so the entries share them */
#define DPM_DRB 2048U
#define DPM_STRIDE 2048U
#define DPM_TXS 256U
static struct clk *dpm_clk[2];static struct platform_device *dpm_pdev;
static void __iomem *dpm_ao,*dpm_pd,*dpm_infra;
static __le32 *dpm_bat,*dpm_frg,*dpm_pit,*dpm_drb;static u8 *dpm_buf[DPM_BAT/DPM_CHUNK],*dpm_fbuf;
static dma_addr_t dpm_bat_d,dpm_frg_d,dpm_pit_d,dpm_drb_d,dpm_buf_d[DPM_BAT/DPM_CHUNK],dpm_fbuf_d;
static u32 dpm_bat_n;	/* receive buffers there are; fewer than DPM_BAT only when memory is short */
static u32 dpm_stage,dpm_ready,dpm_rd,dpm_rx_msg,dpm_rx_pd,dpm_rx_bytes,dpm_rx_bad,dpm_polls,dpm_stop_state,dpm_last[6],dpm_ulrd;
static struct {u32 ms;u16 len;u8 ch,first,proto,dp;} dpm_log[24];static u32 dpm_log_n,dpm_cur_ch,dpm_cur_dp;
static int dpm_rc;static u64 dpm_ns;
static u8 *dpm_txbuf;static dma_addr_t dpm_txbuf_d;
static struct net_device *dpm_net;static DEFINE_SPINLOCK(dpm_lock);static u32 dpm_rx_multi;
static u32 dpm_r(void __iomem *b,u32 o){return readl(b+o);}
static void dpm_w(void __iomem *b,u32 o,u32 v){writel(v,b+o);}
static void dpm_m(void __iomem *b,u32 o,u32 mask,u32 v){writel((readl(b+o)&~mask)|(v&mask),b+o);}
static int dpm_wait0(void __iomem *b,u32 o,u32 bit){u32 i;for(i=0;i<20000;i++){if(!(readl(b+o)&bit))return 0;udelay(1);}return -ETIMEDOUT;}
static int dpm_cmd(u32 o,u32 v){int r=dpm_wait0(dpm_pd,o,BIT(31));if(r)return r;wmb();dpm_w(dpm_pd,o,v);return dpm_wait0(dpm_pd,o,BIT(31));}
#define DL 0x100U	/* PD + 0x100 */
#define AD 0x400U	/* AO + 0x400 */
#define MR 0x800U	/* AO + 0x800 */
#define MS 0x400U	/* PD + 0x400 */
static void dpm_table(u32 bytes_lo,dma_addr_t a,u32 n)
{
 dpm_w(dpm_pd,DL+bytes_lo,lower_32_bits(a));
 dpm_m(dpm_pd,DL+bytes_lo+4,0xff000000U,upper_32_bits(a)<<24);
 dpm_m(dpm_pd,DL+bytes_lo+4,0xffffU,n);
}
/* uplink: four queues, ring size in 32-bit words */
static void dpm_ul_setup(void)
{
 u32 q;
 for(q=0;q<4;q++){
  dma_addr_t a=dpm_drb_d+q*DPM_DRB*8;u32 o=0x20+0x10*q;
  dpm_m(dpm_ao,o+4,0xffffU,DPM_DRB*2);dpm_w(dpm_ao,o,lower_32_bits(a));dpm_m(dpm_ao,o+4,0xff000000U,upper_32_bits(a)<<24);
  dpm_m(dpm_ao,0x1c,BIT(q),BIT(q));dpm_m(dpm_ao,0x1c,BIT(q+8),BIT(q+8));
 }
}
static int dpm_setup(void)
{
 u32 i,v,md=a22x_mem.md_img_base;int r;	/* modem image start, from the LK tag hdr_tbl_inf (W12 item 6) */
 /* common */
 v=dpm_r(dpm_infra,0xc00)|(3U<<12);dpm_w(dpm_infra,0xc00,v);dpm_w(dpm_infra,0xc00,v&~BIT(13));
 dpm_w(dpm_pd,MS+0x68,0x7f);
 /* 0x314 bits 31..28 = 0xe as in the stock setup: a field of the block, not shown to be the modem image base, so not taken from it */
 dpm_m(dpm_pd,0x314,0xf0000000U,0xe0000000U);dpm_m(dpm_pd,0x300,0xffffU,0);
 dpm_w(dpm_ao,MR+0x20,0x0101);dpm_w(dpm_ao,MR+0x24,0x0706);
 for(i=0;i<8;i++,md+=0x4000000U)dpm_w(dpm_ao,MR+0x30+4*i,(((md>>24)&0xff)+(((md+0x2000000U)>>8)&0xff0000U))|0x10001U);
 dpm_m(dpm_ao,MR+0x04,1,1);
 dpm_w(dpm_ao,0x8c,0x18600);dpm_w(dpm_pd,DL+0xa8,0xff);
 /* interrupts: clear, keep everything masked */
 dpm_w(dpm_pd,MS+0x00,~0U);dpm_w(dpm_ao,0x88,~0U);
 dpm_w(dpm_pd,MS+0x50,~0U);dpm_w(dpm_ao,0x98,~0U);dpm_m(dpm_ao,AD+0x0c,0x7f,0x7f);
 dpm_w(dpm_pd,MS+0x60,~0U);dpm_w(dpm_ao,0x9c,0);
 dpm_stage=4;
 /* downlink */
 dpm_m(dpm_ao,AD+0x00,0xff00U,4U<<8);dpm_m(dpm_ao,AD+0x08,0x1ff00U,13U<<8);dpm_m(dpm_ao,AD+0x08,0xffU,0);
 dpm_m(dpm_ao,AD+0x00,0xffff0000U,1U<<16);dpm_m(dpm_ao,AD+0x0c,0xc00000U,0x800000U);
 dpm_w(dpm_ao,AD+0x04,3080);dpm_m(dpm_ao,AD+0x08,0xff000000U,124U<<24);dpm_m(dpm_ao,AD+0x0c,0x3f0000U,62U<<16);
 dpm_m(dpm_ao,AD+0x00,0xffU,64);
 dpm_m(dpm_pd,DL+0x0c,BIT(22),BIT(22));dpm_m(dpm_ao,AD+0x0c,BIT(13),BIT(13));
 dpm_m(dpm_pd,DL+0x34,0xffff0000U,1024U<<16);dpm_w(dpm_pd,0xa8,1024U|BIT(31));
 dpm_table(0x08,dpm_bat_d,dpm_bat_n);dpm_table(0x28,dpm_pit_d,DPM_PIT);
 dpm_m(dpm_pd,DL+0x34,1,1);dpm_m(dpm_pd,DL+0x0c,BIT(16),0);
 r=dpm_cmd(DL+0x00,BIT(31)|1);if(r)return r;
 r=dpm_cmd(DL+0x20,BIT(31)|1);if(r)return r;
 dpm_stage=5;
 dpm_m(dpm_ao,AD+0x30,BIT(28),BIT(28));dpm_m(dpm_ao,AD+0x30,0xff00U,15U<<8);dpm_m(dpm_ao,AD+0x30,0xffU,62);
 dpm_table(0x08,dpm_frg_d,DPM_BAT);dpm_m(dpm_pd,DL+0x0c,BIT(16),0);
 r=dpm_cmd(DL+0x00,BIT(31)|BIT(16)|1);if(r)return r;
 dpm_m(dpm_ao,AD+0x0c,BIT(31),BIT(31));
 r=dpm_cmd(DL+0x04,BIT(31)|BIT(16)|(DPM_BAT-1));if(r)return r;
 r=dpm_cmd(DL+0x04,BIT(31)|(dpm_bat_n-1));if(r)return r;
 dpm_m(dpm_pd,DL+0x0c,BIT(16),BIT(16));
 r=dpm_cmd(DL+0x00,BIT(31)|BIT(16));if(r)return r;
 r=dpm_cmd(DL+0x00,BIT(31));if(r)return r;
 dpm_stage=6;
 dpm_ul_setup();
 dpm_stage=7;return 0;
}
static void *dpm_alloc(size_t n,dma_addr_t *d){return dma_alloc_coherent(&dpm_pdev->dev,n,d,GFP_KERNEL|__GFP_ZERO);}
static void dpm_start(void)
{
 void __iomem *mem=NULL;struct device_node *np;unsigned i;u32 g0,g1,prot;
 static const char *const names[2]={"infra-dpmaif-clk","infra-dpmaif-blk-clk"};
 /* W12 item 6: the blocks from the device tree (dt_regs.inc); the modem image start from the LK tags */
 if(!a22x_mem.valid||!a22x_mem.md_img_base){dpm_rc=-ENODATA;goto out;}
 dpm_infra=ioremap(A22X_REG(INFRA_AO),0x1000);mem=ioremap(A22X_REG(INFRA_AO_MEM),0x10);
 if(!dpm_infra||!mem){dpm_rc=-ENOMEM;goto out;}
 np=of_find_compatible_node(NULL,NULL,"mediatek,mddriver");
 if(!np){dpm_rc=-ENODEV;goto out;}
 for(i=0;i<2;i++){
  int at=of_property_match_string(np,"clock-names",names[i]);struct clk *c=at<0?ERR_PTR(at):of_clk_get(np,at);
  if(IS_ERR(c)){dpm_rc=PTR_ERR(c);of_node_put(np);goto out;}
  dpm_clk[i]=c;dpm_rc=clk_prepare_enable(c);
  if(dpm_rc){clk_put(c);dpm_clk[i]=NULL;of_node_put(np);goto out;}
 }
 of_node_put(np);dpm_stage=1;
 g0=readl(dpm_infra+0xac);g1=readl(dpm_infra+0xc8);prot=readl(mem);
 if((g0&BIT(3))||(g1&BIT(26))||!(prot&BIT(10))){dpm_rc=-EAGAIN;goto out;}
 dpm_ao=ioremap(A22X_REG(DPMAIF_AO),0x1000);dpm_pd=ioremap(A22X_REG(DPMAIF_PD),0x1000);
 if(!dpm_ao||!dpm_pd){dpm_rc=-ENOMEM;goto out;}
 /* Only a block in the state seen in cycle 023 (untouched: no tables, both directions idle) is set up. */
 if(dpm_r(dpm_pd,MS+0x6c)!=0x20171111||dpm_r(dpm_pd,DL+0x08)||dpm_r(dpm_pd,DL+0x28)||dpm_r(dpm_ao,0x1c)){dpm_rc=-EBUSY;goto out;}
 dpm_stage=2;
 dpm_pdev=platform_device_register_simple("a22x-dpmaif",PLATFORM_DEVID_AUTO,NULL,0);
 if(IS_ERR(dpm_pdev)){dpm_rc=PTR_ERR(dpm_pdev);dpm_pdev=NULL;goto out;}
 dpm_rc=dma_coerce_mask_and_coherent(&dpm_pdev->dev,DMA_BIT_MASK(32));if(dpm_rc)goto out;
 dpm_bat=dpm_alloc(DPM_BAT*8,&dpm_bat_d);dpm_frg=dpm_alloc(DPM_BAT*8,&dpm_frg_d);dpm_pit=dpm_alloc(DPM_PIT*16,&dpm_pit_d);
 dpm_drb=dpm_alloc(4*DPM_DRB*8,&dpm_drb_d);dpm_txbuf=dpm_alloc(DPM_TXS*DPM_STRIDE,&dpm_txbuf_d);dpm_fbuf=dpm_alloc(DPM_FBUF*DPM_STRIDE,&dpm_fbuf_d);
 if(!dpm_bat||!dpm_frg||!dpm_pit||!dpm_drb||!dpm_txbuf||!dpm_fbuf){dpm_rc=-ENOMEM;goto out;}
 for(i=0;i<ARRAY_SIZE(dpm_buf);i++){dpm_buf[i]=dpm_alloc(DPM_CHUNK*DPM_STRIDE,&dpm_buf_d[i]);if(!dpm_buf[i])break;dpm_bat_n+=DPM_CHUNK;}
 if(dpm_bat_n<512U){dpm_rc=-ENOMEM;goto out;}
 for(i=0;i<dpm_bat_n;i++){
  dma_addr_t a=dpm_buf_d[i/DPM_CHUNK]+(i%DPM_CHUNK)*DPM_STRIDE;
  dpm_bat[2*i]=cpu_to_le32(lower_32_bits(a));dpm_bat[2*i+1]=cpu_to_le32(upper_32_bits(a)&0xff);
 }
 for(i=0;i<DPM_BAT;i++){
  dpm_frg[2*i]=cpu_to_le32(lower_32_bits(dpm_fbuf_d+(i%DPM_FBUF)*DPM_STRIDE));dpm_frg[2*i+1]=cpu_to_le32(upper_32_bits(dpm_fbuf_d)&0xff);
 }
 wmb();dpm_stage=3;
 dpm_rc=dpm_setup();
 if(!dpm_rc){dpm_ns=ktime_get_ns();dpm_ready=1;}
out:
 if(mem)iounmap(mem);
}
/* ---- first data session: one IPv6 session opened with the stock IPC frames, a router solicitation, then echo
 * requests to a public resolver. Addresses are never logged. */
#include "pdn_frames.inc"
static u32 pdn_phase,pdn_tx_w,pdn_tx_n,pdn_tx_err,pdn_rs,pdn_ra,pdn_echo,pdn_reply,pdn_ch,pdn_ms[6],pdn_rtt_ms,pdn_0d10,pdn_prefix_ok;
static u64 pdn_next,pdn_echo_ns;static u8 pdn_ll[16],pdn_src[16];
static const u8 pdn_dst[16]={0x20,0x01,0x48,0x60,0x48,0x60,0,0,0,0,0,0,0,0,0x88,0x88};
static const u8 pdn_rtr[16]={0xff,2,0,0,0,0,0,0,0,0,0,0,0,0,0,2};
/* one packet on uplink queue 0: MSG descriptor (length, channel) + payload descriptor */
static int dpm_tx(u32 ch,u32 len)
{
 u32 w=pdn_tx_w,slot=pdn_tx_n%DPM_TXS;dma_addr_t a=dpm_txbuf_d+slot*DPM_STRIDE;__le32 *m,*q;
 if(w+2>DPM_DRB)w=0;	/* never reached in one run */
 m=dpm_drb+2*w;q=m+2;
 m[0]=cpu_to_le32(1U|BIT(2)|(len<<16));m[1]=cpu_to_le32(ch<<16);
 q[0]=cpu_to_le32(((upper_32_bits(a)&0xff)<<8)|(len<<16));q[1]=cpu_to_le32(lower_32_bits(a));
 if(dpm_cmd(0xb0,BIT(31)|4U)){pdn_tx_err++;return -EIO;}
 pdn_tx_w=w+2;pdn_tx_n++;return 0;
}
/* In the SoC's deep sleep the block loses the power of its non-permanent part; the uplink ring then starts over from its
 * first descriptor, so packets would leave as many places late as were sent before. The stock driver looks on resume for
 * the marker it left at set-up (here PD DL+0xa8) and sets up again what was lost; this is the same, done before the ring
 * is used. Packets still in the ring are lost. Call with dpm_lock held. */
static u32 dpm_lost,dpm_ul_old,dpm_ig,dpm_reload;static bool dpm_ul_fresh;
static void dpm_check_power(void)
{
 if(!dpm_ready||dpm_r(dpm_pd,DL+0xa8))return;
 dpm_w(dpm_pd,DL+0xa8,0xff);
 dpm_w(dpm_pd,0xa8,1024U|BIT(31));
 dpm_w(dpm_pd,MS+0x00,~0U);dpm_w(dpm_ao,0x88,~0U);dpm_w(dpm_pd,MS+0x60,~0U);dpm_w(dpm_ao,0x9c,0);
 dpm_ul_setup();
 pdn_tx_w=0;dpm_ul_old=dpm_r(dpm_ao,0x00);dpm_ul_fresh=true;dpm_lost++;
}
/* The descriptor that the hardware has come to. Its counter keeps the value from before a loss of power until the first
 * packet after it has left. */
static u32 dpm_ul_rd(void)
{
 u32 v=dpm_r(dpm_ao,0x00);
 if(dpm_ul_fresh){if(v==dpm_ul_old)return 0;dpm_ul_fresh=false;}
 return ((v>>16)/2)%DPM_DRB;
}
static u8 *dpm_txslot(void){u8 *b=dpm_txbuf+(pdn_tx_n%DPM_TXS)*DPM_STRIDE;memset(b,0,128);return b;}
/* Network interface. The module's own test packets stop before it is registered, so this is then the only sender. */
/* The IMS session (VoLTE): its own interface a22x1. Which DPMAIF channel carries it is counted (reports: ims ... ch=)
 * and can be changed with "imsch N" in a22x_sms/calls until it is known for certain. */
/* n083: SIM2's IMS session (CID 6 on port 196/195) on its own interface a22x2, the modem's queue-3 interface */
static struct net_device *dpm_ims2;static u32 dpm_ims2_ch=0xff,ims2_cfg_n;static u8 ims2_ll[16],ims2_pcscf[2][16];
static u32 ims1_published,ims1_ifindex;static bool ims1_over;	/* session 3 ended since its last configuration */
static struct net_device *dpm_ims;static u32 dpm_ims_ch=Q1_IMS1_NETIF,dpm_ch_n[8],ims_phase,ims_opens;static u8 ims_ll[16],ims_pcscf[2][16];
/* Only successful data-device submissions. The occupancy is the
 * observation already made before submitting this packet. Other
 * devices and RS share the ring, so it is not a per-packet receipt. */
struct dpm_path_samples {
 u32 empty, busy, unsynced, last_used, isolated_drained, isolated_waiting;
 u32 last_tx, last_errors, last_lost;
 bool comparable;
};
static struct dpm_path_samples dpm_path;

static void dpm_path_note(u32 used)
{
 if(dpm_ul_fresh)
  dpm_path.unsynced++;
 else if(used)
  dpm_path.busy++;
 else
  dpm_path.empty++;
 /* If both writes were adjacent, the ring was empty before the
  * first and nothing reset, one packet accounts for two descriptors.
  * 'drained' only means the hardware read position caught up. */
 if(!dpm_ul_fresh&&dpm_path.comparable&&dpm_path.last_tx+1U==pdn_tx_n&&
    dpm_path.last_errors==pdn_tx_err&&dpm_path.last_lost==dpm_lost){
  if(!used)
   dpm_path.isolated_drained++;
  else if(used==2)
   dpm_path.isolated_waiting++;
 }
 dpm_path.comparable=!dpm_ul_fresh&&!used;
 dpm_path.last_tx=pdn_tx_n;
 dpm_path.last_errors=pdn_tx_err;
 dpm_path.last_lost=dpm_lost;
 dpm_path.last_used=used;
}

/* Compare the linear IP header with the session already kept for
 * ifalias. No payload, source, prefix or hash is retained here. */
struct dpm_addr_samples {
 u32 published, alias_err, bound, selected_pio;
 u32 pio, withdrawn, deprecated, invalid, no_auto, drift, post;
 u32 same6, other6, unknown6, v4, unclassified;
 u32 tx_ch, ra_ch;
};
static struct dpm_addr_samples dpm_addr;

static void dpm_addr_tx(const struct sk_buff *skb,u32 ch)
{
 const u8 *ip=skb->data;
 dpm_addr.tx_ch=ch;
 if(!skb_headlen(skb)){
  dpm_addr.unclassified++;
 }else if((ip[0]>>4)==4){
  dpm_addr.v4++;
 }else if((ip[0]>>4)!=6||skb->len<40||skb_headlen(skb)<24){
  dpm_addr.unclassified++;
 }else if(!dpm_addr.bound){
  dpm_addr.unknown6++;
 }else if(!memcmp(ip+8,pdn_src,16)){
  dpm_addr.same6++;
 }else{
  dpm_addr.other6++;
 }
}

static void md_sent(void);
static netdev_tx_t dpm_xmit(struct sk_buff *skb,struct net_device *dev)
{
 u32 used,len=skb->len,ch;
 if(len<20||len>DPM_STRIDE-64)goto drop;
 if(skb->ip_summed==CHECKSUM_PARTIAL&&skb_checksum_help(skb))goto drop;
 spin_lock(&dpm_lock);
 if(!dpm_ready){spin_unlock(&dpm_lock);goto drop;}
 dpm_check_power();
 used=((pdn_tx_w%DPM_DRB)+DPM_DRB-dpm_ul_rd())%DPM_DRB;
 if((dev==dpm_ims2&&READ_ONCE(dpm_ims2_ch)>7)||(dev!=dpm_ims&&dev!=dpm_ims2&&READ_ONCE(pdn_netif)>7)||used>2*(DPM_TXS-16)||skb_copy_bits(skb,0,dpm_txbuf+(pdn_tx_n%DPM_TXS)*DPM_STRIDE,len)){spin_unlock(&dpm_lock);goto drop;}
 ch=dev==dpm_ims?dpm_ims_ch:dev==dpm_ims2?READ_ONCE(dpm_ims2_ch):READ_ONCE(pdn_netif);
 if(dpm_tx(ch,len)){spin_unlock(&dpm_lock);goto drop;}
 if(dev==READ_ONCE(dpm_net)){
  dpm_path_note(used);
  dpm_addr_tx(skb,ch);
 }
 spin_unlock(&dpm_lock);
 dev->stats.tx_packets++;dev->stats.tx_bytes+=len;
 md_sent();
 dev_kfree_skb_any(skb);return NETDEV_TX_OK;
drop:
 dev->stats.tx_dropped++;dev_kfree_skb_any(skb);return NETDEV_TX_OK;
}
static const struct net_device_ops dpm_net_ops={.ndo_start_xmit=dpm_xmit};
static void dpm_net_setup(struct net_device *dev)
{
 dev->netdev_ops=&dpm_net_ops;dev->type=ARPHRD_RAWIP;dev->flags=IFF_POINTOPOINT|IFF_NOARP|IFF_MULTICAST;
 dev->hard_header_len=0;dev->addr_len=0;dev->mtu=1400;dev->min_mtu=1280;dev->max_mtu=1500;dev->tx_queue_len=500;
}
/* The addresses go into the interface alias, where the userspace side reads them; they are not logged.
 * "LINK-LOCAL GLOBAL" (IPv6, :: when the session has none) and, when the session has IPv4 (n059), " v4=A dns4=D1,D2". */
static int pdn_alias(char *a,size_t n);
static void pdn_publish_alias(struct net_device *dev,char *alias,int n);
static void dpm_net_up(const u8 *ll,const u8 *global)
{
 char alias[160];int n;struct net_device *dev=alloc_netdev(0,"a22x0",NET_NAME_USER,dpm_net_setup);
 (void)ll;(void)global;
 if(!dev){dpm_rc=-ENOMEM;return;}
 if((n=register_netdev(dev))){dpm_rc=n;free_netdev(dev);return;}
 n=pdn_alias(alias,sizeof(alias));pdn_publish_alias(dev,alias,n);
 dpm_net=dev;
}
/* The poll owner serializes stop. Wait for in-flight ndo_start_xmit on
  * either interface and reject every later sender before it touches MMIO. */
static void dpm_tx_quiesce(void)
{
 spin_lock_bh(&dpm_lock);
 dpm_ready=0;
 spin_unlock_bh(&dpm_lock);
}
/* ndo_start_xmit owns dpm_lock from channel validation through the
 * descriptor submission. Never change its channel in the middle of
 * that window. Both writers run on the poll worker, outside dpm_lock. */
static void pdn_set_netif(u32 next)
{
 spin_lock_bh(&dpm_lock);
 WRITE_ONCE(pdn_netif,next);
 spin_unlock_bh(&dpm_lock);
}

static void dpm_net_down(void)
{
 struct net_device *dev=dpm_net;
 if(!dev)return;
 dpm_net=NULL;
 pr_info("a22x_t20 net tx=%lu/%lu drop=%lu rx=%lu/%lu drop=%lu multi=%u\n",dev->stats.tx_packets,dev->stats.tx_bytes,dev->stats.tx_dropped,dev->stats.rx_packets,dev->stats.rx_bytes,dev->stats.rx_dropped,dpm_rx_multi);
 unregister_netdev(dev);free_netdev(dev);
}
static void dpm_dev_rx(struct net_device *dev,const u8 *d,u32 len)
{
 struct sk_buff *skb;u8 v=len?d[0]>>4:0;
 if(!dev||!netif_running(dev)||(v!=4&&v!=6))return;
 skb=netdev_alloc_skb(dev,len);
 if(!skb){dev->stats.rx_dropped++;return;}
 skb_put_data(skb,d,len);skb->protocol=htons(v==4?ETH_P_IP:ETH_P_IPV6);skb_reset_mac_header(skb);skb_reset_network_header(skb);
 dev->stats.rx_packets++;dev->stats.rx_bytes+=len;
 md_wake_phone(1000);
 netif_rx(skb);
}
static void pdn_l4(u8 *b,const u8 *src,const u8 *dst,u32 nh,u32 body,u32 at)
{
 u32 sum=body+nh,i;b[0]=0x60;b[4]=body>>8;b[5]=(u8)body;b[6]=(u8)nh;b[7]=255;memcpy(b+8,src,16);memcpy(b+24,dst,16);
 b[40+at]=b[41+at]=0;
 for(i=8;i<40;i+=2)sum+=((u32)b[i]<<8)|b[i+1];
 for(i=0;i<body;i+=2)sum+=((u32)b[40+i]<<8)|(i+1<body?b[41+i]:0);
 while(sum>>16)sum=(sum&0xffff)+(sum>>16);
 sum=~sum&0xffff;if(!sum)sum=0xffff;
 b[40+at]=sum>>8;b[41+at]=(u8)sum;
}
static void pdn_icmp6(u8 *b,const u8 *src,const u8 *dst,u32 body){pdn_l4(b,src,dst,58,body,2);}
static const u8 pdn_dst2[16]={0x26,0x06,0x47,0,0x47,0,0,0,0,0,0,0,0,0,0x11,0x11};
static const u8 pdn_query[]={0xa2,0x2e,1,0,0,1,0,0,0,0,0,0,6,'d','e','b','i','a','n',3,'o','r','g',0,0,28,0,1};
static u8 pdn_gw[16];static u32 pdn_gw_ok,pdn_echo_gw,pdn_dns,pdn_seen_n;static struct {u8 proto,a,b,probe;} pdn_seen[24];
static u32 pdn_now(u64 now){return (u32)div_u64(now-q1_ap_first_ns,1000000);}
/* 0d09 (IP configuration): flags bit 6 = link-local IPv6 address at data offset 35. 0d10: session status. */
static void ims_net_setup(struct net_device *dev){dpm_net_setup(dev);dev->mtu=1400;}
/* n083: called for SIM2's 0d09 of CID 6 with P-CSCF. The interface is the latest queue-3 mapping, which the modem sends
 * between the activation and this configuration; never SIM1's IMS interface or the internet session's.
 * ll NULL: a session with IPv4 alone, p1 its address and p2 its three P-CSCF. a22x-ims-net puts that address on the
 * interface, as there is no router to announce one. */
static void ims2_config(const u8 *ll,const u8 *p1,const u8 *p2)
{
 char alias[160];int n;u32 ch=READ_ONCE(d18_map3_second);
 if(ch>7||ch==dpm_ims_ch||ch==READ_ONCE(pdn_netif))return;
 if(ll){memcpy(ims2_ll,ll,16);memcpy(ims2_pcscf[0],p1,16);memcpy(ims2_pcscf[1],p2,16);}
 if(!dpm_ims2){struct net_device *dev=alloc_netdev(0,"a22x2",NET_NAME_USER,ims_net_setup);
  if(!dev)return;
  if(register_netdev(dev)){free_netdev(dev);return;}
  dpm_ims2=dev;}
 /* A new session after a closed one gets another prefix. The address of the old one stayed next to it, with two of them
  * nobody can tell which is in use, and IMS of SIM2 did not come back. Down drops it; the setup starts as the first time. */
 if(READ_ONCE(ims2_closed)){rtnl_lock();dev_close(dpm_ims2);rtnl_unlock();}
 WRITE_ONCE(ims2_closed,0);
 WRITE_ONCE(dpm_ims2_ch,ch);
 n=ll?scnprintf(alias,sizeof(alias),"%pI6c %pI6c %pI6c",ims2_ll,ims2_pcscf[0],ims2_pcscf[1]):
  scnprintf(alias,sizeof(alias),"v4=%pI4 pcscf4=%pI4,%pI4,%pI4",p1,p2,p2+4,p2+8);
 /* A pre-existing alias is not evidence for a new configuration. */
 if(dev_set_alias(dpm_ims2,alias,n)>=0&&READ_ONCE(ims2_cfg_n)!=~0U)
  smp_store_release(&ims2_cfg_n,READ_ONCE(ims2_cfg_n)+1);
}
/* 0d09 for session 3: link-local address and two P-CSCF addresses into the alias of a22x1 (read by the SIP client).
 * With ll NULL as for ims2_config. */
static void ims_config(const u8 *ll,const u8 *p1,const u8 *p2)
{
 char alias[160];int n;
 if(ll){memcpy(ims_ll,ll,16);memcpy(ims_pcscf[0],p1,16);memcpy(ims_pcscf[1],p2,16);}
 ims_phase=3;
 if(!dpm_ims){struct net_device *dev=alloc_netdev(0,"a22x1",NET_NAME_USER,ims_net_setup);
  if(!dev)return;
  if(register_netdev(dev)){free_netdev(dev);return;}
  dpm_ims=dev;}
 /* As for SIM2: down drops the address of the session before this one. */
 if(ims1_over){rtnl_lock();dev_close(dpm_ims);rtnl_unlock();}
 ims1_over=false;
 n=ll?scnprintf(alias,sizeof(alias),"%pI6c %pI6c %pI6c",ims_ll,ims_pcscf[0],ims_pcscf[1]):
  scnprintf(alias,sizeof(alias),"v4=%pI4 pcscf4=%pI4,%pI4,%pI4",p1,p2,p2+4,p2+8);
 if (dev_set_alias(dpm_ims,alias,n)>=0 && READ_ONCE(ims1_published)!=~0U) {
  WRITE_ONCE(ims1_ifindex,dpm_ims->ifindex);
  smp_store_release(&ims1_published,READ_ONCE(ims1_published)+1);
 }
}
/* n059: the session's IPv4 part (0d09 flags: 01 address at data offset 3, 02/04 DNS at 7/11) and which families came;
 * whether the opening status was cause 2e (the operator that needs stock's reopening cycle) or any opening was seen. */
static u8 pdn_v4[12];static u32 pdn_v4_ok,pdn_v6_ok,pdn_2e,pdn_open_seen;static u64 pdn_cfg_ns;
/* n059: the access point of session 1 as a22x-modemd sets it (a22x_sms/apn), applied before the next definition. */
static struct {u8 type,auth;char apn[100],user[100],pass[100];} pdn_apn_new;static u32 pdn_apn_pending,pdn_apn_reopen,pdn_apn_set;
static DEFINE_SPINLOCK(pdn_apn_lock);
#include "primary_open.h"
static struct home_card d18_named_cards[2];
static void d18_resume_clear(void);
static struct primary_open d18_active;
static u32 d18_named_open;
static void d18_clear_active(void)
{
 if(!d18_active.type)return;
 memzero_explicit(&d18_active,sizeof(d18_active));
 WRITE_ONCE(d18_named_open,0);
}
static int pdn_alias(char *a,size_t n)
{
 /* Without a prefix of its own the session has no IPv6. Never show the address of the one before it. */
 static const u8 none[16];
 int k=scnprintf(a,n,"%pI6c %pI6c",pdn_ll,pdn_prefix_ok?pdn_src:none);
 if(pdn_v4_ok)k+=scnprintf(a+k,n-k," v4=%pI4 dns4=%pI4,%pI4",pdn_v4,pdn_v4+4,pdn_v4+8);
 return k;
}
static u32 pdn_last_pio;
static void pdn_publish_alias(struct net_device *dev,char *alias,int n)
{
 int rc=dev_set_alias(dev,alias,n);
 spin_lock_bh(&dpm_lock);
 dpm_addr.published++;
 if(rc<0)dpm_addr.alias_err++;
 dpm_addr.bound=rc>=0&&pdn_v6_ok&&pdn_prefix_ok&&pdn_rs;
 dpm_addr.selected_pio=dpm_addr.bound?pdn_last_pio:0;
 spin_unlock_bh(&dpm_lock);
}
static u64 d18_act_ns;
static u32 pdn_late4, pdn_late6;
static void pdn_config(const u8 *d,u32 flags,const u8 *v4)
{
 if(pdn_phase!=2){
  /* Count later family indications without changing the session. */
  if(pdn_phase>=3){
   if((flags&1)&&!pdn_v4_ok)pdn_late4++;
   if((flags&BIT(6))&&!pdn_v6_ok)pdn_late6++;
  }
  return;
 }
 /* d18: SIM2 needs the modem's own interface for this activation; without it the session times out and starts over */
 if(pdn_lane){u32 m=READ_ONCE(d18_map_netif);if(!d18_act_ns||READ_ONCE(d18_map_ns)<d18_act_ns||m>7)return;pdn_set_netif(m);pdn_ch=m;}
 if(flags&1){memcpy(pdn_v4,v4,12);if(!(flags&2))memset(pdn_v4+4,0,4);if(!(flags&4))memset(pdn_v4+8,0,4);pdn_v4_ok=1;}
 if((flags&BIT(6))&&d[0]==0xfe&&d[1]==0x80){memcpy(pdn_ll,d,16);pdn_v6_ok=1;}
 if(pdn_v6_ok||pdn_v4_ok){pdn_phase=3;pdn_cfg_ns=ktime_get_ns();pdn_ms[2]=pdn_now(pdn_cfg_ns);pdn_next=pdn_cfg_ns+300000000ULL;}
}
/* Back off consecutive refusals of an unconfirmed IMS setup only.
 * BOOTTIME includes suspend. A deadline comparison never schedules a wake. */
static u64 ims_retry_at;
static u32 ims_refusals;
static bool ims_open_seen;

static void ims_clear_refusals(void)
{
 ims_retry_at = 0;
 ims_refusals = 0;
}

static bool ims_packet_lte(void)
{
 return q1_packet_lte && q1_reg_n && q1_reg[q1_reg_n - 1].act == 33;
}

static u32 ims_packet_epoch;
static u64 ims_next,ims_act_ns;
static u32 pdn_st[6],pdn_st_n,pdn_cycle,pdn_cycles;
/* every session status of the modem (0d10), for a22x_sms/reports: the last 16 */
static struct {u32 ms,v,rx;} pdn_hist[16];static u32 pdn_hist_n;
static u32 pdn_reopen;static u64 pdn_phase_ns;
/* The session we have closed ourselves, lane and CID, until the next activation. Its closing report is an answer. The
 * report of any other session is not, however soon it comes: the first one of SIM2 was closed by the modem 0.6 s after
 * its configuration and that was taken for the closing of SIM1's just before it. */
static u32 pdn_deact_id,d18_reopen,pdn_renewed,d18_short;
static u32 pdn_session_id(void){return (pdn_lane<<8)|pdn_cid;}
/* SIM2: pauses before the session which was refused or closed within 10 s is opened again, as Android's for the internet
 * (telephony_data_setup_retry_rules_string_array). After 20 of them only a new registration or a change of the SIM opens
 * it. One which has lived longer is opened again at once. */
static const u16 d18_retry_ds[]={25,30,50,100,150,200,400,600,1200,2400,6000,12000,18000};
static u32 d18_reg_key;
static u32 d18_reg_now(void){const struct sim2_tracker *t=&d17_live.slot[1].v;return t->reg[1]|(u32)t->act[1]<<16;}
/* Known to be without packet service. No report yet is no answer. */
static bool d18_away(void){u32 c=d17_live.slot[1].v.reg[1];return c&&c!=3&&c!=7;}
static u64 d18_close_wait(void)
{
 u32 n=d18_short;
 d18_reg_key=d18_reg_now();
 if(pdn_phase>=3&&ktime_get_ns()-pdn_cfg_ns>=10000000000ULL){d18_short=0;return 0;}
 if(n<20)d18_short++;
 return n>=20?1ULL<<62:d18_retry_ds[min_t(u32,n,ARRAY_SIZE(d18_retry_ds)-1)]*100000000ULL;
}
/* Open the internet session again from the start; while it is refused (as with this access point in GSM, where stock
 * Android retries every few seconds too) every few seconds. */
static u32 pdn_unanswered;	/* attempts given up after 20 s */
static void pdn_restart(u64 wait)
{
 d18_resume_clear();
 d18_release.phase=RELEASE_IDLE;
 d18_clear_active();
 d18_reopen=0;
 spin_lock_bh(&dpm_lock);
 dpm_addr.bound=0;
 dpm_addr.selected_pio=0;
 spin_unlock_bh(&dpm_lock);
 /* The same sequence as at the start (with IMS and closing session 1): define and activate alone were closed again
  * after 1.4 s, over and over (n051, back from GSM to LTE); the full one reopened twice in 13 s (n050). */
 pdn_phase=0;pdn_cycle=pdn_cycles=0;pdn_rs=pdn_ra=pdn_prefix_ok=pdn_gw_ok=0;pdn_v4_ok=pdn_v6_ok=pdn_2e=pdn_open_seen=0;pdn_reopen++;pdn_next=ktime_get_ns()+wait;
}
static void pdn_status(u32 v){
 if((v&0xffff)==0x0101){pdn_open_seen=1;if((v>>16)==0x2e)pdn_2e=1;}
 /* 0d10: byte 0 the session (1: internet), byte 1 its state (3: closed: radio off, the network, a sleep). The same
  * sequence as at the start opens it again once the modem is registered; the network interface stays. */
 if(dpm_net&&(v&0xffff)==0x0101&&(v>>16)==0x2e&&pdn_phase<=3&&pdn_cycles<2)pdn_cycle=0;
 /* not the closing that the opening sequence itself asks for (its third step) */
 if((v&0xff)==1&&((v>>8)&0xff)==3&&pdn_deact_id!=pdn_session_id()&&(pdn_phase>=4||(dpm_net&&pdn_phase>=1)))pdn_restart(pdn_lane?d18_close_wait():pdn_phase>=4?0:3000000000ULL);
 /* Session 2 came up after session 1 was already open (seen once at a start: 000101, then 000102, and no packet was
  * received any more). Stock opens session 1 again after session 2 for the same reason; do the sequence over. */
 if(v==0x000102&&pdn_phase>=4)pdn_restart(0);
 if ((v & 0xffff) == 0x0103 && ims_phase >= 2) {
  ims_open_seen = true;
  ims_clear_refusals();
 }
 if ((v & 0xffff) == 0x0303 && ims_phase >= 2) {
  /* A session configured by 0d09 is already in phase 3, even
   * without a separate OPEN. Never defer its first recovery. */
  if (ims_phase == 2 && !ims_open_seen && q1_packet_lte &&
      ims_packet_epoch == q1_packet_epoch) {
   if (ims_refusals < 7)
    ims_refusals++;
   /* Allow the first ordinary recovery without a new delay. */
   if (ims_refusals >= 2)
    ims_retry_at = ktime_get_boottime_ns() +
     min_t(u64, 30000000000ULL << (ims_refusals - 2), 600000000000ULL);
  } else {
   ims_clear_refusals();
  }
  if (ims_phase == 3)
   ims1_over = true;
  ims_open_seen = false;
  ims_phase = 0;
 }
 pdn_0d10=v;if(pdn_st_n<6)pdn_st[pdn_st_n++]=v;pdn_hist[pdn_hist_n%16].ms=pdn_now(ktime_get_ns());pdn_hist[pdn_hist_n%16].v=v;pdn_hist[pdn_hist_n++%16].rx=dpm_rx_pd;}
/* Preserve n113 selection. A subsequent change of the prefix
 * invalidates source comparisons until the next alias publication. */
static void pdn_note_pio(u32 ch,const u8 *pio)
{
 u32 valid=get_unaligned_be32(pio+4);
 u32 preferred=get_unaligned_be32(pio+8);
 u32 flags=(!valid?1:0)|(!preferred?2:0)|(preferred>valid?4:0)|
           (!(pio[3]&0x40)?8:0);
 spin_lock_bh(&dpm_lock);
 dpm_addr.pio++;
 dpm_addr.ra_ch=ch;
 if(!valid)dpm_addr.withdrawn++;
 if(valid&&!preferred)dpm_addr.deprecated++;
 if(preferred>valid)dpm_addr.invalid++;
 if(!(pio[3]&0x40))dpm_addr.no_auto++;
 if(pdn_phase==5)dpm_addr.post++;
 if(dpm_addr.bound&&memcmp(pdn_src,pio+16,8)){
  dpm_addr.bound=0;
  dpm_addr.drift++;
 }
 pdn_last_pio=flags;
 memcpy(pdn_src,pio+16,8);
 pdn_prefix_ok=1;
 spin_unlock_bh(&dpm_lock);
}

static void pdn_rx(u32 ch,const u8 *d,u32 len)
{
 u32 o;
 if(ch!=READ_ONCE(pdn_netif))return; /* the internet session's interface (0 for SIM1) */
 if(len>=48&&(d[0]>>4)==6&&pdn_seen_n<ARRAY_SIZE(pdn_seen)){pdn_seen[pdn_seen_n].proto=d[6];pdn_seen[pdn_seen_n].a=d[40];pdn_seen[pdn_seen_n].b=d[41];pdn_seen[pdn_seen_n++].probe=(u8)pdn_echo;}
 if(len>=56&&(d[0]>>4)==6&&d[6]==17&&!d[40]&&d[41]==53&&d[48]==0xa2&&d[49]==0x2e){pdn_dns++;return;}
 if(len<48||(d[0]>>4)!=6||d[6]!=58)return;
 if(d[40]==134&&len>=56){
  if(!pdn_gw_ok){memcpy(pdn_gw,d+8,16);pdn_gw_ok=1;}
  if(!pdn_ra++){pdn_ch=ch;pdn_ms[4]=pdn_now(ktime_get_ns());}
  for(o=56;o+2<=len&&d[o+1]&&o+8U*d[o+1]<=len;o+=8U*d[o+1])if(d[o]==3&&d[o+1]==4&&d[o+2]==64)pdn_note_pio(ch,d+o);
  /* n060 (D10): the advertisement with its prefix lets the session go on at the next poll, not after the 2 s RS pause */
  if(pdn_phase==3&&pdn_prefix_ok)pdn_next=0;
 }else if(d[40]==129&&d[44]==0xa2&&d[45]==0x2e&&pdn_phase==4){if(d[8]==0xfe){pdn_echo_gw++;return;}pdn_reply++;if(pdn_reply==1){pdn_ms[5]=pdn_now(ktime_get_ns());pdn_rtt_ms=(u32)div_u64(ktime_get_ns()-pdn_echo_ns,1000000);}}
}
/* d18: switch of the internet session between the SIMs, run in pdn_tick's worker. Each step is one frame; a reply that
 * does not come within 5 s, or does not match what stock received, ends the switch with nothing further sent. */
static u32 d18_want,d18_step,d18_fail,d18_switches,d18_seen;static u64 d18_ns;
static struct {u8 type,auth;char apn[100],user[100],pass[100];} d18_new;
static u8 d18_save_def[sizeof(pdn_define)],d18_save_act[sizeof(pdn_activate)];static bool d18_saved;
static int d17_view(struct d17_pair *out, unsigned int first);
#include "primary_open.inc"
#include "primary_first.inc"
#include "primary_resume.inc"
static void d18_end(u32 fail)
{
 if(fail&&d18_queued.type)d18_named_drop++;
 memzero_explicit(&d18_queued,sizeof(d18_queued));
 d18_fail=fail;d18_step=0;smp_store_release(&d18_want,0U);
}
static void d18_run(u64 now)
{
 u32 to=READ_ONCE(d18_want)==1?1:0,from=to^1;   /* to: the lane being selected */
 static const u8 sel1[2]={1,0},sel0[2]={0,0};
 static u8 off5[sizeof(pdn_deactivate)];
 if(to==pdn_lane&&!d18_step){d18_end(1);return;}
 if(d18_queued.type&&!d18_still_valid(&d18_queued,true)){
  /* Do not publish a stale command. A SET already on the wire must
   * still get its verdict before the normal handover can complete. */
  if(d18_step<=2){d18_end(6);return;}
  memzero_explicit(&d18_queued,sizeof(d18_queued));d18_named_drop++;
 }
 switch(d18_step){
 case 0:{struct q1_ap_step get={0,0x08,0x16,2,0,NULL,(u8)to};
  d18_seen=READ_ONCE(d18_rx_get_n);if(q1_ap_publish(&get,now)){d18_step=1;d18_ns=now;}return;}
 case 1:
  if(READ_ONCE(d18_rx_get_n)==d18_seen){if(now-d18_ns>5000000000ULL)d18_end(2);return;}
  /* The modem has given it to this SIM already, for example because the other card was pulled. Stock then sends no SET. */
  if(READ_ONCE(d18_rx_get)==(to|((to?195U:193U)<<8))){d18_step=4;return;}
  /* stock: the new SIM's port names the previous owner */
  if(READ_ONCE(d18_rx_get)!=(from|((to?195U:193U)<<8))){d18_end(3);return;}
  d18_step=2;fallthrough;
 case 2:{struct q1_ap_step set={0,0x08,0x16,3,2,to?sel1:sel0,(u8)to};
  d18_seen=READ_ONCE(d18_rx_verdict_n);if(q1_ap_publish(&set,now)){d18_step=3;d18_ns=now;}return;}
 case 3:
  if(READ_ONCE(d18_rx_verdict_n)==d18_seen){if(now-d18_ns>5000000000ULL)d18_end(4);return;}
  if(READ_ONCE(d18_rx_verdict)!=(0x80|((to?195U:193U)<<8))){d18_end(5);return;}
  d18_step=4;fallthrough;
 case 4:{
  /* close the old owner's internet session on its own port, then hand the session logic to the new lane */
  struct q1_ap_step off={0,0x0d,0x04,3,sizeof(pdn_deactivate),pdn_deactivate,(u8)from};
  u32 tx=q1_live.tx,seq=from?q1_ipc1_master_next:q1_live.cap.master_next;
  bool settled=pdn_phase==5 && pdn_lane==from && pdn_cid==(from?5:1) &&
    !d17_guard.pending && !q1_live.blocked && d17_live.cursor==q1_live.rx &&
    q1_scan_at==q1_live.rx && q1_read(NULL,A22X_RPC_RING,12)==q1_live.rx;
  if(from){memset(off5,0,sizeof(off5));off5[1]=(u8)pdn_cid;off.data=off5;}
  if(!q1_ap_publish(&off,now))return;
  pdn_deact_id=pdn_session_id();pdn_renewed=0;d18_short=0;
  if(to){
   /* Always the present one: SIM1 may have got another card or access point since the first change. */
   {memcpy(d18_save_def,pdn_define,sizeof(pdn_define));memcpy(d18_save_act,pdn_activate,sizeof(pdn_activate));d18_saved=true;}
   memset(pdn_define+2,0,sizeof(pdn_define)-2);pdn_define[1]=5;pdn_define[2]=d18_new.type;memcpy(pdn_define+3,d18_new.apn,100);
   memset(pdn_activate+2,0,sizeof(pdn_activate)-2);pdn_activate[1]=5;pdn_activate[2]=d18_new.auth;
   memcpy(pdn_activate+6,d18_new.user,100);memcpy(pdn_activate+106,d18_new.pass,100);pdn_activate[238]=d18_new.auth?1:0;
   pdn_cid=5;pdn_set_netif(0xff);
  }else{
   if(d18_saved){memcpy(pdn_define,d18_save_def,sizeof(pdn_define));memcpy(pdn_activate,d18_save_act,sizeof(pdn_activate));}
   pdn_cid=1;pdn_set_netif(0);
  }
  d18_act_ns=0;WRITE_ONCE(pdn_lane,to);pdn_ch=READ_ONCE(pdn_netif)>7?0:READ_ONCE(pdn_netif);
  pdn_restart(DDS_RELEASE_NS);
  release_start(&d18_release,from,seq,dds_pair_keys(&d17_live),now,
                settled && tx!=q1_live.tx);
 if(!to&&d18_queued.type){
  d18_active=d18_queued;
  WRITE_ONCE(d18_named_open,1);
 }
  d18_switches++;d18_end(0);
  return;}
 }
}
/* Session 3 of SIM1 ends with its card. Its interface kept the address of the
 * old card: the client registered from there without an answer, and next to
 * the address of the new card nobody could tell which one is in use. Close
 * the interface and take the alias away before any session of the new card.
 * Session 6 of SIM2, which the service opens, the same. */
static const u8 ims_off3[sizeof(pdn_deactivate)]={0,3};
static const struct q1_ap_step ims_close3={0,0x0d,0x04,3,sizeof(ims_off3),ims_off3};
static const u8 ims2_off6[sizeof(pdn_deactivate)]={0,6};
static const struct q1_ap_step ims2_close6={0,0x0d,0x04,3,sizeof(ims2_off6),ims2_off6,1};
static void ims_net_forget(struct net_device *dev)
{
 if(!dev)return;
 dev_set_alias(dev,"",0);
 rtnl_lock();dev_close(dev);rtnl_unlock();
}
/* False: the modem has not taken the closing yet. */
static bool ims2_card_tick(u64 now)
{
 bool absent;
 if(!ims2_card_gone(&absent,now))return true;
 if(!absent&&!q1_ap_publish(&ims2_close6,now))return false;
 ims2_session_forget();
 WRITE_ONCE(ims2_closed,0);
 ims_net_forget(dpm_ims2);
 smp_store_release(&ims2_cfg_n,0U);
 return true;
}
static bool ims_card_tick(u64 now)
{
 bool absent;
 if((!ims_phase&&!mode_key_valid(ims1_card))||!ims1_card_gone(&absent))return true;
 /* A removed card has no session. Another state of the card can leave one,
  * and the modem does not answer an activation of an open session. */
 if(ims_phase>=2&&!absent&&!q1_ap_publish(&ims_close3,now))return false;
 memset(&ims1_card,0,sizeof(ims1_card));
 ims_phase=0;ims_next=0;ims1_over=false;ims_open_seen=false;ims_clear_refusals();
 ims_net_forget(dpm_ims);
 return true;
}
/* Close this SIM's internet session. The modem does not answer an activation of a session which is open already, so
 * an attempt which is given up after its activation is closed first, as Samsung's RIL does (CancelDataCall). */
static bool pdn_off(u64 now)
{
 static u8 off[sizeof(pdn_deactivate)];
 struct q1_ap_step step={0,0x0d,0x04,3,sizeof(off),off,(u8)pdn_lane};
 off[1]=(u8)pdn_cid;
 if(!q1_ap_publish(&step,now))return false;
 pdn_deact_id=pdn_session_id();return true;
}
/* SIM2 has the internet session and its card is pulled. The definition of the session names the access point of that
 * card, and the service gives another one only with a change of the SIM. So a new card in this slot was refused by its
 * network, for as long as SIM2 kept the session. Go back to where a start begins: the session belongs to SIM1 again, and
 * the service moves it to SIM2 with the access point of the card which is there then. The modem hears nothing of it; the
 * next change asks first which SIM has the data. While the card of SIM1 stays, the service moves the session itself. */
static bool d18_pulled;
/* The state of a card, or -1 at a moment which cannot tell. */
static int d18_card(u32 i)
{
 const struct d17_slot *slot=&d17_live.slot[i];
 return d17_live.valid&&!d17_live.lost&&!slot->gaps&&slot->v.seen?(int)slot->v.status:-1;
}
static bool d18_card_tick(u64 now)
{
 int card=d18_card(1);
 bool absent=card==SIM2_ABSENT;
 if(!pdn_lane){d18_pulled=false;return true;}
 if(card<0||(!absent&&!d18_pulled))return true;
 d18_pulled=true;
 if(smp_load_acquire(&d18_want)||d18_step||!d18_saved)return true;
 if(absent&&d18_card(0)!=SIM2_ABSENT)return true;
 /* The new card may have tried the old access point already. */
 if(!absent&&pdn_phase>=2&&!pdn_off(now))return false;
 memcpy(pdn_define,d18_save_def,sizeof(pdn_define));memcpy(pdn_activate,d18_save_act,sizeof(pdn_activate));
 pdn_cid=1;pdn_set_netif(0);pdn_deact_id=0;pdn_renewed=0;d18_short=0;d18_act_ns=0;
 WRITE_ONCE(pdn_lane,0);pdn_ch=0;d18_pulled=false;
 pdn_restart(DDS_RELEASE_NS);
 d18_switches++;
 return true;
}
static void ims_epoch_tick(void)
{
 /* An in-flight ACT still belongs to the old registration. */
 if (ims_phase < 2 && ims_packet_epoch != q1_packet_epoch) {
  ims_packet_epoch = q1_packet_epoch;
  ims_clear_refusals();
  if (ims_phase == 1)
   ims_phase = 0;
 }
}
/* One step of the opening of session 3, a frame at a time. */
static void ims_open_step(u64 now)
{
 static const u8 def3[142]={1,3,6,'I','M','S',[126]=3},act3[241]={3,3};
 static const struct q1_ap_step d3={0,0x0d,0x01,3,sizeof(def3),def3},a3={0,0x0d,0x04,3,sizeof(act3),act3};
 u32 before=q1_live.tx;
 if (!ims_packet_lte()) {
  /* A pending definition must be repeated after loss of registration.
   * Never close or reset an activated or established session here. */
  ims_phase = 0;
  return;
 }
 if (ims_retry_at && ktime_get_boottime_ns() < ims_retry_at)
  return;
 if(q1_ap_publish(ims_phase?&a3:&d3,now)){
  ims_phase++;
  if(ims_phase==2){
   ims_act_ns=now;
   ims_opens=ims1_session_act(READ_ONCE(ims1_published),q1_live.tx!=before);
  }
 }
 ims_next=now+300000000ULL;
}
/* The modem answers an activation with a configuration or a refusal. One
 * which stays without either is closed after 20 s and tried again. */
static void ims_answer_tick(u64 now)
{
 if(ims_phase!=2||now-ims_act_ns<=20000000000ULL||!q1_ap_publish(&ims_close3,now))return;
 ims_phase=0;ims_open_seen=false;ims_next=now+30000000000ULL;
}
/* The internet session of either SIM normally comes first. A SIM without
 * mobile data, or data on the other SIM which has none, must not keep SIM1
 * without calls: after 30 s of LTE its session is opened without waiting. */
static bool ims_alone(u64 now)
{
 return !pdn_phase&&!d18_step&&!smp_load_acquire(&d18_want)&&ims_phase<2&&
        (q1_reg_ok&BIT(3))&&ims_packet_lte()&&now-q1_reg_since>=30000000000ULL;
}
static void pdn_tick(void)
{
 const struct q1_ap_step def={0,0x0d,0x01,3,sizeof(pdn_define),pdn_define,(u8)pdn_lane},act={0,0x0d,0x04,3,sizeof(pdn_activate),pdn_activate,(u8)pdn_lane};
 u64 now=ktime_get_ns();u8 *b;
 if(!dpm_ready||!q1_ap_first_ns)return;
 /* The modem is writing: d17_capture() reads its queue again on the next turn, 20 ms at most, and until then neither
  * card can be read. That is no change of a card. Taken for one, it dropped the definition whose answer was arriving. */
 if(READ_ONCE(d17_guard.pending))return;
 if(!ims_card_tick(now)||!ims2_card_tick(now)||!d18_card_tick(now))return;
 ims_answer_tick(now);
 if(ims_alone(now)&&now>=ims_next){
  ims_epoch_tick();
  ims_open_step(now);
 }
 d18_resume_expire();
 /* A long pause of SIM2's session ends with a new registration, and it never holds back a change of the SIM. */
 if(pdn_lane&&!pdn_phase&&d18_short&&now<pdn_next){
  if(smp_load_acquire(&d18_want))pdn_next=now;
  else if(d18_reg_key!=d18_reg_now()){d18_reg_key=d18_reg_now();if(!d18_away()){d18_short=0;pdn_next=now;}}
 }
 if(now<pdn_next){
  if(pdn_phase || d18_release.phase!=RELEASE_DONE ||
     !release_ready(&d18_release,dds_pair_keys(&d17_live),now,pdn_lane,
        !smp_load_acquire(&d18_want) && !d18_step && !d18_fail &&
        !d17_guard.pending && !q1_live.blocked && d17_live.cursor==q1_live.rx &&
        q1_scan_at==q1_live.rx && q1_read(NULL,A22X_RPC_RING,12)==q1_live.rx))return;
  WRITE_ONCE(d18_early_count,d18_early_count+1);
  WRITE_ONCE(d18_early_ms,(u32)div_u64(pdn_next-now,1000000));
 }else if(d18_release.phase){
  d18_release.phase=RELEASE_IDLE;
 }
 pdn_next=now+20000000ULL;
 if(smp_load_acquire(&d18_want)){d18_close_first(false);d18_run(now);return;}
 if(pdn_phase>=4)d18_clear_active();
 if(d18_active.type&&!d18_still_valid(&d18_active,false)){
  bool sent=pdn_phase>=2;
  /* A definition waiting for ACT cannot be used for a different card.
   * Discard it and re-enter normal registration with the saved default. */
  if(sent&&!pdn_off(now))return;
  d18_named_drop++;
  pdn_restart(sent?2000000000ULL:1000000000ULL);return;
 }
 if(pdn_lane&&!pdn_phase&&d18_away())return;	/* no session without a registration */
 /* The first session after an attach carries no internet traffic with this operator (0d10 status 2e, seen under stock
  * Android too). Stock brings up IMS, closes the first session and opens it again with the same frames.
  * n059: only when the opening said so (cause 2e); other networks open it usable. Waits up to 3 s for the status
  * (Telekom: it came 0-0.4 s after the 0d09; a network that sends it costs no wait).
  * The same for either SIM: this is about the network of a card, not about its slot. Only the two steps for the IMS
  * session belong to SIM1, the service opens that of SIM2. A network which always says so gets two tries. */
 if(pdn_phase==3&&pdn_cycle<5&&!pdn_2e){
  if(!pdn_open_seen&&now-pdn_cfg_ns<3000000000ULL)return;
  pdn_cycle=5;
 }
 if(pdn_phase==3&&pdn_cycle<5){
  static u8 off[sizeof(pdn_deactivate)];
  const struct q1_ap_step re[5]={{0,0x0d,0x01,3,sizeof(pdn_define2),pdn_define2},{0,0x0d,0x04,3,sizeof(pdn_activate2),pdn_activate2},
   {0,0x0d,0x04,3,sizeof(off),off,(u8)pdn_lane},def,act};
  static const u64 after[5]={20000000ULL,1000000000ULL,3300000000ULL,20000000ULL,20000000ULL};
  if(pdn_lane&&pdn_cycle<2)pdn_cycle=2;
  off[1]=(u8)pdn_cid;
  if(pdn_cycle==3){
   if(!d18_publish_definition(&re[3],now))return;
  }else if(!q1_ap_publish(&re[pdn_cycle],now))return;
  if(pdn_cycle==2)pdn_deact_id=pdn_session_id();
  if(pdn_cycle==4){pdn_deact_id=0;d18_act_ns=now;}
  pdn_next=now+after[pdn_cycle];
  if(++pdn_cycle==5){pdn_cycles++;pdn_phase=2;pdn_prefix_ok=pdn_ra=pdn_rs=pdn_gw_ok=0;pdn_v4_ok=pdn_v6_ok=0;pdn_ms[1]=pdn_now(now);}
  return;
 }
 /* n059: another access point for session 1 (a22x_sms/apn): close the open session; it is opened again with it.
  * Also when it came while the session was opening (it is applied only before a definition) */
 /* While SIM2 has the session, SIM1's access point lies in the saved copy. Change it there at once: no session of
  * SIM1 is open, and the return to SIM1 is allowed only with the right one. */
 if(pdn_lane&&d18_saved&&READ_ONCE(pdn_apn_pending)){
  unsigned long f;spin_lock_irqsave(&pdn_apn_lock,f);
  memset(d18_save_def+2,0,sizeof(d18_save_def)-2);d18_save_def[2]=pdn_apn_new.type;memcpy(d18_save_def+3,pdn_apn_new.apn,100);
  memset(d18_save_act+2,0,sizeof(d18_save_act)-2);d18_save_act[2]=pdn_apn_new.auth;
  memcpy(d18_save_act+6,pdn_apn_new.user,100);memcpy(d18_save_act+106,pdn_apn_new.pass,100);d18_save_act[238]=pdn_apn_new.auth?1:0;
  pdn_apn_pending=0;pdn_apn_reopen=0;pdn_apn_set++;spin_unlock_irqrestore(&pdn_apn_lock,f);
 }
 if(!pdn_lane&&(READ_ONCE(pdn_apn_reopen)||READ_ONCE(pdn_apn_pending))&&pdn_phase>=4){
  static const struct q1_ap_step off={0,0x0d,0x04,3,sizeof(pdn_deactivate),pdn_deactivate};
  if(q1_ap_publish(&off,now)){if(READ_ONCE(pdn_apn_reopen))pdn_renewed++;pdn_deact_id=pdn_session_id();pdn_apn_reopen=0;pdn_restart(2000000000ULL);}
  return;
 }
 /* The same for SIM2's session, with the access point it already has. */
 if(pdn_lane&&READ_ONCE(d18_reopen)&&pdn_phase>=4){
  static u8 off5[sizeof(pdn_deactivate)];
  struct q1_ap_step off={0,0x0d,0x04,3,sizeof(off5),off5,(u8)pdn_lane};
  off5[1]=(u8)pdn_cid;
  if(q1_ap_publish(&off,now)){pdn_renewed++;pdn_deact_id=pdn_session_id();pdn_restart(2000000000ULL);}
  return;
 }
 if(!pdn_lane&&pdn_phase==0&&READ_ONCE(pdn_apn_pending)){
  unsigned long f;spin_lock_irqsave(&pdn_apn_lock,f);
  memset(pdn_define+2,0,sizeof(pdn_define)-2);pdn_define[2]=pdn_apn_new.type;memcpy(pdn_define+3,pdn_apn_new.apn,100);
  memset(pdn_activate+2,0,sizeof(pdn_activate)-2);pdn_activate[2]=pdn_apn_new.auth;
  memcpy(pdn_activate+6,pdn_apn_new.user,100);memcpy(pdn_activate+106,pdn_apn_new.pass,100);pdn_activate[238]=pdn_apn_new.auth?1:0;
  pdn_apn_pending=0;pdn_apn_set++;spin_unlock_irqrestore(&pdn_apn_lock,f);
 }
 if(pdn_phase==0){
  if(pdn_lane||((q1_reg_ok&BIT(3))&&now-q1_reg_since>=1500000000ULL)){
   if(d18_first_wait(now))return;
   d18_close_first(true);
   if(d18_resume_wait())return;
   if(d18_publish_definition(&def,now)){pdn_phase=1;pdn_phase_ns=now;pdn_ms[0]=pdn_now(now);}
  }
  return;
 }
 /* a reopen that the modem neither completes nor refuses starts over; n059: the first opening too (an access point
  * the network refuses, e.g. another operator's SIM before a22x-modemd has set its own, must not stay stuck) */
 if(pdn_phase>=1&&pdn_phase<=3&&now-pdn_phase_ns>20000000000ULL){
  u64 wait=pdn_phase>=2?2000000000ULL:0;
  if(wait&&!pdn_off(now))return;
  pdn_unanswered++;
  if(pdn_lane)wait=max(wait,d18_close_wait());
  pdn_restart(wait);return;
 }
 if(pdn_phase==1){if(q1_ap_publish(&act,now)){pdn_phase=2;pdn_deact_id=0;pdn_ms[1]=pdn_now(now);d18_act_ns=now;}return;}
 /* the advertisement may arrive before or after the 0d09 message: go on when both are known */
 if(pdn_phase==3&&pdn_prefix_ok&&pdn_rs){memcpy(pdn_src+8,pdn_ll+8,8);pdn_phase=4;}
 /* n059: a session with IPv4 only needs no router advertisement; one whose IPv6 does not come up goes on with IPv4 */
 if(pdn_phase==3&&pdn_v4_ok&&(!pdn_v6_ok||(pdn_rs>=4&&!pdn_prefix_ok&&now-pdn_cfg_ns>8000000000ULL)))pdn_phase=4;
 if(pdn_phase==3&&pdn_v6_ok&&pdn_rs<4){
  /* after a reopen the network interface already sends: share the ring and its buffers with it */
  {int r;spin_lock_bh(&dpm_lock);dpm_check_power();b=dpm_txslot();b[40]=133;pdn_icmp6(b,pdn_ll,pdn_rtr,8);r=dpm_tx(pdn_ch,48);spin_unlock_bh(&dpm_lock);
   if(!r){if(!pdn_rs)pdn_ms[3]=pdn_now(now);pdn_rs++;}}
  pdn_next=now+2000000000ULL;return;
 }
 ims_epoch_tick();
 /* Require the service registration view and a packet LTE report. Limit
  * this guard to the optional IMS setup after the internet is up.
  * The initial attach sequence, including the 0x2e cycle, is independent. */
 if (pdn_phase == 5 && ims_phase < 2 && now - pdn_phase_ns > 3000000000ULL) {
  if(now>=ims_next)ims_open_step(now);
  return;
 }
 if(pdn_phase==4){
  pdn_phase=5;pdn_phase_ns=now;pdn_ms[5]=pdn_now(now);
  if(!dpm_net)dpm_net_up(pdn_ll,pdn_src);
  else{char alias[160];int n=pdn_alias(alias,sizeof(alias));pdn_publish_alias(dpm_net,alias,n);}
 }
}
/* The block hands out buffers in ring order, but returns them in the order of its payload ring, which differs when it
 * puts packets of the radio back in order. So an entry may be given back only when every entry before it is free too
 * (stock: bid_btable, _97_REORDER_BAT_PAGE_TABLE_): a plain count would hand it buffers that it still holds. */
struct dpm_rel{u32 at,done,hold;};
static unsigned long dpm_bat_done[BITS_TO_LONGS(DPM_BAT)],dpm_frg_done[BITS_TO_LONGS(DPM_BAT)];
static struct dpm_rel dpm_bat_rel,dpm_frg_rel;
static u32 dpm_rx_dp,dpm_rx_twice;
/* marks one entry; returns how many can go back now. 'done' are free entries behind one that is still held. */
static u32 dpm_release(struct dpm_rel *r,unsigned long *map,u32 n,u32 id)
{
 u32 k=0;
 if(__test_and_set_bit(id,map)){dpm_rx_twice++;return 0;}
 r->done++;
 while(r->done&&__test_and_clear_bit(r->at,map)){r->at=(r->at+1)%n;r->done--;k++;}
 r->hold=max(r->hold,r->done);
 return k;
}
/* Each packet carries the low 16 bits of a number from before the radio (count_l; measured 23.12: one more with each
 * packet, and every hole in the server's IPv4 IDs is a hole here). A packet marked "drop" came after the modem had
 * stopped waiting for it. */
static struct {u16 last;bool on;} dpm_sn[8];static u32 dpm_sn_lost,dpm_sn_holes,dpm_late_up;
static void dpm_sn_note(u32 ch,u16 n)
{
 u16 step;
 if(ch>7)return;
 step=n-dpm_sn[ch].last;
 if(dpm_sn[ch].on&&step>1&&step<3000){dpm_sn_lost+=step-1;dpm_sn_holes++;}
 dpm_sn[ch].last=n;dpm_sn[ch].on=true;
}
/* The stock driver throws the late packets away, and so does this one. For a measurement late_rx=1 hands those of the
 * internet session to the stack, out of order; those of the IMS sessions never. */
static bool late_rx;
module_param_named(late_rx,late_rx,bool,0600);	/* not module_param(): load_only_params.h hides those */
MODULE_PARM_DESC(late_rx,"internet session: pass on packets which the modem marked as late (default: no, as stock)");
/* Receive ring: MSG entry (channel, error flag) followed by payload entries. Only metadata is kept. */
static void dpm_poll(void)
{
 u32 wr,n,bat=0,frg=0;
 if(!dpm_ready)return;
 pdn_tick();
 spin_lock_bh(&dpm_lock);dpm_check_power();spin_unlock_bh(&dpm_lock);
 dpm_polls++;
 wr=dpm_r(dpm_ao,AD+0x28)&0xffff;
 if(wr>=DPM_PIT||wr==dpm_rd)return;
 rmb();
 for(n=0;dpm_rd!=wr&&n<256;n++){
  u32 w0=le32_to_cpu(dpm_pit[4*dpm_rd]),w3=le32_to_cpu(dpm_pit[4*dpm_rd+3]);
  if(!(w3&BIT(16))){
   if(w0&1){dpm_rx_msg++;dpm_cur_ch=(w0>>16)&0xff;dpm_cur_dp=w0>>31;if(!dpm_cur_dp)dpm_sn_note(dpm_cur_ch,(u16)le32_to_cpu(dpm_pit[4*dpm_rd+1]));}
   else{
    u32 id=(w0>>3)&0x1fff,len=w0>>16;u8 *d;
    if(id>=((w0&4)?DPM_BAT:dpm_bat_n)){dpm_rx_bad++;}
    else{
     /* a record outside the buffer is dropped and counted; its buffer entry is still given back */
     {u32 c=(w0&4)?0:id/DPM_CHUNK,base=lower_32_bits((w0&4)?dpm_fbuf_d:dpm_buf_d[c]),at=le32_to_cpu(dpm_pit[4*dpm_rd+1])-base;if(!dpm_pit_inside(at,len,((w0&4)?DPM_FBUF:DPM_CHUNK)*DPM_STRIDE)){dpm_rx_bad++;d=NULL;}else d=((w0&4)?dpm_fbuf:dpm_buf[c])+at;}
     if(w0&4)frg+=dpm_release(&dpm_frg_rel,dpm_frg_done,DPM_BAT,id);else{bat+=dpm_release(&dpm_bat_rel,dpm_bat_done,dpm_bat_n,id);if(dpm_cur_dp){dpm_rx_dp++;if(d&&!(w0&2)&&READ_ONCE(late_rx)&&dpm_cur_ch==READ_ONCE(pdn_netif)){dpm_late_up++;dpm_dev_rx(dpm_net,d,len);}}if(d&&!dpm_cur_dp){dpm_ch_n[min(dpm_cur_ch,7U)]++;pdn_rx(dpm_cur_ch,d,len);if(w0&2)dpm_rx_multi++;else if(dpm_cur_ch==READ_ONCE(pdn_netif))dpm_dev_rx(dpm_net,d,len);else if(dpm_ims&&dpm_cur_ch==dpm_ims_ch)dpm_dev_rx(dpm_ims,d,len);else if(dpm_ims2&&dpm_cur_ch==READ_ONCE(dpm_ims2_ch))dpm_dev_rx(dpm_ims2,d,len);}}
     if(d){dpm_rx_pd++;dpm_rx_bytes+=len;}
     if(d&&!(w0&4)&&dpm_log_n<ARRAY_SIZE(dpm_log)){dpm_log[dpm_log_n].ms=(u32)div_u64(ktime_get_ns()-dpm_ns,1000000);dpm_log[dpm_log_n].len=(u16)len;dpm_log[dpm_log_n].ch=(u8)dpm_cur_ch;dpm_log[dpm_log_n].first=len?d[0]:0;dpm_log[dpm_log_n].proto=len>9?((d[0]>>4)==4?d[9]:d[6]):0;dpm_log[dpm_log_n++].dp=(u8)dpm_cur_dp;}
    }
   }
  }
  else{dpm_ig++;if(w3&BIT(23))dpm_reload++;}	/* the hardware's own re-ordering entries; bit 23: it asks for a reload */
  dpm_rd=(dpm_rd+1)%DPM_PIT;
 }
 if(dpm_cmd(DL+0x24,BIT(31)|n)||(frg&&dpm_cmd(DL+0x04,BIT(31)|BIT(16)|frg))||(bat&&dpm_cmd(DL+0x04,BIT(31)|bat))){dpm_tx_quiesce();dpm_rc=-EIO;}
}
static void dpm_stop(void)
{
 unsigned i;int k;
 struct net_device *ims;

 dpm_tx_quiesce();
 /* Both devices share the same TX ring. No spinlock across unregister. */
 ims=dpm_ims;
 if(ims){
  dpm_ims=NULL;
  unregister_netdev(ims);
  free_netdev(ims);
 }
 ims=dpm_ims2;	/* n083 */
 if(ims){
  dpm_ims2=NULL;WRITE_ONCE(dpm_ims2_ch,0xff);
  unregister_netdev(ims);
  free_netdev(ims);
 }
 dpm_net_down();
 if(dpm_stage>=4&&dpm_ao&&dpm_pd){
  dpm_ulrd=dpm_r(dpm_ao,0x00);
  dpm_last[0]=dpm_r(dpm_pd,MS+0x00);dpm_last[1]=dpm_r(dpm_pd,MS+0x50);dpm_last[2]=dpm_r(dpm_ao,AD+0x28);dpm_last[3]=dpm_r(dpm_ao,AD+0x18);dpm_last[4]=dpm_r(dpm_ao,0x1c);dpm_last[5]=dpm_r(dpm_pd,DL+0x0c);
  /* uplink arbitration off, downlink buffers off, wait for both to go idle */
  dpm_m(dpm_ao,0x1c,0xf00U,0);for(i=0;i<20000&&(dpm_r(dpm_pd,0x88)>>26)!=1;i++)udelay(1);
  dpm_m(dpm_pd,DL+0x0c,BIT(16),0);(void)dpm_cmd(DL+0x00,BIT(31));
  for(k=0;k<20000&&!(dpm_r(dpm_pd,DL+0xb4)&BIT(25));k++)udelay(1);
  dpm_stop_state=(i<20000?1:0)|(k<20000?2:0);
  dpm_w(dpm_ao,0x88,~0U);dpm_w(dpm_ao,0x98,~0U);dpm_w(dpm_pd,MS+0x00,~0U);dpm_w(dpm_pd,MS+0x50,~0U);
 }
 dpm_ready=0;
 pr_info("a22x_t20 dpm stage=%u rc=%d polls=%u msg=%u pd=%u bytes=%u bad=%u rd=%u stop_idle=%u isar_ul=%08x isar_dl=%08x pit=%08x bat=%08x arb=%08x con1=%08x\n",dpm_stage,dpm_rc,dpm_polls,dpm_rx_msg,dpm_rx_pd,dpm_rx_bytes,dpm_rx_bad,dpm_rd,dpm_stop_state,dpm_last[0],dpm_last[1],dpm_last[2],dpm_last[3],dpm_last[4],dpm_last[5]);
 pr_info("a22x_t20 pdn phase=%u tx=%u err=%u rs=%u ra=%u prefix=%u ch=%u echo=%u reply=%u rtt=%u st=%06x ms def=%u act=%u cfg=%u rs=%u ra=%u rep=%u ulrd=%08x\n",pdn_phase,pdn_tx_n,pdn_tx_err,pdn_rs,pdn_ra,pdn_prefix_ok,pdn_ch,pdn_echo,pdn_reply,pdn_rtt_ms,pdn_0d10,pdn_ms[0],pdn_ms[1],pdn_ms[2],pdn_ms[3],pdn_ms[4],pdn_ms[5],dpm_ulrd);
 pr_info("a22x_t20 pdn4 cycle=%u statuses=%u %06x %06x %06x %06x %06x %06x\n",pdn_cycle,pdn_st_n,pdn_st[0],pdn_st[1],pdn_st[2],pdn_st[3],pdn_st[4],pdn_st[5]);
 pr_info("a22x_t20 pdn2 gw_reply=%u dns=%u seen=%u prefix16=%02x%02x ll=%02x%02x iid_set=%u\n",pdn_echo_gw,pdn_dns,pdn_seen_n,pdn_src[0],pdn_src[1],pdn_ll[0],pdn_ll[1],pdn_src[8]||pdn_src[9]||pdn_src[14]||pdn_src[15]);
 for(i=0;i<pdn_seen_n;i++)pr_info("a22x_t20 pdn3 proto=%u a=%u b=%u probe=%u\n",pdn_seen[i].proto,pdn_seen[i].a,pdn_seen[i].b,pdn_seen[i].probe);
 for(i=0;i<dpm_log_n;i++)pr_info("a22x_t20 dpmrx ms=%u ch=%u len=%u ipv=%u proto=%u dp=%u\n",dpm_log[i].ms,dpm_log[i].ch,dpm_log[i].len,dpm_log[i].first>>4,dpm_log[i].proto,dpm_log[i].dp);
 for(k=1;k>=0;k--)if(dpm_clk[k]){clk_disable_unprepare(dpm_clk[k]);clk_put(dpm_clk[k]);dpm_clk[k]=NULL;}
 /* The coherent memory is leaked on purpose; only the device and the mappings go away. */
 if(dpm_ao)iounmap(dpm_ao);
 if(dpm_pd)iounmap(dpm_pd);
 if(dpm_infra)iounmap(dpm_infra);
 dpm_ao=dpm_pd=dpm_infra=NULL;
 if(dpm_pdev){platform_device_unregister(dpm_pdev);dpm_pdev=NULL;}
}
