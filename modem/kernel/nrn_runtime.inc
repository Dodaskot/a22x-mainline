/* SPDX-License-Identifier: GPL-2.0-only */
/* One opt-in normal DHL LOOP_BACK48 in READY. No sleep in the adapter.
 * Row2 descriptors and bounded public RAW reads use retained owner mappings.
 * NC secure/trailer checks are not cache-remap readback proof. */
#include "nr_core.h"
#include "nr_wire.h"
#include "nrn_format.h"
#include "ccb_access.h"
#ifndef NRN_NR_HOST_TEST
#include <linux/random.h>
#endif

static bool nrn_peer_enable;
static bool nrn_ready_bound;
static u64 nrn_next_poll;
module_param(nrn_peer_enable, bool, 0400);
#define NRN_RUN_NS 500000000ULL
#define NRN_CLEANUP_NS 100000000ULL
#define NRN_CCB_MASK 0x80U
#define NRN_EE_INIT 0x10000U
static int (*nrn_access)(u32, u32, u32, u32, void *, size_t);
static struct device_node *nrn_node;
static void __iomem *nrn_secure;
static struct a22x_ccb_cap nrn_cap;
static struct nr nrn_core;
static unsigned char nrn_wire[NRN_BYTES], nrn_runtime[2048];
static struct debugfs_blob_wrapper nrn_blob = {
 .data = nrn_wire, .size = sizeof(nrn_wire)
};
static struct {
 bool prepare_attempted, prepared, attempted, passive_valid, admitted, complete, irq_seen;
 bool cap_acquired, cap_released, random_attempted;
 u32 phase, guards, boundary_attempts, boundary_completed;
 u32 initial_irq, last_irq, last_pending, last_busy;
 u32 saved_count, saved_stop, saved_pending, saved_rx, saved_tx;
 int saved_error, error, prepare_error, cleanup_error, environment_error, abort_error;
 int first_guard_error, attach_return, send_return, detach_return;
 u64 prepare_start, start, end, deadline, cleanup_start, cleanup_deadline;
 u64 guard_total_ns, runtime_copy_total_ns, raw_copy_total_ns;
 u32 runtime_copy_bytes, raw_copy_completed_bytes;
 u64 event_start, event_last, event_end, instance, first_guard_time, last_guard_time;
 struct {
  u32 attempted, intent, completed, valid;
  u32 busy_before, pending_before, busy_middle, pending_middle;
  u32 busy_after, pending_after;
  int error;
  u64 begin, end, busy_time, trigger_time;
 } notify;
 struct { u32 attempted; int result; u64 begin, end; } poll[NR_MAX_POLLS];
} nrn;

static int nrn_error(int error, bool environment)
{
 if (error && !nrn.error) nrn.error = error;
 if (error && environment && !nrn.environment_error) nrn.environment_error = error;
 return error;
}

static int nrn_ready_error(void)
{ return nrn.environment_error ?: nrn.abort_error; }

