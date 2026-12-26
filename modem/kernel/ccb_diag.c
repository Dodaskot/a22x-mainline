// SPDX-License-Identifier: GPL-2.0-only
#include "ccb_diag.h"
#include <linux/debugfs.h>
#include <linux/err.h>
#include <linux/ioport.h>
#include <linux/ktime.h>
#include <linux/module.h>
#include <linux/mm.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/slab.h>
#include <linux/smp.h>
#include <linux/string.h>

static const char * const names[] = {
 "ccb-diagnostic-status", "ccb-control-before", "ccb-control-image",
 "ccb-control-readback", "ccb-control-after-a", "ccb-control-after-b"
};
static int hw_guard(void *ctx,enum ccb_phase phase,u32 *pending,u32 *busy,bool *valid)
{
 struct a22x_ccb_diag *d=ctx;
 int ret;
 (void)phase;
 *valid=false;
 if (!d->owned || !d->node || !d->guard_device || !d->io) return -EPERM;
 ret=d->guard_device(d->node);
 if (ret) return ret;
 ret=d->io->fault(d->io->ctx);
 if (ret) return ret;
 *pending=d->io->read(d->io->ctx,A22X_CCIF,0x10);
 *busy=d->io->read(d->io->ctx,A22X_CCIF,4);
 /* Reading registers may itself set a fault in the existing API. */
 ret=d->io->fault(d->io->ctx);
 if (!ret) *valid=true;
 return ret;
}
static int hw_read(void *ctx,void *dst,size_t n,size_t *valid)
{
 struct a22x_ccb_diag *d=ctx;
 if (n!=CCB_BYTES || !d->map) return -EINVAL;
 memcpy_fromio(dst,d->map,n);
 *valid=n;
 return 0;
}
static int hw_write(void *ctx,const void *src,size_t n,size_t *valid)
{
 struct a22x_ccb_diag *d=ctx;
 if (n!=CCB_BYTES || !d->map) return -EINVAL;
 memcpy_toio(d->map,src,n);
 *valid=n;
 return 0;
}
static void hw_barrier(void *ctx) { (void)ctx; wmb(); }
static u64 hw_time(void *ctx) { (void)ctx; return ktime_get_ns(); }

/* Enumerate direct reserved-memory children, counting any region covering the
 * fixed control page. A duplicate/alias or malformed covering region fails. */
