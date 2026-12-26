/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * What the bootloader leaves for the modem driver: a table of named "tags"
 * in a reserved memory block, located by the property "ccci,modem_info_v2".
 * Among them are the tables of the memory shared with the modem. Reading
 * them from the phone replaces addresses and sizes written into the code.
 *
 * Only reads: the tag area is copied once and unmapped, nothing is written.
 * A failure here stops nothing; the copy is then simply absent.
 *
 * After mtk_ccci_lk.c of the Titan 2 CCCI driver:
 * Copyright (C) 2015 MediaTek Inc.
 * Copyright (C) 2026 serlk
 */
#include "lk_layout.h"
#include "ccb_gear.h"
#define LK_TAGS_MAX 0x10000U
#define LK_NAME 64
struct lk_tag { char name[LK_NAME]; __le32 data_offset,data_size,next; };
struct lk_smem { __le64 ap_phys,ap_virt; __le32 id,ap_offset,size,align,flags,md_offset; };
static u8 *lk_tags;
static u32 lk_size,lk_count,lk_version;
static int lk_error;

static const void *lk_find(const char *name,u32 *size)
{
 u32 off=0,i;
 for(i=0;lk_tags&&i<lk_count;i++){
  const struct lk_tag *t=(const void *)(lk_tags+off);
  if(!strcmp(t->name,name)){*size=le32_to_cpu(t->data_size);return lk_tags+le32_to_cpu(t->data_offset);}
  off=le32_to_cpu(t->next);
 }
 return NULL;
}
/* find a /reserved-memory node by compatible or name substring */
static int lk_resv_mem(const char *compat,const char *substr,struct resource *r)
{
 struct device_node *parent=of_find_node_by_path("/reserved-memory"),*node;int ret=-ENODEV;
 if(!parent)return -ENODEV;
 for_each_child_of_node(parent,node){
  if(of_device_is_compatible(node,compat)||strstr(node->name,substr)){
   ret=of_address_to_resource(node,0,r);of_node_put(node);break;
  }
 }
 of_node_put(parent);return ret;
}
/* the reserved block which holds the tags: by compatible, or by its name */
static int lk_block(struct resource *r)
{
 return lk_resv_mem("mediatek,ccci_tag_mem","ccci_tag_mem",r);
}
static int lk_walk(u32 count)
{
 u32 off=0,i;
 for(i=0;i<count;i++){
  const struct lk_tag *t;u32 data,size,next,end;
  if(off>lk_size-sizeof(*t))return -EINVAL;
  t=(const void *)(lk_tags+off);
  if(!memchr(t->name,0,sizeof(t->name)))return -EINVAL;
  data=le32_to_cpu(t->data_offset);size=le32_to_cpu(t->data_size);
  if(check_add_overflow(data,size,&end)||end>lk_size)return -EINVAL;
  next=le32_to_cpu(t->next);
  if(i+1<count&&next<=off)return -EINVAL;
  off=next;
 }
 return 0;
}
static int lk_read_tags(void)
{
 static const char * const nodes[]={"mddriver","chosen"};
 struct device_node *node;struct resource block;const __le32 *p=NULL;
 u64 base,end;u32 used,count;int len=0,ret;unsigned int i;void *map;
 for(i=0;i<ARRAY_SIZE(nodes)&&!p;i++){
  node=of_find_node_by_name(NULL,nodes[i]);if(!node)continue;
  p=of_get_property(node,"ccci,modem_info_v2",&len);of_node_put(node);
  if(p&&len<32)p=NULL;
 }
 if(!p)return -ENODEV;
 /* u64 base, u32 size, u32 error, u32 version, u32 count, u32 loaded, u32 load error */
 base=get_unaligned_le64(p);used=get_unaligned_le32(p+2);
 lk_version=get_unaligned_le32(p+4);count=get_unaligned_le32(p+5);
 if(!base||get_unaligned_le32(p+3)||!(get_unaligned_le32(p+6)&1)||get_unaligned_le32(p+7))return -ENOENT;
 if(lk_version<2)return -EPROTONOSUPPORT;
 ret=lk_block(&block);if(ret)return ret;
 /* never map anything the bootloader did not reserve for exactly this */
 if(used<sizeof(struct lk_tag)||used>LK_TAGS_MAX||check_add_overflow(base,(u64)used,&end)||
    base<block.start||end-1>block.end)return -ERANGE;
 lk_size=min_t(u64,LK_TAGS_MAX,block.end-base+1);
 map=memremap(base,lk_size,MEMREMAP_WC);if(!map)return -ENOMEM;
 lk_tags=kmalloc(lk_size,GFP_KERNEL);
 if(lk_tags)memcpy(lk_tags,map,lk_size);
 memunmap(map);
 if(!lk_tags)return -ENOMEM;
 ret=lk_walk(count);
 if(ret){kfree(lk_tags);lk_tags=NULL;return ret;}
 lk_count=count;return 0;
}
static void lk_table(struct seq_file *s,const char *name,const char *num_name)
{
 const struct lk_smem *t;const __le32 *n;u32 size,count,i;
 n=lk_find(num_name,&size);if(!n||size<4)return;
 count=le32_to_cpu(*n);t=lk_find(name,&size);
 if(!t||size/sizeof(*t)<count)return;
 for(i=0;i<count;i++)
  seq_printf(s,"%s id=%u ap=%#llx offset=%#x size=%#x align=%#x flags=%#x md=%#x\n",name,
   le32_to_cpu(t[i].id),le64_to_cpu(t[i].ap_phys),le32_to_cpu(t[i].ap_offset),le32_to_cpu(t[i].size),
   le32_to_cpu(t[i].align),le32_to_cpu(t[i].flags),0x40000000U+le32_to_cpu(t[i].md_offset));
}
/* What the tags of this bootloader scheme say about the memory, next to
 * the values built into the module. */