static void nrn_encode(void)
{
 const struct nr_receipt *r = &nrn_core.receipt;
 const u32 core[NRN_CORE_WORDS] = {
  r->attach_attempted, r->send_attempted, r->polls, r->detach_attempted,
  r->effects_attempted, r->effects_completed, r->io_calls, r->guards, r->barriers,
  (u32)r->error, (u32)r->io_error, (u32)r->guard_error, (u32)r->notify_error,
  (u32)r->cleanup_error, r->failed_callback, r->published, r->reply_validated,
  r->reply_collected, r->cleanup_done, r->protocol_quiescent,
  r->dl_tail_restored, r->ul_tail_restored, r->ul_page, r->dl_page,
  r->observed_ul_read_steps, r->observed_ul_free_steps,
  r->observed_dl_alloc_steps, r->observed_dl_write_steps,
  (u32)nrn.attach_return, (u32)nrn.send_return, (u32)nrn.detach_return
 };
 unsigned int i;
#define D32(off, v) nrn_put32(nrn_wire + (off), (u32)(v))
#define D64(off, v) nrn_put64(nrn_wire + (off), (u64)(v))
 memset(nrn_wire, 0, sizeof(nrn_wire)); memcpy(nrn_wire, NRN_MAGIC, 8);
 D32(NRN_VERSION_OFF, NRN_VERSION); D32(NRN_SIZE, NRN_BYTES); D32(NRN_ENABLED, 1);
 D32(NRN_PREPARED, nrn.prepared); D32(NRN_ATTEMPTED, nrn.attempted);
 D32(NRN_ADMITTED, nrn.admitted); D32(NRN_PHASE, nrn.phase);
 D32(NRN_ERROR, nrn.error); D32(NRN_PREPARE_ERROR, nrn.prepare_error);
 D32(NRN_CLEANUP_ERROR, nrn.cleanup_error); D32(NRN_ENVIRONMENT_ERROR, nrn.environment_error);
 D64(NRN_PREPARE_START, nrn.prepare_start); D64(NRN_START, nrn.start);
 D64(NRN_END, nrn.end); D64(NRN_DEADLINE, nrn.deadline);
 D64(NRN_CLEANUP_START, nrn.cleanup_start); D64(NRN_CLEANUP_DEADLINE, nrn.cleanup_deadline);
 D64(NRN_EVENT_START, nrn.event_start); D64(NRN_EVENT_LAST_SUCCESS, nrn.event_last);
 D64(NRN_EVENT_FAULT_END, nrn.event_end); D64(NRN_INSTANCE, nrn.instance);
 D32(NRN_READY_ERROR, nrn.saved_error); D32(NRN_READY_STOP, nrn.saved_stop);
 D32(NRN_READY_COUNT, nrn.saved_count); D32(NRN_READY_PENDING, nrn.saved_pending);
 D32(NRN_READY_RX, nrn.saved_rx); D32(NRN_READY_TX, nrn.saved_tx);
 D32(NRN_FS_COUNT, fs_count); D32(NRN_FS_PHASE, nv_hs2 ? 2U : 0U);
 D32(NRN_POST_ACK, post_ack.verified); D32(NRN_RANDOM_ATTEMPTED, nrn.random_attempted);
 D32(NRN_TOKEN, nrn_core.token); memcpy(nrn_wire + NRN_NONCE, nrn_core.nonce, 16);
 D32(NRN_ENCODING, r->encoding); D32(NRN_RAW_READ_ATTEMPTS, r->raw_reads);
 D32(NRN_RAW_BYTES_ATTEMPTED, r->raw_bytes); D32(NRN_DESCRIPTOR_VALID, r->descriptor_valid);
 memcpy(nrn_wire + NRN_DESCRIPTOR, r->observed_descriptor, 204);
 D64(NRN_RAW_PHYS, a22x_mem.ccb_data_ap + 0x200000ULL); D32(NRN_RAW_BYTES, NR_RAW_BYTES);
 D64(NRN_RAW_COPY_TOTAL_NS, nrn.raw_copy_total_ns);
 D32(NRN_RAW_COPY_COMPLETED_BYTES, nrn.raw_copy_completed_bytes);
 memcpy(nrn_wire + NRN_REPLY_HEADER, nrn_core.receipt.observed_header, 8);
 memcpy(nrn_wire + NRN_REPLY, nrn_core.receipt.observed_reply, 68);
 D32(NRN_READY_BOUND, nrn_ready_bound);
 D32(NRN_ABORT_ERROR, nrn.abort_error);
 D64(NRN_GUARD_TOTAL_NS, nrn.guard_total_ns);
 D64(NRN_RUNTIME_COPY_TOTAL_NS, nrn.runtime_copy_total_ns);
 D32(NRN_RUNTIME_COPY_BYTES, nrn.runtime_copy_bytes);
 D32(NRN_CORE_STATE, nrn_core.state);
 for (i = 0; i < NRN_CORE_WORDS; ++i) D32(NRN_CORE + 4 * i, core[i]);
 D32(NRN_NOTIFY + NRN_N_INTENT, nrn.notify.intent);
 D32(NRN_NOTIFY + NRN_N_COMPLETED, nrn.notify.completed);
 D32(NRN_NOTIFY + NRN_N_ERROR, nrn.notify.error);
 D32(NRN_NOTIFY + NRN_N_ATTEMPTED, nrn.notify.attempted);
 D64(NRN_NOTIFY + NRN_N_BEGIN, nrn.notify.begin); D64(NRN_NOTIFY + NRN_N_END, nrn.notify.end);
 D32(NRN_NOTIFY + NRN_N_BUSY_BEFORE, nrn.notify.busy_before);
 D32(NRN_NOTIFY + NRN_N_PENDING_BEFORE, nrn.notify.pending_before);
 D32(NRN_NOTIFY + NRN_N_BUSY_MIDDLE, nrn.notify.busy_middle);
 D32(NRN_NOTIFY + NRN_N_PENDING_MIDDLE, nrn.notify.pending_middle);
 D32(NRN_NOTIFY + NRN_N_BUSY_AFTER, nrn.notify.busy_after);
 D32(NRN_NOTIFY + NRN_N_PENDING_AFTER, nrn.notify.pending_after);
 D32(NRN_NOTIFY + NRN_N_VALID, nrn.notify.valid);
 D64(NRN_NOTIFY + NRN_N_BUSY_WRITE_TIME, nrn.notify.busy_time);
 D64(NRN_NOTIFY + NRN_N_TRIGGER_WRITE_TIME, nrn.notify.trigger_time);
 D32(NRN_NOTIFY + NRN_N_CHANNEL, 7); D32(NRN_NOTIFY + NRN_N_MASK, NRN_CCB_MASK);
 for (i = 0; i < NR_MAX_POLLS; ++i) {
  u32 off = NRN_POLLS + i * NRN_POLL_STRIDE;
  D32(off + NRN_P_ATTEMPTED, nrn.poll[i].attempted);
  D32(off + NRN_P_RETURN, nrn.poll[i].result);
  D64(off + NRN_P_BEGIN, nrn.poll[i].begin); D64(off + NRN_P_END, nrn.poll[i].end);
 }
 D32(NRN_GUARD_CALLS, nrn.guards); D32(NRN_FIRST_GUARD_ERROR, nrn.first_guard_error);
 D64(NRN_FIRST_GUARD_TIME, nrn.first_guard_time); D64(NRN_LAST_GUARD_TIME, nrn.last_guard_time);
 D32(NRN_INITIAL_IRQ, nrn.initial_irq); D32(NRN_LAST_IRQ, nrn.last_irq);
 D32(NRN_LAST_PENDING, nrn.last_pending); D32(NRN_LAST_BUSY, nrn.last_busy);
 D32(NRN_BOUNDARY_ATTEMPTS, nrn.boundary_attempts);
 D32(NRN_BOUNDARY_COMPLETED, nrn.boundary_completed);
 D32(NRN_CAPABILITY_ACQUIRED, nrn.cap_acquired); D32(NRN_RESOURCE_MODE, 1);
 D64(NRN_CONTROL_PHYS, a22x_mem.ccb_ctrl_ap); D64(NRN_DL_PHYS, a22x_mem.ccb_data_ap + 0x2e080ULL);
 D64(NRN_UL_PHYS, a22x_mem.ccb_data_ap + 0x37080ULL); D32(NRN_CONTROL_BYTES, NR_CONTROL_BYTES);
 D32(NRN_DL_BYTES, NR_DL_BYTES); D32(NRN_UL_BYTES, NR_UL_BYTES);
 D64(NRN_OPERATION_BUDGET_NS, NRN_RUN_NS); D64(NRN_CLEANUP_BUDGET_NS, NRN_CLEANUP_NS);
 D32(NRN_CAPABILITY_RELEASED, nrn.cap_released); D32(NRN_CAPABILITY_RELEASE_ERROR, 0);
 D32(NRN_CONTROL_RESOURCE_OWNED, ccb_diag.resource_owned);
 D32(NRN_SAFE_MAPPING_CONTRACT, nrn.cap_acquired);
 D32(NRN_PROVIDER_GENERATION, nrn_cap.generation); D32(NRN_PROVIDER_ABI, nrn_cap.abi);
 D32(NRN_PROVIDER_BANK_BASE, nrn_cap.bank_base); D32(NRN_PROVIDER_BANK_SIZE, nrn_cap.bank_size);
 /* Collector must wait for COMPLETE; this is CPU-only, never a live MMIO fop. */
 smp_wmb(); D32(NRN_COMPLETE, nrn.complete);
#undef D32
#undef D64
}

