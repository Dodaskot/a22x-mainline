/* SPDX-License-Identifier: GPL-2.0-only */
/* General file service. With nv_general=1 every file request of the modem,
 * from the first one after the start to the last one before power-off, is
 * answered by nvfs.c from an image which user space (a22x-nv) reads from the
 * phone's own partitions. No recorded request, reply or file of a particular
 * phone takes part. The recorded path stays selectable for comparison only. */
#include "nvfs.h"
#include <linux/kernel_read_file.h>
#include <linux/vmalloc.h>
/* Where the file ring stands when the start is over, as the general file
 * service has moved it (set at the handshake, main_switch_ccb.c). */
static u32 a22x_hs2_fs_rx,a22x_hs2_fs_tx;
#include "q1_start.h"
/* Board requests answered, those with an unknown operation, the last operation. */
static u32 nv_rpc_sent,nv_rpc_unknown,nv_rpc_last;
/* Set when user space has left an image of the phone's files. */
static bool nv_general;
static char *nv_store="/run/a22x-nv/store.bin";module_param(nv_store,charp,0400);
static struct nvfs *nv_fs;static DEFINE_MUTEX(nv_lock);
static u32 nv_rx,nv_tx,nv_seq,nv_boot_requests,nv_hs2,nv_waits,nv_frames;
static u8 nv_reply[NVFS_FRAME],nv_out[RT_NV_BATCH],nv_check[RT_NV_BATCH];
static void *nv_alloc(size_t n){return vmalloc(n);}
static void nv_release(void *p){vfree(p);}
static struct debugfs_blob_wrapper nv_blob;
/* A snapshot of all files as they are now, for the layer of changes. Taken when the node is opened;
 * its size belongs to the open file, so two opens never share it. */
