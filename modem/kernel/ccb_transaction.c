// SPDX-License-Identifier: GPL-2.0-only
#include "ccb_transaction.h"
#include "ccism_profile.h"
#include "t01b_profile.h"
#include "ccb_gear.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif
static u32 le32(const u8 *p)
{ return (u32)p[0] | (u32)p[1]<<8 | (u32)p[2]<<16 | (u32)p[3]<<24; }
int ccb_geometry_validate(const struct ccb_geometry *g)
{
 if (!g || !a22x_mem.valid || g->matches != 1 || !g->no_map || g->system_ram_overlap ||
     g->base != a22x_mem.nc_ap_base || g->size != a22x_mem.nc_total ||
     g->control != a22x_mem.ccb_ctrl_ap || g->map_size != a22x_mem.ccb_ctrl_size ||
     g->usable_end != (u64)a22x_mem.nc_ap_base + a22x_mem.nc_usable ||
     g->control < g->base || g->control > g->usable_end ||
     g->map_size > g->usable_end - g->control)
  return -EINVAL;
 return 0;
}
static int check_u32_payload(const u8 *p, u32 n, const u32 *want, size_t count)
{
 size_t j;
 if (n != count * 4) return -EPROTO;
 for (j = 0; j < count; j++)
  if (le32(p + j * 4) != want[j]) return -EPROTO;
 return 0;
}
int ccb_profile_validate(const void *hs1, size_t hs1_size,
                         const void *ap, size_t ap_size, size_t used)
{
 struct a22x_hs1 md;
 const u8 *p = ap;
 size_t off = 0, i;
 static const u32 zero4[] = {0, 0, 0, 0};
 const u32 payload1[] = {a22x_mem.exc_md, a22x_mem.exc_size};
 const u32 payload2[] = {a22x_mem.rings_md, a22x_mem.rings_used_size};
 const u32 payload14[] = {a22x_mem.ccism_md, a22x_mem.ccism_size};
 const u32 payload15[] = {a22x_mem.ccb_ctrl_md, a22x_mem.ccb_ctrl_size, a22x_mem.ccb_data_md, A22X_CCB_DATA_BYTES};
 const u32 payload16[] = {a22x_mem.dhl_raw_md, a22x_mem.dhl_raw_size};
 const u32 payload28[] = {a22x_mem.exp_rings_md, a22x_mem.exp_rings_size};
 const u32 payload30[] = {a22x_mem.consys_md, a22x_mem.consys_size};
 const u32 payload36[] = {a22x_mem.nvram_cache_md, a22x_mem.nvram_cache_size};
 static const unsigned int base_req[] = {0, 1, 2, 8, 15, 16, 27, 28, 36};
 static const u32 boot_t01b[] = {0, A22X_T01B_BOOT_WORD1, 0, 0};
 bool is_t03, is_t01b;
 unsigned int row;
 int ret;
 if (!a22x_mem.valid) return -ENODATA;
 if (!hs1 || !ap || ap_size != 2048 || (used != 608 && used != 616 && used != A22X_T01B_USED)) return -EINVAL;
 is_t01b = (used == A22X_T01B_USED);
 is_t03 = (used == 616) || is_t01b;
 ret = a22x_ccci_parse_hs1(hs1, hs1_size, &md);
 if (ret) return ret;
 /* Exact T01 (608) or T03 (616, +ID14 CCISM_SHARE_MEMORY) profile contract. */
 for (i = 0; i < sizeof(base_req) / sizeof(base_req[0]); i++) {
  unsigned int id = base_req[i];
  if (md.support[id] < 2 || md.support[id] > 4 || md.version[id]) return -EOPNOTSUPP;
 }
 if (md.support[30] != 3 || md.version[30]) return -EPROTO;
 if (is_t03 && (md.support[14] < 2 || md.support[14] > 4 || md.version[14]))
  return -EOPNOTSUPP;
 /* Runtime records: id/support+version/reserved[2]/LE32 length/payload. */
 for (i = 0; i < 64; i++) {
  u32 n;
  const u32 *want = NULL;
  size_t count = 0;
  bool active = true;
  if (off > used - 8 || p[off] != i || p[off + 2] || p[off + 3]) return -EPROTO;
  n = le32(p + off + 4);
  if (n > used - off - 8) return -EPROTO;
  switch (i) {
  case 0: want = is_t01b ? boot_t01b : zero4; count = 4; break;
  case 8: want = zero4; count = 4; break;
  case 1: want = payload1; count = 2; break;
  case 2: want = payload2; count = 2; break;
  case 14:
   if (is_t03) { want = payload14; count = 2; }
   else active = false;
   break;
  case 15: want = payload15; count = 4; break;
  case 16: want = payload16; count = 2; break;
  case 27: want = zero4; count = 0; break;
  case 28: want = payload28; count = 2; break;
  case 30: want = payload30; count = 2; break;
  case 36: want = payload36; count = 2; break;
  default:
   active = false;
   /* T01B: the exact static Android rows, each requested by this modem. */
   for (row = 0; is_t01b && row < A22X_T01B_ROWS; row++)
    if (a22x_t01b_rows[row].id == i) {
     if (md.support[i] < 2 || md.support[i] > 4 || md.version[i]) return -EOPNOTSUPP;
     want = a22x_t01b_rows[row].payload; count = a22x_t01b_rows[row].words; active = true;
    }
   break;
  }
  if (active) {
   if (p[off + 1] != 2 || check_u32_payload(p + off + 8, n, want, count))
    return -EPROTO;
  } else {
   u8 expected_wire;
   if (md.support[i] == 2) return -EOPNOTSUPP;
   expected_wire = md.support[i] >= 3 ? 1 :
                   (md.support[i] == 0 ? (u8)(md.version[i] << 4) : 0);
   if (p[off + 1] != expected_wire || n != 0) return -EPROTO;
  }
  off += 8 + n;
 }
 if (off != used) return -EPROTO;
 for (i = used; i < ap_size; i++) if (p[i]) return -EPROTO;
 return 0;
}
static int gate(struct ccb_transaction *t, const struct ccb_ops *o,
                enum ccb_phase phase, struct ccb_sample *s)
{
 u32 pending=0,busy=0;
 bool valid=false;
 int ret;
 struct ccb_guard *g=&t->guards[phase-CCB_INITIAL];
 t->phase=phase;
 g->attempted=true;
 g->ns=o->time(o->ctx);
 ret=o->guard_fn(o->ctx,phase,&pending,&busy,&valid);
 if (s) { s->pending=pending; s->busy=busy; s->registers_valid=valid; }
 if (!ret && phase<=CCB_PREPUBLICATION &&
     (!valid || pending!=0x8000 || busy)) ret=-EBUSY;
 g->pending=pending; g->busy=busy; g->registers_valid=valid; g->error=ret;
 return ret;
}
static int capture(struct ccb_transaction *t,const struct ccb_ops *o,
                   struct ccb_sample *s)
{
 size_t valid=0;
 int ret;
 s->attempted=true;
 s->ns=o->time(o->ctx);
 t->read_count++;
 ret=o->read(o->ctx,s->data,CCB_BYTES,&valid);
 if (valid>CCB_BYTES) {valid=0;ret=-EIO;}
 s->valid=valid;
 t->read_bytes+=valid;
 if (!ret && valid!=CCB_BYTES) ret=-EIO;
 s->error=ret;
 return ret;
}
int ccb_transaction_begin(struct ccb_transaction *t,const struct ccb_ops *o)
{
 int ret;
 size_t done=0;
 if (!t || !o || !o->guard_fn || !o->read || !o->write || !o->barrier_fn || !o->time)
  return -EINVAL;
 if (t->attempted || t->finalized) return -EALREADY;
 t->attempted=true;
 ret=a22x_ccb_control_image(t->image,sizeof(t->image));
 if (ret) goto out;
 ret=gate(t,o,CCB_INITIAL,NULL); if (ret) goto out;
 ret=capture(t,o,&t->before); if (ret) goto out;
 /* Inspect only the already retained full actual preimage, row then DL/UL. */
 {
  unsigned int row,half;
  for (row=0;row<20;row++) for (half=0;half<2;half++) {
   unsigned int offset=row*64+half*32;
   u32 value=le32(t->before.data+offset);
   if (value==0xaabbccddU || value==0xddbbccaaU) {
    t->rejection=CCB_PREEXISTING_MD_GUARD;
    t->match_row=row; t->match_half=half; t->match_offset=offset;
    t->match_value=value;
    ret=CCB_PREIMAGE_ERRNO;
    goto out;
   }
  }
 }
 ret=gate(t,o,CCB_PREWRITE,NULL); if (ret) goto out;
 t->write_started=true;
 t->write_count++;
 ret=o->write(o->ctx,t->image,CCB_BYTES,&done);
 if (done>CCB_BYTES) { done=0;ret=-EIO; }
 t->write_bytes=done;
 /* Even a failed/partial write must be ordered before any later capture. */
 o->barrier_fn(o->ctx);
 if (ret || done!=CCB_BYTES) { if (!ret) ret=-EIO; goto out; }
 ret=capture(t,o,&t->readback); if (ret) goto out;
 if (memcmp(t->readback.data,t->image,CCB_BYTES)) { ret=-EIO; goto out; }
 ret=gate(t,o,CCB_PREPUBLICATION,NULL);
out:
 t->error=ret;
 return ret;
}
void ccb_transaction_stop(struct ccb_transaction *t,const struct ccb_ops *o)
{
 unsigned int i;
 if (!t || t->finalized) return;
 t->phase_before_stop=t->phase;
 if (!t->before.valid && !t->before.error) t->before.error=t->error ? t->error:-ENODATA;
 if (!t->readback.valid && !t->readback.error) t->readback.error=t->error ? t->error:-ENODATA;
 if (!t->write_started) {
  t->after[0].error=-ENODATA;
  t->after[1].error=-ENODATA;
 }
 if (t->write_started) {
  for (i=0;i<2;i++) {
   struct ccb_sample *s=&t->after[i];
   int ret=gate(t,o,i ? CCB_POST_B:CCB_POST_A,s);
   if (ret) s->error=ret;
   else ret=capture(t,o,s);
   if (ret && !t->post_error) t->post_error=ret;
  }
 }
 t->phase=CCB_STOPPED;
 t->finalized=true;
}
int ccb_evidence_range(bool finalized,size_t valid,long long off,
                       size_t requested,size_t *available)
{
 if (!available || off<0 || valid>CCB_BYTES) return -EINVAL;
 if (!finalized) return -EAGAIN;
 *available=(unsigned long long)off>=valid ? 0 : valid-(size_t)off;
 if (*available>requested) *available=requested;
 return 0;
}