struct lk_value { const char *name; u32 phone,builtin; bool known; };
static struct lk_value lk_values[]={
 {"shared memory, address",0,0x8e000000},{"shared memory, size",0,0x1b0000},
 {"first fixed region, modem address",0,0x400ad000},
 {"wifi proxy, modem address",0,0x4009d000},{"wifi proxy, size",0,0x10000},
 {"cached bank, address",0,0x8a000000},{"cached bank, size",0,0x2960000},
 {"cached bank, modem address",0,0x48000000},
 {"consys, modem address",0,0x48000000},{"consys, size",0,0x180000},
 {"file cache, modem address",0,0x48180000},{"file cache, size",0,0x700000},
 {"ccb data, modem address",0,0x48900000},{"ccb data, size",0,0x2000000},
 {"usip, modem address",0,0x4a900000},{"usip, size",0,0x60000},
 {"modem image, address",0,0xe0000000},
};
static u32 lk_same,lk_differ,lk_image_size;
/* Checks of the tags which failed (n100): then the layout is not used.
 * 0x1 the regions at the start of the shared memory overflow, 0x2 the cached
 * bank's modem address overflows, 0x4 the cached bank lies above 4 GiB or its
 * end overflows, 0x8 an area of the cached bank overflows or lies outside it,
 * 0x10 the shared memory is not where the reserved-memory node is, 0x20 the
 * shared memory ends above 4 GiB, 0x40 the tag ccb_gear_id is missing or names
 * a gear other than the one whose CCB rows the module has (ccb_gear.h). */