struct nv_snapshot { size_t n; u8 data[]; };
static int nv_image_open(struct inode *inode,struct file *f)
{
 size_t n;struct nv_snapshot *image;int ret;
 mutex_lock(&nv_lock);n=nvfs_image_size(nv_fs);image=vmalloc(struct_size(image,data,n));
 ret=image?nvfs_image(nv_fs,image->data,n):-NVFS_FULL;mutex_unlock(&nv_lock);
 if(ret){vfree(image);return -ENOMEM;}
 image->n=n;f->private_data=image;f->f_inode->i_size=n;return 0;
}
static ssize_t nv_image_read(struct file *f,char __user *to,size_t n,loff_t *at)
{const struct nv_snapshot *image=f->private_data;return simple_read_from_buffer(to,n,at,image->data,image->n);}
static int nv_image_release(struct inode *inode,struct file *f){vfree(f->private_data);return 0;}
static const struct file_operations nv_image_fops={.owner=THIS_MODULE,.open=nv_image_open,.read=nv_image_read,.release=nv_image_release,.llseek=default_llseek};
static int nv_status_show(struct seq_file *m,void *unused)
{
 if(!nv_fs){seq_puts(m,"general=0\n");return 0;}
 seq_printf(m,"general=1 files=%u bytes=%u requests=%u boot_requests=%u hs2=%u missing=%u created=%u deleted=%u writes=%u unanswered=%u last_op=0x%x reason=%u waits=%u frames=%u refused=%u last_refused_op=0x%x disk=%u\n",
  nv_fs->file_count,nv_fs->bytes,nv_fs->requests,nv_boot_requests,nv_hs2,nv_fs->missing,nv_fs->created,nv_fs->deleted,nv_fs->writes,nv_fs->unsupported,nv_fs->last_op,nv_fs->last_reason,nv_waits,nv_frames,nv_fs->refused,nv_fs->last_refused_op,nv_fs->blocks);
 seq_printf(m,"board_requests=%u unknown=%u last=0x%x ring_rx=%u ring_tx=%u next_sequence=%u\n",nv_rpc_sent,nv_rpc_unknown,nv_rpc_last,a22x_hs2_q1_rx,a22x_hs2_q1_tx,a22x_q1_sequence);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(nv_status);
/* The store goes with the module, and with a start which fails. Called only
 * after the debugfs nodes which read it are removed. */
static void nv_free(void)
{
 if(nv_fs){nvfs_destroy(nv_fs);vfree(nv_fs);nv_fs=NULL;}
 nv_general=false;
}
/* Read the image once, before the modem is started. */
static int nv_load(struct dentry *dir)
{
 void *image=NULL;size_t size=0;ssize_t got;int ret;
 if(!nv_store||nv_fs)return -EINVAL;
 got=kernel_read_file_from_path(nv_store,0,&image,NVFS_TOTAL_MAX,&size,READING_UNKNOWN);
 /* No image: the recorded path, as before. */
 if(got==-ENOENT){pr_info("a22x_nv: no store image, recorded file path\n");return 0;}
 if(got<0)return (int)got;
 nv_fs=vzalloc(sizeof(*nv_fs));
 ret=nv_fs?nvfs_init(nv_fs,nv_alloc,nv_release):-NVFS_FULL;
 if(!ret)ret=nvfs_load(nv_fs,image,(size_t)got);
 vfree(image);
 if(ret){pr_err("a22x_nv: store image refused (%d)\n",ret);nv_free();return -EINVAL;}
 debugfs_create_file("nv-image",0400,dir,NULL,&nv_image_fops);
 debugfs_create_file("nv-status",0400,dir,NULL,&nv_status_fops);
 nv_general=true;
 /* nothing is assumed about the board-request ring before it is used */
 a22x_hs2_q1_rx=0;a22x_hs2_q1_tx=0;a22x_q1_sequence=0;
 pr_info("a22x_nv: %u files from the phone's partitions\n",nv_fs->file_count);
 return 0;
}
/* One frame from the file ring at `rx`, which ends at `rx_after`.
 * 0: answered, or consumed as one part of a longer request. 1: the modem has
 * not yet taken the previous reply, ask again. Negative: nothing was sent. */
static int nv_fs_step(const u8 *q,size_t n,u32 rx,u32 rx_after)
{
 void __iomem *ring=rings_map+A22X_FS_RING_OFFSET;
 size_t rn=0,offset=20;u32 tx=nv_tx,flag,at=0,frames=0,first,busy,refused;int rc;
 if(!nv_fs||n<24||rx!=nv_rx||readl(ring+8)!=rx||readl(ring+24)!=tx||rx_after>=A22X_RING_RX(A22X_FS_RING)||(rx_after&7))return -EPROTO;
 if(readl(ring+20)!=tx){nv_waits++;return 1;}
 flag=get_unaligned_le32(q+8)&0x80000000U;
 mutex_lock(&nv_lock);refused=nv_fs->refused;rc=nvfs_request(nv_fs,q,n,flag|(nv_seq<<16)|15,nv_reply,sizeof(nv_reply),&rn);refused=nv_fs->refused-refused;mutex_unlock(&nv_lock);
 /* A request which cannot be served got an error reply; a frame which is no file request at all is
  * taken off the ring unanswered. Both are counted in nv-status, and the service goes on. */
 if(refused)pr_warn_ratelimited("a22x_nv: request %u op 0x%x answered with an error (reason %u)\n",nv_fs->requests,get_unaligned_le32(q+16),nv_fs->last_reason);
 if(rc<0)pr_err_ratelimited("a22x_nv: request %u op 0x%x not answered (%d)\n",nv_fs->requests,get_unaligned_le32(q+16),rc);
 if(rc>0){
  /* A reply longer than one frame repeats its header in every frame. */
  while(offset<rn){
   u32 z=(u32)(rn-offset),extent;u8 *f=nv_out+at;
   if(z>3456)z=3456;extent=(z+20+23)&~7U;
   if(at+extent>sizeof(nv_out)||frames>=8)return -EOVERFLOW;
   memset(f,0,extent);put_unaligned_le32(0xaabbaabb,f);put_unaligned_le32(z+20,f+4);
   memcpy(f+8,nv_reply,20);put_unaligned_le32(offset+z<rn?0x80000000U:0,f+8);put_unaligned_le32(z+20,f+12);
   put_unaligned_le32(flag|(((nv_seq+frames)&0x7fff)<<16)|15,f+16);
   memcpy(f+28,nv_reply+offset,z);put_unaligned_le32(0xccddeeff,f+extent-8);put_unaligned_le32(0xccddeeff,f+extent-4);
   at+=extent;offset+=z;frames++;
  }
  /* Never over what the modem has not read yet. */
  if(at>=A22X_RING_TX(A22X_FS_RING))return -EOVERFLOW;
  first=A22X_RING_TX(A22X_FS_RING)-tx;if(first>at)first=at;
  memcpy_toio(ring+A22X_RING_TX_AT(A22X_FS_RING)+tx,nv_out,first);if(first<at)memcpy_toio(ring+A22X_RING_TX_AT(A22X_FS_RING),nv_out+first,at-first);
  hw_barrier(NULL);
  memcpy_fromio(nv_check,ring+A22X_RING_TX_AT(A22X_FS_RING)+tx,first);if(first<at)memcpy_fromio(nv_check+first,ring+A22X_RING_TX_AT(A22X_FS_RING),at-first);
  if(memcmp(nv_out,nv_check,at))return -EIO;
 }
 rc=fault_check(NULL);if(rc)return rc;
 writel(16,ccif_map+0x14);hw_barrier(NULL);
 writel(rx_after,ring+8);hw_barrier(NULL);
 if(readl(ring+8)!=rx_after)return -EIO;
 nv_rx=rx_after;
 if(frames){
  u32 next=(tx+at)%A22X_RING_TX(A22X_FS_RING);
  writel(next,ring+24);hw_barrier(NULL);if(readl(ring+24)!=next)return -EIO;
  busy=readl(ccif_map+4);
  if(!(busy&16)){writel(16,ccif_map+4);writel(4,ccif_map+0xc);}
  nv_tx=next;nv_seq+=frames;if(nv_seq>0x7e00)nv_seq=1;nv_frames+=frames;
 }
 return 0;
}
/* The start of the modem is over when it says so on queue 0. */
/* Board requests (queue 1) before the end of the modem's start. Each is
 * parsed by its operation and its arguments and answered from the device
 * tree of the phone the module runs on; nothing is recorded, no request
 * has a fixed place in the order, and the answers carry a running sequence
 * number. An operation which is not known gets the single word -1, as in
 * the MediaTek drivers, instead of ending the start.
 *
 * The argument walk, the reply shape and the device tree query follow
 * mtk_ccci_rpc.c of the Titan 2 CCCI driver (GPL-2.0-only,
 * Copyright (C) 2019 MediaTek Inc., Copyright (C) 2026 serlk). */
#include "q1_start.h"
#define NV_RPC_GPIO 0x4002
#define NV_RPC_EINT 0x4005
#define NV_RPC_DTSI 0x400e
#define NV_RPC_DTSI_NAME 64
#define NV_RPC_ARGS 6
#define NV_RPC_REPLY 128
struct nv_rpc_arg { u32 len; const u8 *data; };
static u8 nv_rpc_reply[NV_RPC_REPLY],nv_rpc_frame[NV_RPC_REPLY+32],nv_rpc_back[NV_RPC_REPLY+32];
static void nv_rpc_put(u8 *r,u32 *at,const void *data,u32 len)
{
 put_unaligned_le32(len,r+*at);memcpy(r+*at+4,data,len);*at+=4+((len+3)&~3U);
}
static void nv_rpc_word(u8 *r,u32 *at,u32 value)
{
 __le32 v=cpu_to_le32(value);nv_rpc_put(r,at,&v,4);
}
/* the name in an argument ends at its first NUL, as the vendor compares it */
static bool nv_rpc_name(const struct nv_rpc_arg *a,const char *name)
{
 size_t size=strlen(name)+1;
 return a->len>=size&&!memcmp(a->data,name,size);
}
/* Returns the length of the answer in nv_rpc_reply, or a negative error
 * for a request which is not a well-formed board request at all. */
static int nv_rpc_build(const u8 *q,size_t n,u32 seq)
{
 struct nv_rpc_arg arg[NV_RPC_ARGS];u8 *r=nv_rpc_reply;u32 op,argc,i,at=24,pos=24;
 if(n<24||n>4096||get_unaligned_le32(q+4)!=n)return -EPROTO;
 op=get_unaligned_le32(q+16);argc=get_unaligned_le32(q+20);
 if(argc>NV_RPC_ARGS)return -EPROTO;
 for(i=0;i<argc;i++){
  u32 len;
  if(pos+4>n)return -EPROTO;
  len=get_unaligned_le32(q+pos);
  if(len>n-pos-4)return -EPROTO;
  arg[i].len=len;arg[i].data=q+pos+4;pos+=4+((len+3)&~3U);
  if(pos>((n+3)&~3U))return -EPROTO;
 }
 memset(r,0,sizeof(nv_rpc_reply));
 put_unaligned_le32(get_unaligned_le32(q)&~0x80000000U,r);
 /* answer channel 33, running sequence, checked by the modem before HS2 */
 put_unaligned_le32(0x80000021U|((seq&0x7fff)<<16),r+8);
 put_unaligned_le32(get_unaligned_le32(q+12),r+12);
 put_unaligned_le32(0xffff0000U|op,r+16);put_unaligned_le32(2,r+20);
 nv_rpc_last=op;
 switch(op){
 case NV_RPC_GPIO:{
  u32 pin=(u32)-5;
  if(argc!=2||!arg[0].len||arg[0].len>64){pin=(u32)-2;}
  else for(i=0;i<A22X_MD_GPIO_COUNT;i++)
   if(nv_rpc_name(&arg[0],a22x_md_gpios[i].name)){pin=a22x_md_gpios[i].pin;break;}
  nv_rpc_word(r,&at,pin);nv_rpc_word(r,&at,pin);break;}
 case NV_RPC_EINT:{
  u32 type,ret0=(u32)-11,value=(u32)-11;
  if(argc!=3||arg[2].len<4){ret0=value=(u32)-2;}
  else{
   type=get_unaligned_le32(arg[2].data);
   if(type>=A22X_EINT_TYPES)ret0=value=(u32)-12;
   else if(nv_rpc_name(&arg[0],a22x_eint_names[0])){ret0=0;value=a22x_sim1_values[type];}
  }
  nv_rpc_word(r,&at,ret0);nv_rpc_word(r,&at,value);break;}
 case NV_RPC_DTSI:{
  u8 out[4+NV_RPC_DTSI_NAME];char name[NV_RPC_DTSI_NAME+1];struct device_node *np;u32 val;
  if(argc!=1||arg[0].len<2+NV_RPC_DTSI_NAME){nv_rpc_word(r,&at,(u32)-2);nv_rpc_word(r,&at,(u32)-2);break;}
  memcpy(name,arg[0].data+2,NV_RPC_DTSI_NAME);name[NV_RPC_DTSI_NAME]=0;
  /* a missing node or property is answered with bytes 0x0f */
  memset(out,0x0f,sizeof(out));
  np=of_find_compatible_node(NULL,NULL,"mediatek,md_attr_node");
  if(np&&arg[0].data[0]==1&&!of_property_read_u32(np,name,&val))put_unaligned_le32(val,out);
  of_node_put(np);
  nv_rpc_word(r,&at,0);nv_rpc_put(r,&at,out,sizeof(out));break;}
 default:
  nv_rpc_unknown++;put_unaligned_le32(1,r+20);nv_rpc_word(r,&at,(u32)-1);
  pr_info("a22x_nv: board request %#x is not known, answered -1\n",op);
 }
 put_unaligned_le32(at,r+4);
 return at;
}
/* 1: the modem has not yet taken the previous answer, ask again later. */
static int nv_rpc(const u8 *ring_copy,size_t ring_size,u32 rx,u32 tx,const u8 *q,size_t n,u32 rx_after)
{
 struct a22x_tx_plan plan;void __iomem *ring=rings_map+A22X_RING_OFF(A22X_RPC_RING_NO);u32 busy;int ret,len;
 if(readl(ring+20)!=readl(ring+24))return 1;
 len=nv_rpc_build(q,n,nv_rpc_sent);if(len<0)return len;
 ret=a22x_ring_tx_stage(ring_copy,ring_size,rx,tx,nv_rpc_reply,len,nv_rpc_frame,sizeof(nv_rpc_frame),&plan);
 if(ret)return ret;
 if(plan.frame_size>sizeof(nv_rpc_frame)||plan.second_size||readl(ring+20)!=plan.write_offset||readl(ring+24)!=plan.write_offset)return -EPROTO;
 memcpy_toio(ring+plan.tx_data_offset+plan.write_offset,nv_rpc_frame,plan.frame_size);hw_barrier(NULL);
 memcpy_fromio(nv_rpc_back,ring+plan.tx_data_offset+plan.write_offset,plan.frame_size);
 if(memcmp(nv_rpc_back,nv_rpc_frame,plan.frame_size))return -EIO;
 ret=fault_check(NULL);if(ret)return ret;
 writel(2,ccif_map+0x14);hw_barrier(NULL);
 writel(rx_after,ring+8);hw_barrier(NULL);if(readl(ring+8)!=rx_after)return -EIO;
 writel(plan.next_write,ring+24);hw_barrier(NULL);if(readl(ring+24)!=plan.next_write)return -EIO;
 busy=readl(ccif_map+4);
 if(!(busy&2)){writel(2,ccif_map+4);writel(1,ccif_map+0xc);}
 nv_rpc_sent++;
 /* where the ring will stand, and the next number, once this is taken */
 a22x_hs2_q1_rx=rx_after;a22x_hs2_q1_tx=plan.next_write;a22x_q1_sequence=nv_rpc_sent;
 return 0;
}