static int geometry(struct ccb_geometry *g)
{
 struct device_node *parent,*node;
 struct resource r;
 bool malformed=false;
 u64 ctrl_phys;
 if (!a22x_mem.valid) return -ENODATA;
 ctrl_phys=a22x_mem.ccb_ctrl_ap;
 memset(g,0,sizeof(*g));
 g->control=ctrl_phys;
 g->map_size=CCB_MAP_BYTES;
 g->usable_end=(u64)a22x_mem.nc_ap_base+a22x_mem.nc_usable;
 parent=of_find_node_by_path("/reserved-memory");
 if (!parent) return -ENODEV;
 for_each_child_of_node(parent,node) {
  unsigned int i;
  for (i=0; of_get_address(node,i,NULL,NULL); i++) {
   if (of_address_to_resource(node,i,&r)) {malformed=true;continue;}
   if (r.start<=ctrl_phys+CCB_MAP_BYTES-1 && r.end>=ctrl_phys) {
    g->matches++;
    g->base=r.start;
    g->size=resource_size(&r);
    g->no_map=of_property_read_bool(node,"no-map");
   }
  }
 }
 of_node_put(parent);
 /* REGION_MIXED also rejects partial System RAM overlap. */
 g->system_ram_overlap=region_intersects(a22x_mem.nc_ap_base,a22x_mem.nc_total,
                                        IORESOURCE_SYSTEM_RAM,IORES_DESC_NONE)
                        != REGION_DISJOINT;
 if (malformed) return -EINVAL;
 return ccb_geometry_validate(g);
}
static ssize_t evidence_read(struct file *file,char __user *buf,size_t count,loff_t *pos)
{
 struct ccb_evidence_file *e=file->private_data;
 struct a22x_ccb_diag *d=e->diag;
 const void *src;
 size_t n,available;
 int ret;
 if (!smp_load_acquire(&d->finalized)) return -EAGAIN;
 if (*pos<0) return -EINVAL;
 switch (e->index) {
 case 0: src=d->status; n=d->status_len; break;
 case 1: src=d->tx.before.data; n=d->tx.before.valid; break;
 case 2: src=d->tx.image; n=CCB_BYTES; break;
 case 3: src=d->tx.readback.data; n=d->tx.readback.valid; break;
 case 4: src=d->tx.after[0].data; n=d->tx.after[0].valid; break;
 case 5: src=d->tx.after[1].data; n=d->tx.after[1].valid; break;
 default: return -EINVAL;
 }
 if (e->index) {
  ret=ccb_evidence_range(true,n,*pos,count,&available);
  if (ret) return ret;
  count=available;
 }
 return simple_read_from_buffer(buf,count,pos,src,n);
}
static const struct file_operations evidence_fops = {
 .owner=THIS_MODULE, .open=simple_open, .read=evidence_read,
 .llseek=default_llseek,
};
static int create_files(struct a22x_ccb_diag *d,struct dentry *root)
{
 unsigned int i;
 if (IS_ERR_OR_NULL(root)) return -EINVAL;
 for (i=0;i<ARRAY_SIZE(names);i++) {
  d->evidence[i].diag=d;
  d->evidence[i].index=i;
  d->files[i]=debugfs_create_file(names[i],0400,root,&d->evidence[i],&evidence_fops);
  if (IS_ERR_OR_NULL(d->files[i])) return -ENOMEM;
 }
 d->files_ready=true;
 return 0;
}
int a22x_ccb_diag_begin(struct a22x_ccb_diag *d,struct device_node *node,
 struct dentry *root,const struct a22x_publish_io *io,
 int (*device_guard_fn)(struct device_node *),bool owned,const void *hs1,size_t hs1_size,
 const void *ap,size_t ap_size,size_t used)
{
 struct ccb_geometry g;
 u32 pending=0,busy=0;
 bool valid=false;
 int ret;
 if (!d) return -EINVAL;
 if (d->begun || d->finalized) return -EALREADY;
 d->begun=true;
 d->node=node; d->guard_device=device_guard_fn; d->io=io; d->owned=owned;
 d->ops=(struct ccb_ops){ d,hw_guard,hw_read,hw_write,hw_barrier,hw_time };
 /* Fixed CPU buffers are already allocated in module BSS. Files are prepared
  * even for rejected admission, providing CPU-only failure evidence. */
 ret=a22x_ccb_control_image(d->tx.image,CCB_BYTES);
 if (ret) goto out;
 ret=create_files(d,root); if (ret) goto out;
 if (!owned) {ret=-EPERM;goto out;}
 if (!node || !device_guard_fn || !io || !io->read || !io->fault) {ret=-EINVAL;goto out;}
 ret=ccb_profile_validate(hs1,hs1_size,ap,ap_size,used); if (ret) goto out;
 d->admission_guard.attempted=true;
 d->admission_guard.ns=hw_time(d);
 ret=hw_guard(d,CCB_INITIAL,&pending,&busy,&valid);
 if (!ret && (!valid || pending!=0x8000 || busy)) ret=-EBUSY;
 d->admission_guard.pending=pending; d->admission_guard.busy=busy;
 d->admission_guard.registers_valid=valid; d->admission_guard.error=ret;
 if (ret) goto out;
 ret=geometry(&g); if (ret) goto out;
 d->resource=request_mem_region(a22x_mem.ccb_ctrl_ap,CCB_MAP_BYTES,"a22x-ccb-control");
 if (!d->resource) {ret=-EBUSY;goto out;}
 d->resource_owned=true;
 d->map=ioremap_wc(a22x_mem.ccb_ctrl_ap,CCB_MAP_BYTES);
 if (!d->map) {ret=-ENOMEM;goto out;}
 d->mapped=true;
 ret=ccb_transaction_begin(&d->tx,&d->ops);
out:
 d->begin_error=ret;
 return ret;
}
/* Serialization v2: fixed keys, decimal integers, lower-case hex registers,
 * null for unavailable observations. 8192 bytes exceeds the conservative
 * 7000-byte bound (all integer widths, all fixed key/value literals). */
