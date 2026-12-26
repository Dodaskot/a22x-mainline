/* SPDX-License-Identifier: GPL-2.0-only */
/* General file service. With nv_general=1 every file request of the modem,
 * from the first one after the start to the last one before power-off, is
 * answered by nvfs.c from an image which user space (a22x-nv) reads from the
 * phone's own partitions. No recorded request, reply or file of a particular
 * phone takes part. The recorded path stays selectable for comparison only. */
#include "nvfs.h"
#include <linux/kernel_read_file.h>
#include <linux/vmalloc.h>
/* Where the file ring stands when the start is over. The recorded start
 * ended at these two values; the general file service sets its own. */
static u32 a22x_hs2_fs_rx=4880,a22x_hs2_fs_tx=16896;
/* Set when user space has left an image of the phone's files. */
static bool nv_general;
static char *nv_store="/run/a22x-nv/store.bin";module_param(nv_store,charp,0400);
static struct nvfs *nv_fs;static DEFINE_MUTEX(nv_lock);
static u32 nv_rx,nv_tx,nv_seq,nv_boot_requests,nv_hs2,nv_waits,nv_frames;
static u8 nv_reply[NVFS_FRAME],nv_out[RT_NV_BATCH],nv_check[RT_NV_BATCH];
static void *nv_alloc(size_t n){return vmalloc(n);}
static void nv_release(void *p){vfree(p);}
static struct debugfs_blob_wrapper nv_blob;
/* A snapshot of all files as they are now, for the layer of changes. Taken when the node is opened. */
static int nv_image_open(struct inode *inode,struct file *f)
{
 size_t n;u8 *image;int ret;
 mutex_lock(&nv_lock);n=nvfs_image_size(nv_fs);image=vmalloc(n);
 ret=image?nvfs_image(nv_fs,image,n):-NVFS_FULL;mutex_unlock(&nv_lock);
 if(ret){vfree(image);return -ENOMEM;}
 f->private_data=image;f->f_inode->i_size=n;inode->i_private=(void*)n;return 0;
}
static ssize_t nv_image_read(struct file *f,char __user *to,size_t n,loff_t *at)
{return simple_read_from_buffer(to,n,at,f->private_data,(size_t)file_inode(f)->i_private);}
static int nv_image_release(struct inode *inode,struct file *f){vfree(f->private_data);return 0;}
static const struct file_operations nv_image_fops={.owner=THIS_MODULE,.open=nv_image_open,.read=nv_image_read,.release=nv_image_release,.llseek=default_llseek};
static int nv_status_show(struct seq_file *m,void *unused)
{
 if(!nv_fs){seq_puts(m,"general=0\n");return 0;}
 seq_printf(m,"general=1 files=%u bytes=%u requests=%u boot_requests=%u hs2=%u missing=%u created=%u deleted=%u writes=%u unanswered=%u last_op=0x%x reason=%u waits=%u frames=%u\n",
  nv_fs->file_count,nv_fs->bytes,nv_fs->requests,nv_boot_requests,nv_hs2,nv_fs->missing,nv_fs->created,nv_fs->deleted,nv_fs->writes,nv_fs->unsupported,nv_fs->last_op,nv_fs->last_reason,nv_waits,nv_frames);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(nv_status);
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
 if(ret){pr_err("a22x_nv: store image refused (%d)\n",ret);return -EINVAL;}
 debugfs_create_file("nv-image",0400,dir,NULL,&nv_image_fops);
 debugfs_create_file("nv-status",0400,dir,NULL,&nv_status_fops);
 nv_general=true;
 pr_info("a22x_nv: %u files from the phone's partitions\n",nv_fs->file_count);
 return 0;
}
/* One frame from the file ring at `rx`, which ends at `rx_after`.
 * 0: answered, or consumed as one part of a longer request. 1: the modem has
 * not yet taken the previous reply, ask again. Negative: nothing was sent. */