static void nrn_peer_release_maps(void)
{
 if (!nrn_peer_enable) return;
 if (nrn_secure) { iounmap(nrn_secure); nrn_secure = NULL; }
 of_node_put(nrn_node); nrn_node = NULL;
 if (nrn_access) {
  a22x_owner_put(a22x_ccci_cycle_ccb_access); nrn_access = NULL;
  nrn.cap_released = true;
 }
}

static int nrn_irq_guard(void)
{
 unsigned int i; u32 pattern = 0; bool masked, active, pending_irq; int ret;
 for (i = 0; i < 3; ++i) {
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_MASKED, &masked); if (ret) return ret;
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_ACTIVE, &active); if (ret) return ret;
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_PENDING, &pending_irq); if (ret) return ret;
  if (!masked || active) return -EBUSY;
  if (pending_irq) pattern |= 1U << i;
 }
 nrn.last_irq = pattern;
 if (!nrn.irq_seen) { nrn.initial_irq = pattern; nrn.irq_seen = true; }
 return ((nrn.phase != NRN_CLEANUP || !ready_finished) && (pattern & 5U)) ? -EIO : 0;
}

static int nrn_guard(void *unused, enum nr_operation op)
{
 int ret = 0; u64 now = ktime_get_ns(), entered = now; bool cleanup = op == NR_OP_DETACH;
 (void)unused; lockdep_assert_held(&post_lock); ++nrn.guards; nrn.last_guard_time = now;
 if (nrn.environment_error) { ret = nrn.environment_error; goto out; }
 if (now < nrn.start || now >= (cleanup ? nrn.cleanup_deadline : nrn.deadline)) {
  ret = -ETIMEDOUT; goto out;
 }
 if (!nrn_peer_enable || pcmon_capture_enable || dhl_peer_enable || (spn_peer_enable && !(seq_nr_allowed && seq_sp_passed())) || !nrn.passive_valid || !nrn_access ||
     !nrn.cap_acquired || nrn.cap_released || !nrn_node || !nrn_secure ||
     !cycle_managed || !cycle_owned || !cycle_claim_fn || !cycle_release_fn ||
     !ccif_map || !runtime_map || !debug_map || !ccb_diag.map || !ccb_diag.resource_owned ||
     !ccb_diag.owned || !ccb_diag.finalized || ccb_diag.begin_error || ccb_diag.tx.error ||
     ccb_diag.node || ccb_diag.io || ccb_diag.guard_device || !ready_started ||
     (!cleanup && ready_finished) || !nrn.event_start ||
     !rt_loaded || !post_finished || post_result || !post_ack.verified || result ||
     strcmp(stage, "hs2") || !nv_hs2) {
  ret = -EPROTO; goto unsafe;
 }
 ret = nrn_access(nrn_cap.generation, ACCB_NR_CHECK, 0, 0, NULL, 0); if (ret) goto unsafe;
 ret = guard_device(nrn_node); if (ret) goto unsafe;
 ret = nrn_irq_guard(); if (ret) goto unsafe;
 if (readl(nrn_secure) != a22x_mem.nc_secure_md || readl(nrn_secure + 4) != a22x_mem.nc_secure_size ||
     readl(ccif_map + 0x2f8) != FC_MD_BASE || readl(ccif_map + 0x2fc) != FC_MDSS_SIZE) {
  ret = -EPROTO; goto unsafe;
 }
 nrn.last_pending = readl(ccif_map + 0x10); nrn.last_busy = readl(ccif_map + 4);
 /* Admit bit7 only after our source-bound publication was attempted.
  * Normal operation rejects exception/unknown bits. Cleanup changes tails only. */
 if ((!cleanup || !ready_finished) && ((nrn.last_pending | nrn.last_busy) &
     ~(0x17fU | (((nrn_core.receipt.effects_attempted & NR_E_UL_PUBLISH) || (seq_nr_allowed && seq_sp_passed())) ? 0x80U : 0)))) { ret = -EPROTO; nrn.abort_error=ret; goto out; }
 now = ktime_get_ns(); nrn.last_guard_time = now;
 if (now < nrn.start || now >= (cleanup ? nrn.cleanup_deadline : nrn.deadline)) {
  ret = -ETIMEDOUT; goto out;
 }
 nrn.guard_total_ns += ktime_get_ns() - entered;
 return 0;
unsafe:
 nrn_error(ret, true);
out:
 if (!nrn.first_guard_error) { nrn.first_guard_error = ret; nrn.first_guard_time = now; }
 nrn.guard_total_ns += ktime_get_ns() - entered;
 return nrn_error(ret, false);
}

