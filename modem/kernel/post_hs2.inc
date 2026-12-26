/* SPDX-License-Identifier: GPL-2.0-only */ /* Separate opt-in post-HS2 receive experiment. Original startup evidence is retained. */
#include "post_hs2.h"
#include "q0_ctl.h"
#include <linux/mutex.h>
#include <linux/uaccess.h>
static DEFINE_MUTEX(post_lock);
static struct a22x_hs2_ack_result post_ack;
static int post_result;
static u32 post_started,post_finished,post_pending_before,post_pending_after,post_busy_after;
static u64 post_elapsed;
static u32 q0_hs2_next_rx=32;
static u8 post_hs2_scratch[Q0_MAX_PACKET];
static u8 post_packets[16][4096];
static u32 post_size[16],post_read[16],post_write[16],post_next[16];
static struct a22x_packet_info post_info[16];
static struct debugfs_blob_wrapper post_blob={.data=post_packets,.size=sizeof(post_packets)};
static u32 post_s0_read(void *unused,u32 area,u32 off)
{ (void)unused;return readl((area==S0_RING?rings_map:ccif_map)+off); }
static void post_s0_write(void *unused,u32 area,u32 off,u32 value)
{ (void)unused;writel(value,(area==S0_RING?rings_map:ccif_map)+off); }
static void post_s0_copy_in(void *unused,u32 off,void *out,size_t n)
{ (void)unused;memcpy_fromio(out,rings_map+off,n); }
static void post_s0_copy_out(void *unused,u32 off,const void *in,size_t n)
{ (void)unused;memcpy_toio(rings_map+off,in,n); }
static u64 post_s0_clock(void *unused){(void)unused;return ktime_get_ns();}
static const struct s0_io post_q0_io={NULL,post_s0_read,post_s0_write,post_s0_copy_in,post_s0_copy_out,hw_barrier,fault_check,post_s0_clock};
static int post_scan(void)
{
 u32 off=0;unsigned i;int ret=fault_check(NULL);
 if(ret)return ret;
 post_pending_after=readl(ccif_map+0x10);post_busy_after=readl(ccif_map+4);
 if(post_pending_after&~0x17fU)return -EPROTO;
 for(i=0;i<16;i++){
  u32 rx=normal_sizes[i].rx,tx=normal_sizes[i].tx,n=A22X_RING_SPAN(rx,tx);
  u32 rd=readl(rings_map+off+8),wr=readl(rings_map+off+12);
  struct a22x_rx_result decoded;
  if(readl(rings_map+off+16)!=rx||readl(rings_map+off+28)!=tx)return -EPROTO;
  if(rd!=expected_reads[i])return -EPROTO;
  if(!rx){if(rd||wr)return -EPROTO;}
  else if(rd>=rx||wr>=rx||((rd|wr)&7))return -EPROTO;
  if(rx&&rd!=wr&&!post_size[i]){
   rmb();memcpy_fromio(snapshot,rings_map+off,n);put_unaligned_le32(wr,snapshot+12);
   ret=a22x_ring_rx_peek(snapshot,n,rx,tx,post_packets[i],sizeof(post_packets[i]),&decoded);
   if(ret&&ret!=-EAGAIN)return ret;
   if(!ret){
    post_size[i]=decoded.packet_size;post_read[i]=rd;post_write[i]=wr;post_next[i]=decoded.next_read;
    ret=a22x_classify_packet(post_packets[i],post_size[i],&post_info[i]);if(ret)return ret;
    if(post_info[i].kind==A22X_PACKET_EXCEPTION)return -EIO;
   }
  }
  off+=n;
 }
 return off==A22X_RING_USED?0:-EPROTO;
}
static int post_status_show(struct seq_file *m,void *unused)
{
 unsigned i;
 seq_printf(m,"started=%u finished=%u result=%d attempted=%u acked=%u rx_written=%u verified=%u elapsed_ns=%llu pending_before=0x%x pending_after=0x%x busy_after=0x%x\n",post_started,post_finished,post_result,post_ack.attempted,post_ack.acked,post_ack.rx_written,post_ack.verified,post_elapsed,post_pending_before,post_pending_after,post_busy_after);
 for(i=0;i<16;i++)seq_printf(m,"queue=%u size=%u read=%u write=%u next=%u channel=%u message=0x%x reserved=0x%x sequence=%u assert=%u kind=%u\n",i,post_size[i],post_read[i],post_write[i],post_next[i],post_info[i].channel,post_info[i].message,post_info[i].reserved,post_info[i].sequence,post_info[i].assert_sequence,post_info[i].kind);
 return 0;
}
static int post_open(struct inode *inode,struct file *file){return single_open(file,post_status_show,inode->i_private);}
/* Caller owns post_lock. Passive mode preserves the existing five-second probe;
 * immediate mode retains one scan and never waits for packet arrival. */
static int post_execute_locked(bool passive_scan)
{
 u64 start;int ret;
 if(post_started){ret=-EALREADY;goto out;}
 if(result||strcmp(stage,"hs2")||!cycle_owned||!nv_hs2){ret=-EPROTO;goto out;}
 post_started=1;start=ktime_get_ns();post_pending_before=readl(ccif_map+0x10);
 ret=a22x_q0_consume_hs2(&post_q0_io,0x17fU,post_hs2_scratch,sizeof(post_hs2_scratch),&post_ack,&q0_hs2_next_rx);
 if(!ret)expected_reads[0]=q0_hs2_next_rx;
 if(passive_scan){
 while(!ret&&ktime_get_ns()-start<5000000000ULL){ret=post_scan();if(!ret)usleep_range(4000,6000);}
 }else if(!ret){ret=post_scan();}
 post_elapsed=ktime_get_ns()-start;post_result=ret;post_finished=1;
 capture_debug(1);capture_debug(2);
 out:return ret;
}
static ssize_t post_control_write(struct file *file,const char __user *input,size_t size,loff_t *off)
{
 char command[2];int ret;
 if(svc_timing_enabled())return -EBUSY;
 if(size!=2||copy_from_user(command,input,2)||command[0]!='1'||command[1]!='\n')return -EINVAL;
 if(!mutex_trylock(&post_lock))return -EBUSY;
 ret=post_execute_locked(true);
 mutex_unlock(&post_lock);return ret?ret:size;
}
static const struct file_operations post_fops={.owner=THIS_MODULE,.open=post_open,.read=seq_read,.llseek=seq_lseek,.release=single_release,.write=post_control_write};