static int nv_fs_step(const u8 *q,size_t n,u32 rx,u32 rx_after)
{
 void __iomem *ring=rings_map+A22X_FS_RING_OFFSET;
 size_t rn=0,offset=20;u32 tx=nv_tx,flag,at=0,frames=0,first,busy;int rc;
 if(!nv_fs||n<24||rx!=nv_rx||readl(ring+8)!=rx||readl(ring+24)!=tx||rx_after>=0x5000||(rx_after&7))return -EPROTO;
 if(readl(ring+20)!=tx){nv_waits++;return 1;}
 flag=get_unaligned_le32(q+8)&0x80000000U;
 mutex_lock(&nv_lock);rc=nvfs_request(nv_fs,q,n,flag|(nv_seq<<16)|15,nv_reply,sizeof(nv_reply),&rn);mutex_unlock(&nv_lock);
 if(rc<0){pr_err("a22x_nv: request %u op 0x%x not answered (%d)\n",nv_fs->requests,get_unaligned_le32(q+16),rc);return -EOPNOTSUPP;}
 if(rc){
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
  if(at>=0x5000)return -EOVERFLOW;
  first=0x5000-tx;if(first>at)first=at;
  memcpy_toio(ring+0x5020+tx,nv_out,first);if(first<at)memcpy_toio(ring+0x5020,nv_out+first,at-first);
  hw_barrier(NULL);
  memcpy_fromio(nv_check,ring+0x5020+tx,first);if(first<at)memcpy_fromio(nv_check+first,ring+0x5020,at-first);
  if(memcmp(nv_out,nv_check,at))return -EIO;
 }
 rc=fault_check(NULL);if(rc)return rc;
 writel(16,ccif_map+0x14);hw_barrier(NULL);
 writel(rx_after,ring+8);hw_barrier(NULL);
 if(readl(ring+8)!=rx_after)return -EIO;
 nv_rx=rx_after;
 if(frames){
  u32 next=(tx+at)%0x5000;
  writel(next,ring+24);hw_barrier(NULL);if(readl(ring+24)!=next)return -EIO;
  busy=readl(ccif_map+4);
  if(!(busy&16)){writel(16,ccif_map+4);writel(4,ccif_map+0xc);}
  nv_tx=next;nv_seq+=frames;if(nv_seq>0x7e00)nv_seq=1;nv_frames+=frames;
 }
 return 0;
}
/* The start of the modem is over when it says so on queue 0. How many file
 * requests it needed before that depends on its files, not on any recording. */
static int nv_is_hs2(const u8 *p,unsigned len)
{
 unsigned i;if(!p||len!=16)return 0;
 for(i=0;i<16;i++)if(p[i]!=(i<4?255:0))return 0;
 return 1;
}
/* The one board request which the modem sends between its file requests.
 * It asks nothing about files; its answer is the same on every A226B. */
static const u8 nv_rpc28_request[96]={
#include "rpc28_request.inc"
};
static const u8 nv_rpc28_reply[104]={
#include "rpc28_reply.inc"
};
static u8 nv_rpc28_frame[128],nv_rpc28_back[128];
static int nv_rpc28(const u8 *ring_copy,size_t ring_size,u32 rx,u32 tx,const u8 *q,size_t n,u32 rx_after,u32 *phase)
{
 struct a22x_tx_plan plan;void __iomem *ring=rings_map+0x34028;u32 busy;int ret;
 if(n!=sizeof(nv_rpc28_request)||memcmp(q,nv_rpc28_request,94)||*phase)return -EOPNOTSUPP;
 ret=a22x_ring_tx_stage(ring_copy,ring_size,rx,tx,nv_rpc28_reply,sizeof(nv_rpc28_reply),nv_rpc28_frame,sizeof(nv_rpc28_frame),&plan);
 if(ret)return ret;
 if(plan.frame_size>sizeof(nv_rpc28_frame)||plan.second_size||readl(ring+20)!=plan.write_offset||readl(ring+24)!=plan.write_offset)return -EPROTO;
 *phase=1;
 memcpy_toio(ring+plan.tx_data_offset+plan.write_offset,nv_rpc28_frame,plan.frame_size);hw_barrier(NULL);
 memcpy_fromio(nv_rpc28_back,ring+plan.tx_data_offset+plan.write_offset,plan.frame_size);
 if(memcmp(nv_rpc28_back,nv_rpc28_frame,plan.frame_size))return -EIO;
 ret=fault_check(NULL);if(ret)return ret;
 writel(2,ccif_map+0x14);hw_barrier(NULL);
 writel(rx_after,ring+8);hw_barrier(NULL);if(readl(ring+8)!=rx_after)return -EIO;
 writel(plan.next_write,ring+24);hw_barrier(NULL);if(readl(ring+24)!=plan.next_write)return -EIO;
 busy=readl(ccif_map+4);
 if(!(busy&2)){writel(2,ccif_map+4);writel(1,ccif_map+0xc);}
 *phase=2;return 0;
}