static int nrn_boundary(enum nr_operation op, u32 bit)
{
 int ret; u64 copy_start; nrn.boundary_attempts |= bit;
 ret = nrn_guard(NULL, op); if (ret) return ret;
 copy_start=ktime_get_ns();
 rmb(); memcpy_fromio(nrn_runtime, runtime_map, sizeof(nrn_runtime)); rmb();
 nrn.runtime_copy_total_ns+=ktime_get_ns()-copy_start;
 nrn.runtime_copy_bytes+=sizeof(nrn_runtime);
 if (memcmp(nrn_runtime, ap, sizeof(nrn_runtime))) return nrn_error(-ESTALE, true);
 ret = nrn_guard(NULL, op); if (!ret) nrn.boundary_completed |= bit;
 return ret;
}

static bool nrn_control_word(u32 off)
{ return !(off & 3U) && off >= 128 && off <= 188; }
static int nrn_read32(void *unused, enum nr_area area, u32 off, u32 *out)
{
 (void)unused;
 if (area != NR_CONTROL || !out || !nrn_control_word(off)) return nrn_error(-ERANGE, false);
 *out = readl(ccb_diag.map + off); return 0;
}
static int nrn_write32(void *unused, enum nr_area area, u32 off, u32 value)
{
 u32 page = nrn_core.receipt.ul_page, rem = off % 1024U; int ret;
 (void)unused;
 if (area == NR_CONTROL) {
  if ((off == 156 || off == 188) && (value == 0x1100ffee || value == 0xeeff0011)) {
   writel(value, ccb_diag.map + off); return 0;
  }
  if (((off == 136 || off == 140) && value < 72) ||
      ((off == 164 || off == 176) && value < 32)) {
   writel(value, ccb_diag.map + off); return 0;
  }
  return nrn_error(-ERANGE, false);
 }
 if (area != NR_UL || page >= 32 || off >= NR_UL_BYTES || off / 1024U != page ||
     !((rem == 0 && (value == 0x11111111 || value == 0x22222222)) ||
       (rem == 4 && (value == 0 || value == 60)))) return nrn_error(-ERANGE, false);
 ret = nrn_access(nrn_cap.generation, ACCB_WRITE32, ACCB_NR_UL, off, &value, 4);
 return ret ? nrn_error(ret, false) : 0;
}
static int nrn_copy_from(void *unused, enum nr_area area, u32 off, unsigned char *out, u32 bytes)
{
 u32 page=nrn_core.dl_read, rem=off%512U;int ret;u64 started;
 (void)unused;
 if(!out)return nrn_error(-ERANGE,false);
 if(area==NR_RAW){
  if(off>=NR_RAW_BYTES||!bytes||bytes>68||bytes>NR_RAW_BYTES-off)return nrn_error(-ERANGE,false);
  started=ktime_get_ns();
  ret=nrn_access(nrn_cap.generation,ACCB_COPY_FROM,ACCB_NR_RAW,off,out,bytes);
  nrn.raw_copy_total_ns+=ktime_get_ns()-started;
  if(!ret)nrn.raw_copy_completed_bytes+=bytes;
 }else{
  if(area!=NR_DL||page>=72||off>=NR_DL_BYTES||off/512U!=page||
     !((rem==0&&bytes==8)||(rem==8&&bytes==204)))return nrn_error(-ERANGE,false);
  ret=nrn_access(nrn_cap.generation,ACCB_COPY_FROM,ACCB_NR_DL,off,out,bytes);
 }
 return ret?nrn_error(ret,false):0;
}
static int nrn_copy_to(void *unused, enum nr_area area, u32 off, const unsigned char *in, u32 bytes)
{
 unsigned char expected[60]; u32 page = nrn_core.receipt.ul_page; int ret;
 (void)unused; nr_request(expected, nrn_core.token, nrn_core.nonce);
 if (area != NR_UL || !in || bytes != 60 || page >= 32 || off != page * 1024 + 8 ||
     memcmp(in, expected, 60)) return nrn_error(-ERANGE, false);
 ret = nrn_access(nrn_cap.generation, ACCB_COPY_TO, ACCB_NR_UL, off, expected, 60);
 return ret ? nrn_error(ret, false) : 0;
}
static int nrn_barrier(void *unused) { (void)unused; mb(); return 0; }