static u32 lk_bad;
/* the gear named by the tag ccb_gear_id; U32_MAX: no such tag (n102) */
static u32 lk_ccb_gear;
static void lk_set(unsigned int i,u32 value){lk_values[i].phone=value;lk_values[i].known=true;}
/* nc_base, nc_total: start and size of the reserved-memory node of the shared memory (0: not found). */
static void lk_layout_with_nc(u64 nc_base,u32 nc_total)
{
 const u8 *d,*n;u32 size,count,i,cache_md=0,first_off=0;bool have_first=false;u64 nc_tag=0,cached_tag=0;
 memset(&a22x_mem,0,sizeof(a22x_mem));
 lk_same=0;lk_differ=0;lk_image_size=0;lk_bad=0;lk_ccb_gear=U32_MAX;
 for(i=0;i<ARRAY_SIZE(lk_values);i++){lk_values[i].phone=0;lk_values[i].known=false;}
 d=lk_find("smem_layout",&size);
 if(d&&size>=16){nc_tag=get_unaligned_le64(d);lk_set(0,(u32)nc_tag);lk_set(1,get_unaligned_le32(d+12));}
 /* extra regions at the start of the shared memory: {AP offset, modem offset, size, user} */
 d=lk_find("nc_smem_info_ext",&size);n=lk_find("nc_smem_info_ext_num",&count);
 if(d&&n&&count>=4){
  u32 total=0,md;bool wrap=false;count=get_unaligned_le32(n);
  for(i=0;i<count&&(i+1)*16<=size;i++){
   if(check_add_overflow(total,get_unaligned_le32(d+i*16+8),&total))wrap=true;
   if(get_unaligned_le32(d+i*16+12)==31){
    if(check_add_overflow(0x40000000U,get_unaligned_le32(d+i*16+4),&md))wrap=true;
    lk_set(3,md);lk_set(4,get_unaligned_le32(d+i*16+8));
   }
  }
  if(check_add_overflow(0x40000000U,total,&md))wrap=true;
  if(wrap)lk_bad|=0x1;
  else{lk_set(2,md);first_off=total;have_first=true;}
 }
 d=lk_find("md1_smem_cahce_offset",&size);
 if(d&&size>=4&&check_add_overflow(0x40000000U,get_unaligned_le32(d),&cache_md)){lk_bad|=0x2;cache_md=0;}
 d=lk_find("md1_bank4_cache_info",&size);
 if(d&&size>=16){
  u32 end;cached_tag=get_unaligned_le64(d);
  if(cached_tag>U32_MAX||check_add_overflow((u32)cached_tag,get_unaligned_le32(d+12),&end))lk_bad|=0x4;
  lk_set(5,(u32)cached_tag);lk_set(6,get_unaligned_le32(d+12));if(cache_md)lk_set(7,cache_md);
 }
 /* the cached bank: {u64 address, offset, size, user, 0}; every area lies inside the bank */
 d=lk_find("md1_bank4_cache_layout",&size);
 for(i=0;d&&cache_md&&(i+1)*24<=size;i++){
  u32 at,len=get_unaligned_le32(d+i*24+12),at_index,end;
  switch(get_unaligned_le32(d+i*24+16)){
  case 22:at_index=8;break;case 32:at_index=10;break;case 1:at_index=12;break;case 24:at_index=14;break;
  default:continue;
  }
  if(check_add_overflow(cache_md,get_unaligned_le32(d+i*24+8),&at)||check_add_overflow(at,len,&end)||
     !lk_values[6].known||end-cache_md>lk_values[6].phone){lk_bad|=0x8;continue;}
  lk_set(at_index,at);lk_set(at_index+1,len);
 }
 d=lk_find("hdr_tbl_inf",&size);
 if(d&&size>=8&&!get_unaligned_le32(d+4))lk_set(16,get_unaligned_le32(d));
 d=lk_find("md1img",&size);
 if(d&&size>=4)lk_image_size=get_unaligned_le32(d);
 /* W12 item 7: the CCB rows (capability 15, the control image) are those of one gear */
 d=lk_find("ccb_gear_id",&size);
 if(d&&size>=4)lk_ccb_gear=get_unaligned_le32(d);
 if(lk_ccb_gear!=A22X_CCB_GEAR)lk_bad|=0x40;
 for(i=0;i<ARRAY_SIZE(lk_values);i++){
  if(!lk_values[i].known)continue;
  if(lk_values[i].phone==lk_values[i].builtin)lk_same++;else lk_differ++;
 }
 /* the shared memory is the reserved-memory node, and lies below 4 GiB */
 if(nc_tag!=nc_base||nc_tag>U32_MAX)lk_bad|=0x10;
 if(nc_base+nc_total>(u64)U32_MAX+1)lk_bad|=0x20;
 for(i=0;i<ARRAY_SIZE(lk_values);i++)if(!lk_values[i].known)return;
 if(!have_first||!lk_image_size||lk_bad)return;
 {
  u32 nc_ap=lk_values[0].phone,nc_usable=lk_values[1].phone,nc_md=0x40000000U;
  u32 exc_off=first_off,runtime_off,ccism_off,ccb_ctrl_off,netd_off,usb_off,audio_off,rings_off,exp_off,big_off,ipca_off;
  if(!nc_ap||!nc_usable||nc_total<=nc_usable||((nc_ap|nc_md|nc_usable|nc_total)&0xffffU))return;
  if(first_off>nc_usable||nc_usable-first_off<0xfba80U)return;
  if(lk_values[13].phone<=0x200000U||lk_values[12].phone<lk_values[7].phone||!lk_values[6].phone)return;
  runtime_off=exc_off+0xe800U;
  ccism_off=exc_off+0x10000U;
  ccb_ctrl_off=ccism_off+0x8000U;
  netd_off=ccb_ctrl_off+0x1000U;
  usb_off=netd_off+0x2000U;
  audio_off=usb_off+0x1000U;
  rings_off=audio_off+0xd000U;
  exp_off=rings_off+A22X_RING_MAP;
  big_off=exp_off+A22X_XRING_MAP;
  ipca_off=big_off+0x200U;
  a22x_mem.nc_ap_base=nc_ap;
  a22x_mem.nc_md_base=nc_md;
  a22x_mem.nc_usable=nc_usable;
  a22x_mem.nc_total=nc_total;
  a22x_mem.nc_secure_ap=nc_ap+nc_usable;
  a22x_mem.nc_secure_md=nc_md+nc_usable;
  a22x_mem.nc_secure_size=nc_total-nc_usable;
  a22x_mem.wifi_proxy_md=lk_values[3].phone;
  a22x_mem.wifi_proxy_size=lk_values[4].phone;
  a22x_mem.first_off=first_off;
  a22x_mem.exc_md=nc_md+exc_off;a22x_mem.exc_ap=nc_ap+exc_off;a22x_mem.exc_size=0x10000U;
  a22x_mem.debug_mdss_md=a22x_mem.exc_md+0x800U;
  a22x_mem.runtime_md=nc_md+runtime_off;a22x_mem.runtime_ap=nc_ap+runtime_off;
  a22x_mem.ccism_md=nc_md+ccism_off;a22x_mem.ccism_ap=nc_ap+ccism_off;a22x_mem.ccism_size=0x8000U;
  a22x_mem.ccb_ctrl_md=nc_md+ccb_ctrl_off;a22x_mem.ccb_ctrl_ap=nc_ap+ccb_ctrl_off;a22x_mem.ccb_ctrl_size=0x1000U;
  a22x_mem.netd_md=nc_md+netd_off;a22x_mem.netd_size=0x2000U;
  a22x_mem.usb_md=nc_md+usb_off;a22x_mem.usb_size=0x1000U;
  a22x_mem.audio_md=nc_md+audio_off;a22x_mem.audio_size=0xd000U;
  a22x_mem.rings_md=nc_md+rings_off;a22x_mem.rings_ap=nc_ap+rings_off;
  a22x_mem.rings_map_size=A22X_RING_MAP;a22x_mem.rings_used_size=A22X_RING_USED;
  a22x_mem.exp_rings_md=nc_md+exp_off;a22x_mem.exp_rings_ap=nc_ap+exp_off;a22x_mem.exp_rings_size=A22X_XRING_MAP;
  a22x_mem.bigdata_md=nc_md+big_off;a22x_mem.bigdata_size=0x200U;
  a22x_mem.ipca_bigdata_md=nc_md+ipca_off;a22x_mem.ipca_bigdata_size=0x80U;
  a22x_mem.cached_ap=lk_values[5].phone;
  a22x_mem.cached_size=lk_values[6].phone;
  a22x_mem.cached_md=lk_values[7].phone;
  a22x_mem.consys_md=lk_values[8].phone;a22x_mem.consys_size=lk_values[9].phone;
  a22x_mem.nvram_cache_md=lk_values[10].phone;a22x_mem.nvram_cache_size=lk_values[11].phone;
  a22x_mem.ccb_data_md=lk_values[12].phone;a22x_mem.ccb_data_size=lk_values[13].phone;
  a22x_mem.ccb_data_ap=a22x_mem.cached_ap+(a22x_mem.ccb_data_md-a22x_mem.cached_md);
  a22x_mem.dhl_raw_md=a22x_mem.ccb_data_md+0x200000U;a22x_mem.dhl_raw_size=a22x_mem.ccb_data_size-0x200000U;
  a22x_mem.usip_md=lk_values[14].phone;a22x_mem.usip_size=lk_values[15].phone;
  a22x_mem.md_img_base=lk_values[16].phone;a22x_mem.md_img_size=lk_image_size;
  a22x_mem.valid=true;
 }
 /* Populate the static T01B table from the bootloader tags and derived layout. */
 for(i=0;i<A22X_T01B_ROWS;i++){
  switch(a22x_t01b_rows[i].id){
  case 13:a22x_t01b_rows[i].payload[0]=a22x_mem.md_img_base;a22x_t01b_rows[i].payload[1]=a22x_mem.md_img_size;break;
  case 17:a22x_t01b_rows[i].payload[0]=a22x_mem.netd_md;a22x_t01b_rows[i].payload[1]=a22x_mem.netd_size;break;
  case 18:a22x_t01b_rows[i].payload[0]=a22x_mem.usb_md;a22x_t01b_rows[i].payload[1]=a22x_mem.usb_size;break;
  case 26:a22x_t01b_rows[i].payload[0]=a22x_mem.audio_md;a22x_t01b_rows[i].payload[1]=a22x_mem.audio_size;break;
  case 31:a22x_t01b_rows[i].payload[0]=a22x_mem.usip_md;a22x_t01b_rows[i].payload[1]=a22x_mem.usip_size;break;
  case 35:a22x_t01b_rows[i].payload[0]=a22x_mem.wifi_proxy_md;a22x_t01b_rows[i].payload[1]=a22x_mem.wifi_proxy_size;break;
  case 37:a22x_t01b_rows[i].payload[0]=a22x_mem.exc_md;a22x_t01b_rows[i].payload[1]=0;break;
  case 46:a22x_t01b_rows[i].payload[0]=a22x_mem.bigdata_md;a22x_t01b_rows[i].payload[1]=a22x_mem.bigdata_size;break;
  case 47:a22x_t01b_rows[i].payload[0]=a22x_mem.ipca_bigdata_md;a22x_t01b_rows[i].payload[1]=a22x_mem.ipca_bigdata_size;break;
  default:break;
  }
 }
}
static void lk_layout(void)
{
 u64 nc_base=0;u32 nc_total=0;
#ifdef __KERNEL__
 struct resource nc_res;
 if(!lk_resv_mem("mediatek,ap_md_nc_smem","ap_md_nc_smem",&nc_res)&&resource_size(&nc_res)<=U32_MAX){
  nc_base=nc_res.start;nc_total=(u32)resource_size(&nc_res);
 }
#else
 nc_base=0x8e000000U;nc_total=0x1c0000U;
#endif
 lk_layout_with_nc(nc_base,nc_total);
}
/* Names, sizes and the shared memory tables. No tag data is printed beyond
 * those tables: other tags may hold values of this one phone. */