static const char *nullable_u32(char *b,size_t n,bool valid,u32 v)
{
 if (!valid) return "null";
 scnprintf(b,n,"0x%x",v); return b;
}
static size_t guard_status(char *buf,size_t cap,const char *name,const struct ccb_guard *g)
{
 char ns[24],err[16],pending[16],busy[16];
 if (g->attempted) {
  scnprintf(ns,sizeof(ns),"%llu",(unsigned long long)g->ns);
  scnprintf(err,sizeof(err),"%d",g->error);
 }
 return scnprintf(buf,cap,
  "%s_attempted=%u\n%s_time_ns=%s\n%s_error=%s\n%s_registers_valid=%u\n"
  "%s_pending=%s\n%s_busy=%s\n",
  name,g->attempted,name,g->attempted?ns:"null",name,g->attempted?err:"null",
  name,g->attempted && g->registers_valid,
  name,nullable_u32(pending,sizeof(pending),g->attempted && g->registers_valid,g->pending),
  name,nullable_u32(busy,sizeof(busy),g->attempted && g->registers_valid,g->busy));
}
static size_t sample_status(char *buf,size_t cap,const char *name,const struct ccb_sample *s)
{
 char ns[24],pending[16],busy[16];
 if (s->attempted) scnprintf(ns,sizeof(ns),"%llu",(unsigned long long)s->ns);
 return scnprintf(buf,cap,
  "%s_copy_attempted=%u\n%s_valid_length=%zu\n%s_time_ns=%s\n%s_error=%d\n%s_availability=%s\n"
  "%s_fresh_pending=%s\n%s_fresh_busy=%s\n%s_registers_valid=%u\n",
  name,s->attempted,name,s->valid,name,s->attempted?ns:"null",name,s->error,name,
  s->valid==CCB_BYTES ? "full" : s->valid ? "partial" : "unavailable",
  name,nullable_u32(pending,sizeof(pending),s->registers_valid,s->pending),
  name,nullable_u32(busy,sizeof(busy),s->registers_valid,s->busy),name,s->registers_valid);
}
static size_t format_status(struct a22x_ccb_diag *d)
{
 const struct ccb_sample *fresh=d->tx.after[1].registers_valid ? &d->tx.after[1] :
                               d->tx.after[0].registers_valid ? &d->tx.after[0] : NULL;
 const char *source=d->tx.after[1].registers_valid ? "after_b" :
                    d->tx.after[0].registers_valid ? "after_a" : "unavailable";
 size_t n=scnprintf(d->status,sizeof(d->status),
  "version=2\nphase=%u\nphase_before_stop=%u\nbegin_error=%d\ntransaction_error=%d\npost_capture_error=%d\n"
  "owned_at_stop=%u\nresource_owned=%u\nmapped=%u\nfiles_ready=%u\n"
  "write_started=%u\nwrite_attempts=%u\nwrite_bytes=%zu\nread_attempts=%u\nread_bytes=%zu\n"
  "recovery_only=%u\npublish_called=%u\nobserver_called=%u\nboundary_errno=%d\n"
  "publisher_started=%u\npublisher_verified=%u\npublisher_acked=%u\npublisher_triggered=%u\n"
  "legacy_saved_pending=0x%x\nlegacy_saved_busy=0x%x\n"
  "CCB_NOTIFICATION_PRESENT_AT_STOP=%s\nnotification_source=%s\n"
  "rejection_reason=%s\nimage_source=CPU-derived\nimage_valid_length=1280\n",
  d->tx.phase,d->tx.phase_before_stop,d->begin_error,d->tx.error,d->tx.post_error,d->owned,
  d->resource_owned,d->mapped,d->files_ready,d->tx.write_started,d->tx.write_count,
  d->tx.write_bytes,d->tx.read_count,d->tx.read_bytes,d->tx.write_started,
  d->publish_called,d->observer_called,d->boundary_errno,
  d->pub.started,d->pub.verified,d->pub.acked,d->pub.triggered,d->legacy_pending,d->legacy_busy,
  fresh ? (fresh->pending&0x80 ? "1":"0") : "null",source,
  d->tx.rejection==CCB_PREEXISTING_MD_GUARD ? "PREEXISTING_MD_GUARD":"none");
 if (d->publish_called) n+=scnprintf(d->status+n,sizeof(d->status)-n,"publisher_errno=%d\n",d->observer_called?0:d->boundary_errno);
 else n+=scnprintf(d->status+n,sizeof(d->status)-n,"publisher_errno=null\n");
 if (d->observer_called) n+=scnprintf(d->status+n,sizeof(d->status)-n,"observer_errno=%d\n",d->boundary_errno);
 else n+=scnprintf(d->status+n,sizeof(d->status)-n,"observer_errno=null\n");
 if (d->tx.rejection==CCB_PREEXISTING_MD_GUARD)
  n+=scnprintf(d->status+n,sizeof(d->status)-n,
   "preimage_match_row=%u\npreimage_match_half=%s\npreimage_match_offset=%u\npreimage_match_value=0x%x\n",
   d->tx.match_row,d->tx.match_half?"UL":"DL",d->tx.match_offset,d->tx.match_value);
 else n+=scnprintf(d->status+n,sizeof(d->status)-n,
  "preimage_match_row=null\npreimage_match_half=null\npreimage_match_offset=null\npreimage_match_value=null\n");
 n+=guard_status(d->status+n,sizeof(d->status)-n,"admission_guard",&d->admission_guard);
 n+=guard_status(d->status+n,sizeof(d->status)-n,"initial_guard",&d->tx.guards[0]);
 n+=guard_status(d->status+n,sizeof(d->status)-n,"prewrite_guard",&d->tx.guards[1]);
 n+=guard_status(d->status+n,sizeof(d->status)-n,"prepublication_guard",&d->tx.guards[2]);
 n+=guard_status(d->status+n,sizeof(d->status)-n,"after_a_guard",&d->tx.guards[3]);
 n+=guard_status(d->status+n,sizeof(d->status)-n,"after_b_guard",&d->tx.guards[4]);
 n+=sample_status(d->status+n,sizeof(d->status)-n,"before",&d->tx.before);
 n+=sample_status(d->status+n,sizeof(d->status)-n,"readback",&d->tx.readback);
 n+=sample_status(d->status+n,sizeof(d->status)-n,"after_a",&d->tx.after[0]);
 n+=sample_status(d->status+n,sizeof(d->status)-n,"after_b",&d->tx.after[1]);
 return n;
}
void a22x_ccb_diag_stopped(struct a22x_ccb_diag *d,const struct a22x_publish_io *io,
 bool owned,bool publish,bool observer,int boundary,u32 pending,u32 busy,
 const struct a22x_publish_result *pub)
{
 if (!d || d->finalized) return;
 d->owned=owned; d->io=io;
 d->publish_called=publish; d->observer_called=observer;
 d->boundary_errno=boundary;
 d->legacy_pending=pending; d->legacy_busy=busy;
 if (pub) d->pub=*pub;
 ccb_transaction_stop(&d->tx,&d->ops);
 d->status_len=format_status(d);
 /* Borrowed callbacks are cleared before CPU-only evidence is published. */
 d->node=NULL; d->io=NULL; d->guard_device=NULL;
 memset(&d->ops,0,sizeof(d->ops));
 smp_store_release(&d->finalized,true);
}
void a22x_ccb_diag_release(struct a22x_ccb_diag *d)
{
 if (!d) return;
 /* Parent debugfs removal is performed by exact H5/H6 before this call.
  * Never restore the preimage or change hardware protocol state. */
 if (d->map) {iounmap(d->map);d->map=NULL;}
 if (d->resource_owned) {
  release_mem_region(a22x_mem.ccb_ctrl_ap,CCB_MAP_BYTES);
  d->resource_owned=false;d->resource=NULL;
 }
 d->node=NULL; d->io=NULL; d->guard_device=NULL;
 memset(&d->ops,0,sizeof(d->ops));
}