static int nrn_notify(void *unused)
{
 int ret; (void)unused;
 if (nrn.notify.attempted) return nrn_error(-EALREADY, false);
 ret=seq_publication_readback();if(ret)return ret;
 nrn.notify.attempted = 1; nrn.notify.begin = ktime_get_ns();
 ret = nrn_guard(NULL, NR_OP_SEND); if (ret) goto out;
 nrn.notify.busy_before = readl(ccif_map + 4);
 nrn.notify.pending_before = readl(ccif_map + 0x10); nrn.notify.valid |= 1;
 if (nrn.notify.busy_before & NRN_CCB_MASK) { ret = -EBUSY; goto out; }
 nrn.notify.intent |= 1; nrn.notify.busy_time = ktime_get_ns();
 wmb(); writel(NRN_CCB_MASK, ccif_map + 4); mb(); nrn.notify.completed |= 1;
 ret = nrn_guard(NULL, NR_OP_SEND); if (ret) goto out;
 nrn.notify.busy_middle = readl(ccif_map + 4);
 nrn.notify.pending_middle = readl(ccif_map + 0x10); nrn.notify.valid |= 2;
 if (!(nrn.notify.busy_middle & NRN_CCB_MASK)) { ret = -ESTALE; goto out; }
 nrn.notify.intent |= 2; nrn.notify.trigger_time = ktime_get_ns();
 wmb(); writel(7, ccif_map + 0x0c); mb(); nrn.notify.completed |= 2;
 ret = nrn_guard(NULL, NR_OP_SEND); if (ret) goto out;
 nrn.notify.busy_after = readl(ccif_map + 4);
 nrn.notify.pending_after = readl(ccif_map + 0x10); nrn.notify.valid |= 4;
out:
 nrn.notify.error = ret; nrn.notify.end = ktime_get_ns();
 return ret ? nrn_error(ret, false) : 0;
}
static const struct nr_io nrn_io = {
 NULL, nrn_guard, nrn_read32, nrn_write32, nrn_copy_from, nrn_copy_to, nrn_barrier, nrn_notify
};