static int lk_show(struct seq_file *s,void *unused)
{
 u32 off=0,i;
 seq_printf(s,"result=%d version=%u tags=%u bytes=%#x\n",lk_error,lk_version,lk_count,lk_size);
 for(i=0;lk_tags&&i<lk_count;i++){
  const struct lk_tag *t=(const void *)(lk_tags+off);
  seq_printf(s,"tag %s size=%u\n",t->name,le32_to_cpu(t->data_size));
  off=le32_to_cpu(t->next);
 }
 /* The layout tags of the older bootloader scheme: addresses and sizes
  * of the modem image and of the shared memory, as hex. The image check
  * tag is left out. */
 {static const char * const layout[]={"smem_layout","nc_smem_info_ext","nc_smem_info_ext_num",
   "md1_bank4_cache_info","md1_bank4_cache_layout","md1_smem_cahce_offset","ccb_info","ccb_gear_id",
   "hdr_tbl_inf","hdr_count","md_mpu_inf","md_mpu_num","md1img","retrieve0","retrieve1","retrieve2",
   "retrieve3","retrieve_num","free_in_kernel"};
  for(i=0;i<ARRAY_SIZE(layout);i++){
   u32 size,at;const u8 *d=lk_find(layout[i],&size);
   if(!d)continue;
   for(at=0;at<size&&at<512;at+=32)
    seq_printf(s,"data %s +%u %*phN\n",layout[i],at,(int)min(size-at,32U),d+at);
  }
 }
 seq_printf(s,"layout same=%u differ=%u image_size=%#x failed_checks=%#x\n",lk_same,lk_differ,lk_image_size,lk_bad);
 if(lk_ccb_gear==U32_MAX)seq_printf(s,"ccb gear: no tag, the module has gear %u\n",A22X_CCB_GEAR);
 else seq_printf(s,"ccb gear %u, the module has gear %u\n",lk_ccb_gear,A22X_CCB_GEAR);
 for(i=0;i<ARRAY_SIZE(lk_values);i++)
  if(lk_values[i].known)seq_printf(s,"layout %s: phone=%#x built-in=%#x%s\n",lk_values[i].name,lk_values[i].phone,lk_values[i].builtin,lk_values[i].phone==lk_values[i].builtin?"":" DIFFERS");
  else seq_printf(s,"layout %s: not told by the bootloader, built-in=%#x\n",lk_values[i].name,lk_values[i].builtin);
 lk_table(s,"nc_smem_layout","nc_smem_layout_num");
 lk_table(s,"c_smem_layout","c_smem_layout_num");
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(lk);
static void lk_init(void)
{
 lk_error=lk_read_tags();
 if(lk_error)pr_err("a22x_lk: no bootloader tags (%d): the built-in layout stays and the modem image is not described\n",lk_error);
 else{
  lk_layout();
  pr_info("a22x_lk: %u bootloader tags, format %u; memory layout: %u values as built in, %u differ\n",lk_count,lk_version,lk_same,lk_differ);
  if(lk_bad)pr_err("a22x_lk: the tags fail checks %#x, their layout is not used\n",lk_bad);
  if(lk_bad&0x40)pr_err("a22x_lk: the bootloader names CCB gear %d; the module has the transfer table of gear %u only\n",lk_ccb_gear==U32_MAX?-1:(int)lk_ccb_gear,A22X_CCB_GEAR);
 }
}
static void lk_debugfs(struct dentry *dir)
{
 debugfs_create_file("lk-tags",0400,dir,NULL,&lk_fops);
}
static void __maybe_unused lk_free(void){kfree(lk_tags);lk_tags=NULL;}
