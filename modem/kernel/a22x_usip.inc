/* SPDX-License-Identifier: GPL-2.0-only */ /* Speech parameters: a22x_sms/aud-param takes one block, puts it into the memory shared with the modem's speech engine,
 * reads it back and answers its place. The phone side then names the place in its message. The module neither knows nor
 * keeps any parameter. Nothing is mapped or written before the first block, and never for a modem that did not report
 * version 3.0 of the parameters. If the memory does not keep what was written (this SoC drops a write that its
 * protection forbids, without an abort: "slverr = <0>" in Samsung's device tree), it is not touched again. */
static DEFINE_MUTEX(usip_lock);
static void __iomem *usip_map;
static phys_addr_t usip_at;
static u32 usip_next,usip_index,usip_size;
static bool usip_refused;
static const u32 usip_words[][2]={{USIP_PRIVATE_AT,USIP_PRIVATE},{USIP_STORE_AT,USIP_STORE}};
static bool usip_ready(void)
{
 u32 i;
 for(i=0;i<USIP_GUARD_WORDS;i++)
  if(readl(usip_map+USIP_GUARD+4*i)!=USIP_GUARD_WORD||readl(usip_map+USIP_END+4*i)!=USIP_GUARD_WORD)return false;
 for(i=0;i<ARRAY_SIZE(usip_words);i++)if(readl(usip_map+usip_words[i][0])!=usip_words[i][1])return false;
 return true;
}
static int usip_open(void)
{
 u32 i;
 if(!usip_map){
  usip_at=a22x_mem.valid?usip_address(a22x_mem.cached_ap,a22x_mem.cached_md,a22x_mem.cached_size,a22x_mem.usip_md,a22x_mem.usip_size):0;
  if(!usip_at)return -ENODEV;
  if(region_intersects(usip_at,USIP_OURS,IORESOURCE_SYSTEM_RAM,IORES_DESC_NONE)!=REGION_DISJOINT)return -EBUSY;
  if(!request_mem_region(usip_at,USIP_OURS,"a22x-speech-parameters"))return -EBUSY;
  usip_map=ioremap_wc(usip_at,USIP_OURS);
  if(!usip_map){release_mem_region(usip_at,USIP_OURS);return -ENOMEM;}
 }
 if(usip_ready())return 0;
 for(i=0;i<USIP_GUARD_WORDS;i++){
  writel(USIP_GUARD_WORD,usip_map+USIP_GUARD+4*i);
  writel(USIP_GUARD_WORD,usip_map+USIP_END+4*i);
 }
 for(i=0;i<ARRAY_SIZE(usip_words);i++)writel(usip_words[i][1],usip_map+usip_words[i][0]);
 mb();
 usip_next=0;
 return usip_ready()?0:-EIO;
}
static ssize_t usip_write(struct file *f,const char __user *u,size_t n,loff_t *o)
{
 u8 *b,*back;u32 at,version;int ret;
 if(n!=USIP_BLOCK)return -EINVAL;
 if(!READ_ONCE(aud_on))return -EAGAIN;
 version=READ_ONCE(usip_version);
 if(!version)return -ENODATA;
 if(!usip_version_ok(version))return -EPROTONOSUPPORT;
 b=vmemdup_user(u,n);
 if(IS_ERR(b))return PTR_ERR(b);
 back=kvmalloc(n,GFP_KERNEL);
 if(!back){kvfree(b);return -ENOMEM;}
 mutex_lock(&usip_lock);
 usip_size=0;
 ret=usip_refused?-EACCES:usip_open();
 if(!ret){
  at=usip_place(usip_next);
  memcpy_toio(usip_map+USIP_STORE+at,b,n);mb();
  memcpy_fromio(back,usip_map+USIP_STORE+at,n);
  if(memcmp(back,b,n))ret=-EIO;
  else{usip_index=at;usip_size=(u32)n;usip_next=at+(u32)n;}
 }
 if(ret==-EIO){usip_refused=true;pr_warn("a22x_modem: the speech parameter memory did not keep a write, not used again\n");}
 mutex_unlock(&usip_lock);
 kvfree(back);kvfree(b);
 return ret?ret:(ssize_t)n;
}
static int usip_show(struct seq_file *m,void *v)
{
 mutex_lock(&usip_lock);
 seq_printf(m,"index=%u size=%u version=0x%04x refused=%u\n",usip_index,usip_size,READ_ONCE(usip_version),usip_refused);
 mutex_unlock(&usip_lock);
 return 0;
}
static int usip_file_open(struct inode *inode,struct file *f){return single_open(f,usip_show,NULL);}
static const struct file_operations usip_fops={.owner=THIS_MODULE,.open=usip_file_open,.read=seq_read,.llseek=seq_lseek,.release=single_release,.write=usip_write};
/* after the files are gone */
static void usip_close(void)
{
 if(!usip_map)return;
 iounmap(usip_map);usip_map=NULL;
 release_mem_region(usip_at,USIP_OURS);
}