static int nrn_peer_prepare(void)
{
 struct dentry *entry; int ret;
 if (!nrn_peer_enable) return 0;
 lockdep_assert_held(&post_lock);
 if (nrn.prepare_attempted) return -EALREADY;
 nrn.prepare_attempted = true; nrn.phase = NRN_PREPARING;
 nrn.prepare_start = nrn.instance = ktime_get_ns();
 entry = debugfs_create_blob("ready-dhl-normal-peer", 0400, root, &nrn_blob);
 if (IS_ERR_OR_NULL(entry)) { ret = entry ? PTR_ERR(entry) : -ENOMEM; goto fail; }
 if (pcmon_capture_enable || dhl_peer_enable || (spn_peer_enable && !(seq_nr_allowed && seq_sp_passed())) || !cycle_managed || !cycle_owned || !cycle_claim_fn || !cycle_release_fn ||
     !ccb_diag.finalized || !ccb_diag.owned || !ccb_diag.map || !ccb_diag.resource_owned ||
     ccb_diag.begin_error || ccb_diag.tx.error || ccb_diag.node || ccb_diag.io ||
     ccb_diag.guard_device || !post_finished || post_result || !post_ack.verified ||
     result || strcmp(stage, "hs2") || !nv_hs2 ||
     (ready_started && !(seq_nr_allowed && seq_sp_passed() && !ready_finished)) || !rt_loaded) { ret = -EPROTO; goto fail; }
 nrn_node = of_find_compatible_node(NULL, NULL, "mediatek,mddriver");
 if (!nrn_node) { ret = -ENODEV; goto fail; }
 ret = guard_device(nrn_node); if (ret) goto fail;
 nrn_access = a22x_owner_get(a22x_ccci_cycle_ccb_access);
 if (!nrn_access) { ret = -EOPNOTSUPP; goto fail; }
 ret = nrn_access(0, ACCB_NR_QUERY, 0, 0, &nrn_cap, sizeof(nrn_cap)); if (ret) goto fail;
 if (nrn_cap.abi != A22X_CCB_NR_ABI || nrn_cap.generation != 1 ||
     nrn_cap.bank_base != a22x_mem.ccb_data_ap || nrn_cap.bank_size != a22x_mem.ccb_data_size) {
  ret = -EPROTO; goto fail;
 }
 ret = nrn_access(nrn_cap.generation, ACCB_NR_CHECK, 0, 0, NULL, 0); if (ret) goto fail;
 nrn.cap_acquired = true;
 /* Only the established read-only NC secure pair gets a new mapping. Data
  * access uses the owner's retained whole-bank mapping and generation check. */
 nrn_secure = ioremap(A22X_SECURE_PAIR, 8);
 if (!nrn_secure) { ret = -ENOMEM; goto fail; }
 nrn.prepared = true; nrn.phase = NRN_PREPARED_PHASE; nrn_encode(); return 0;
fail:
 nrn.prepare_error = ret; nrn_error(ret, false); nrn_peer_release_maps();
 nrn_encode(); return ret;
}

/* READY uses this pure policy after a source-bound publication attempt.
 * The cycle claim remains held after diagnostic symbol-reference cleanup. */
static u32 nrn_ready_mask(void)
{
 return 0x17fU | ((nrn_peer_enable && nrn.prepared && nrn.attempted &&
  ready_started && !ready_finished && cycle_owned && !nrn.environment_error &&
  nrn_cap.generation == 1 &&
  (nrn_core.receipt.effects_attempted & NR_E_UL_PUBLISH)) ? 0x80U : 0);
}

static void nrn_complete(void)
{
 int ret=0;
 if (nrn.complete || (nrn.abort_error && !ready_finished)) return;
 if (nrn_core.initialized) {
  nrn.phase=NRN_CLEANUP;nrn.cleanup_start=ktime_get_ns();
  nrn.cleanup_deadline=nrn.cleanup_start+NRN_CLEANUP_NS;
  ret=nrn_boundary(NR_OP_DETACH,1U<<10);
  nrn.detach_return=nr_detach(&nrn_core);
  if (!ret) ret=nrn.detach_return;
  if (ret) {nrn.cleanup_error=ret;nrn_error(ret,false);}
 }
 nrn.end=ktime_get_ns();nrn.complete=true;nrn.phase=NRN_FINISHED;
 nrn_peer_release_maps();nrn_encode();
}

static int nrn_peer_begin(u64 event_start)
{
 unsigned char random[20],request[60];int ret;
 if (!nrn_peer_enable || nrn.attempted) return nrn_ready_error();
 lockdep_assert_held(&post_lock);
 nrn.attempted=true;nrn.phase=NRN_ADMISSION;
 nrn.start=ktime_get_ns();nrn.deadline=nrn.start+NRN_RUN_NS;
 nrn.event_start=event_start;
 if (!nrn.prepared || nrn.prepare_error || !ready_started || ready_finished ||
     !event_start || event_start>nrn.start) {
  nrn_error(nrn.prepare_error ?: -EPROTO,false);goto done;
 }
 nrn.passive_valid=true; /* current READY event, not a postfault admission */
 ret=nrn_boundary(NR_OP_ATTACH,1U);if(ret)goto done;
 nrn.admitted=true;nrn.random_attempted=true;
 get_random_bytes(random,sizeof(random));
 if (!get_unaligned_le32(random)) {nrn_error(-ENODATA,false);goto clear;}
 ret=nr_init(&nrn_core,&nrn_io,get_unaligned_le32(random),random+4);
 if(ret){nrn_error(ret,false);goto clear;}
 memzero_explicit(random,sizeof(random));nrn.phase=NRN_RUNNING;
 nrn.attach_return=nr_attach(&nrn_core);
 if(nrn.attach_return){nrn_error(nrn.attach_return,false);goto done;}
 ret=nrn_boundary(NR_OP_SEND,2U);if(ret)goto done;
 nr_request(request,nrn_core.token,nrn_core.nonce);
 nrn.send_return=nr_send(&nrn_core,request);
 memzero_explicit(request,sizeof(request));
 if(nrn.send_return){nrn_error(nrn.send_return,false);goto done;}
 nrn_next_poll=ktime_get_ns();nrn_encode();return nrn_ready_error();
clear:
 memzero_explicit(random,sizeof(random));
done:
 nrn_complete();return nrn_ready_error();
}

static int nrn_peer_tick(void)
{
 unsigned int i;int ret;u64 now;
 if(!nrn_peer_enable || !nrn.attempted || nrn.complete || nrn.abort_error)return nrn_ready_error();
 lockdep_assert_held(&post_lock);now=ktime_get_ns();
 if(now>=nrn.deadline){nrn_error(-ETIMEDOUT,false);nrn_complete();return nrn_ready_error();}
 if(now<nrn_next_poll)return nrn_ready_error();
 i=nrn_core.receipt.polls;
 if(i>=NR_MAX_POLLS){nrn_error(-ENODATA,false);nrn_complete();return nrn_ready_error();}
 ret=nrn_boundary(NR_OP_POLL,1U<<(i+2));if(ret){nrn_complete();return nrn_ready_error();}
 nrn.poll[i].attempted=1;nrn.poll[i].begin=ktime_get_ns();
 ret=nr_poll(&nrn_core);nrn.poll[i].result=ret;nrn.poll[i].end=ktime_get_ns();
 if(ret==NR_REPLY){nrn_complete();return nrn_ready_error();}
 if(ret!=NR_AGAIN){nrn_error(ret,false);nrn_complete();return nrn_ready_error();}
 if(nrn_core.receipt.polls==NR_MAX_POLLS){nrn_error(-ENODATA,false);nrn_complete();return nrn_ready_error();}
 nrn_next_poll=nrn.poll[i].end+10000000ULL;
 nrn_encode(); /* CPU receipt only; next iteration services FS and q1. */
 return nrn_ready_error();
}

static void nrn_peer_finish(void)
{
 if(!nrn_peer_enable || !nrn.attempted || nrn_ready_bound)return;
 lockdep_assert_held(&post_lock);
 /* Called only after original passive capture and READY final fields. */
 if(!ready_finished){nrn_error(-EPROTO,true);nrn_complete();return;}
 if(!nrn.complete){nrn_error(-ECANCELED,false);nrn_complete();}
 nrn.saved_error=ready_error;nrn.saved_count=ready_count;nrn.saved_stop=ready_stop;
 nrn.saved_pending=ready_pending;nrn.saved_rx=ready_rx;nrn.saved_tx=ready_tx;
 nrn.event_last=get_unaligned_le64(terminal_fault_wire+40);
 nrn.event_end=get_unaligned_le64(terminal_fault_wire+64);
 if(get_unaligned_le64(terminal_fault_wire+32)==nrn.event_start &&
    nrn.event_end>=nrn.event_start)nrn_ready_bound=true;
 else nrn_error(-ESTALE,false);
 nrn_encode();
}
