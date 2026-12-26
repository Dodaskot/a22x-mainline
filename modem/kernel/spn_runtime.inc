/* SPDX-License-Identifier: GPL-2.0-only */
/* One opt-in SP16 row0 query in READY. No sleep in the adapter.
 * Fixed normal read-CP24 command; provider retains all data mappings.
 * NC secure/trailer checks are not cache-remap readback proof. */
#include "sp16_core.h"
#include "sp16_wire.h"
#include "spn_format.h"
#include "ccb_access.h"
#ifndef SPN_SP16_HOST_TEST
#include <linux/random.h>
#endif

static bool spn_peer_enable;
static bool spn_ready_bound;
static u64 spn_next_poll;
module_param(spn_peer_enable, bool, 0400);
#define SPN_RUN_NS 500000000ULL
#define SPN_CLEANUP_NS 100000000ULL
#define SPN_CCB_MASK 0x80U
#define SPN_EE_INIT 0x10000U
static int (*spn_access)(u32, u32, u32, u32, void *, size_t);
static struct device_node *spn_node;
static void __iomem *spn_secure;
static struct a22x_ccb_cap spn_cap;
static struct sp16 spn_core;
static unsigned char spn_wire[SPN_BYTES], spn_runtime[2048];
static struct debugfs_blob_wrapper spn_blob = {
 .data = spn_wire, .size = sizeof(spn_wire)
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
 u64 guard_total_ns, runtime_copy_total_ns;
 u32 runtime_copy_bytes;
 u64 event_start, event_last, event_end, instance, first_guard_time, last_guard_time;
 struct {
  u32 attempted, intent, completed, valid;
  u32 busy_before, pending_before, busy_middle, pending_middle;
  u32 busy_after, pending_after;
  int error;
  u64 begin, end, busy_time, trigger_time;
 } notify;
 struct { u32 attempted; int result; u64 begin, end; } poll[SP16_MAX_POLLS];
} spn;

static int spn_error(int error, bool environment)
{
 if (error && !spn.error) spn.error = error;
 if (error && environment && !spn.environment_error) spn.environment_error = error;
 return error;
}

static int spn_ready_error(void)
{ return spn.environment_error ?: spn.abort_error; }

static void spn_encode(void)
{
 const struct sp16_receipt *r = &spn_core.receipt;
 const u32 core[SPN_CORE_WORDS] = {
  r->attach_attempted, r->send_attempted, r->polls, r->detach_attempted,
  r->effects_attempted, r->effects_completed, r->io_calls, r->guards, r->barriers,
  (u32)r->error, (u32)r->io_error, (u32)r->guard_error, (u32)r->notify_error,
  (u32)r->cleanup_error, r->failed_callback, r->published, r->reply_validated,
  r->reply_collected, r->cleanup_done, r->protocol_quiescent,
  r->dl_tail_restored, r->ul_tail_restored, r->ul_page, r->dl_page,
  r->observed_ul_read_steps, r->observed_ul_free_steps,
  r->observed_dl_alloc_steps, r->observed_dl_write_steps,
  (u32)spn.attach_return, (u32)spn.send_return, (u32)spn.detach_return
 };
 unsigned int i;
#define D32(off, v) spn_put32(spn_wire + (off), (u32)(v))
#define D64(off, v) spn_put64(spn_wire + (off), (u64)(v))
 memset(spn_wire, 0, sizeof(spn_wire)); memcpy(spn_wire, SPN_MAGIC, 8);
 D32(SPN_VERSION_OFF, SPN_VERSION); D32(SPN_SIZE, SPN_BYTES); D32(SPN_ENABLED, 1);
 D32(SPN_PREPARED, spn.prepared); D32(SPN_ATTEMPTED, spn.attempted);
 D32(SPN_ADMITTED, spn.admitted); D32(SPN_PHASE, spn.phase);
 D32(SPN_ERROR, spn.error); D32(SPN_PREPARE_ERROR, spn.prepare_error);
 D32(SPN_CLEANUP_ERROR, spn.cleanup_error); D32(SPN_ENVIRONMENT_ERROR, spn.environment_error);
 D64(SPN_PREPARE_START, spn.prepare_start); D64(SPN_START, spn.start);
 D64(SPN_END, spn.end); D64(SPN_DEADLINE, spn.deadline);
 D64(SPN_CLEANUP_START, spn.cleanup_start); D64(SPN_CLEANUP_DEADLINE, spn.cleanup_deadline);
 D64(SPN_EVENT_START, spn.event_start); D64(SPN_EVENT_LAST_SUCCESS, spn.event_last);
 D64(SPN_EVENT_FAULT_END, spn.event_end); D64(SPN_INSTANCE, spn.instance);
 D32(SPN_READY_ERROR, spn.saved_error); D32(SPN_READY_STOP, spn.saved_stop);
 D32(SPN_READY_COUNT, spn.saved_count); D32(SPN_READY_PENDING, spn.saved_pending);
 D32(SPN_READY_RX, spn.saved_rx); D32(SPN_READY_TX, spn.saved_tx);
 D32(SPN_FS_COUNT, fs_count); D32(SPN_FS_PHASE, nv_hs2 ? 2U : 0U);
 D32(SPN_POST_ACK, post_ack.verified); D32(SPN_RANDOM_ATTEMPTED, spn.random_attempted);
 D32(SPN_TOKEN, spn_core.token); D32(SPN_SEQUENCE, spn_core.sequence);
 D32(SPN_CP24, spn_core.receipt.cp24_value);
 memcpy(spn_wire + SPN_REPLY_HEADER, spn_core.receipt.observed_header, 8);
 memcpy(spn_wire + SPN_REPLY, spn_core.receipt.observed_reply, 16);
 D32(SPN_READY_BOUND, spn_ready_bound);
 D32(SPN_ABORT_ERROR, spn.abort_error);
 D64(SPN_GUARD_TOTAL_NS, spn.guard_total_ns);
 D64(SPN_RUNTIME_COPY_TOTAL_NS, spn.runtime_copy_total_ns);
 D32(SPN_RUNTIME_COPY_BYTES, spn.runtime_copy_bytes);
 D32(SPN_CORE_STATE, spn_core.state);
 for (i = 0; i < SPN_CORE_WORDS; ++i) D32(SPN_CORE + 4 * i, core[i]);
 D32(SPN_NOTIFY + SPN_N_INTENT, spn.notify.intent);
 D32(SPN_NOTIFY + SPN_N_COMPLETED, spn.notify.completed);
 D32(SPN_NOTIFY + SPN_N_ERROR, spn.notify.error);
 D32(SPN_NOTIFY + SPN_N_ATTEMPTED, spn.notify.attempted);
 D64(SPN_NOTIFY + SPN_N_BEGIN, spn.notify.begin); D64(SPN_NOTIFY + SPN_N_END, spn.notify.end);
 D32(SPN_NOTIFY + SPN_N_BUSY_BEFORE, spn.notify.busy_before);
 D32(SPN_NOTIFY + SPN_N_PENDING_BEFORE, spn.notify.pending_before);
 D32(SPN_NOTIFY + SPN_N_BUSY_MIDDLE, spn.notify.busy_middle);
 D32(SPN_NOTIFY + SPN_N_PENDING_MIDDLE, spn.notify.pending_middle);
 D32(SPN_NOTIFY + SPN_N_BUSY_AFTER, spn.notify.busy_after);
 D32(SPN_NOTIFY + SPN_N_PENDING_AFTER, spn.notify.pending_after);
 D32(SPN_NOTIFY + SPN_N_VALID, spn.notify.valid);
 D64(SPN_NOTIFY + SPN_N_BUSY_WRITE_TIME, spn.notify.busy_time);
 D64(SPN_NOTIFY + SPN_N_TRIGGER_WRITE_TIME, spn.notify.trigger_time);
 D32(SPN_NOTIFY + SPN_N_CHANNEL, 7); D32(SPN_NOTIFY + SPN_N_MASK, SPN_CCB_MASK);
 for (i = 0; i < SP16_MAX_POLLS; ++i) {
  u32 off = SPN_POLLS + i * SPN_POLL_STRIDE;
  D32(off + SPN_P_ATTEMPTED, spn.poll[i].attempted);
  D32(off + SPN_P_RETURN, spn.poll[i].result);
  D64(off + SPN_P_BEGIN, spn.poll[i].begin); D64(off + SPN_P_END, spn.poll[i].end);
 }
 D32(SPN_GUARD_CALLS, spn.guards); D32(SPN_FIRST_GUARD_ERROR, spn.first_guard_error);
 D64(SPN_FIRST_GUARD_TIME, spn.first_guard_time); D64(SPN_LAST_GUARD_TIME, spn.last_guard_time);
 D32(SPN_INITIAL_IRQ, spn.initial_irq); D32(SPN_LAST_IRQ, spn.last_irq);
 D32(SPN_LAST_PENDING, spn.last_pending); D32(SPN_LAST_BUSY, spn.last_busy);
 D32(SPN_BOUNDARY_ATTEMPTS, spn.boundary_attempts);
 D32(SPN_BOUNDARY_COMPLETED, spn.boundary_completed);
 D32(SPN_CAPABILITY_ACQUIRED, spn.cap_acquired); D32(SPN_RESOURCE_MODE, 1);
 D64(SPN_CONTROL_PHYS, a22x_mem.ccb_ctrl_ap); D64(SPN_DL_PHYS, a22x_mem.ccb_data_ap);
 D64(SPN_UL_PHYS, a22x_mem.ccb_data_ap + 0x8000ULL); D32(SPN_CONTROL_BYTES, SP16_CONTROL_BYTES);
 D32(SPN_DL_BYTES, SP16_DL_BYTES); D32(SPN_UL_BYTES, SP16_UL_BYTES);
 D64(SPN_OPERATION_BUDGET_NS, SPN_RUN_NS); D64(SPN_CLEANUP_BUDGET_NS, SPN_CLEANUP_NS);
 D32(SPN_CAPABILITY_RELEASED, spn.cap_released); D32(SPN_CAPABILITY_RELEASE_ERROR, 0);
 D32(SPN_CONTROL_RESOURCE_OWNED, ccb_diag.resource_owned);
 D32(SPN_SAFE_MAPPING_CONTRACT, spn.cap_acquired);
 D32(SPN_PROVIDER_GENERATION, spn_cap.generation); D32(SPN_PROVIDER_ABI, spn_cap.abi);
 D32(SPN_PROVIDER_BANK_BASE, spn_cap.bank_base); D32(SPN_PROVIDER_BANK_SIZE, spn_cap.bank_size);
 /* Collector must wait for COMPLETE; this is CPU-only, never a live MMIO fop. */
 smp_wmb(); D32(SPN_COMPLETE, spn.complete);
#undef D32
#undef D64
}

static void spn_peer_release_maps(void)
{
 if (!spn_peer_enable) return;
 if (spn_secure) { iounmap(spn_secure); spn_secure = NULL; }
 of_node_put(spn_node); spn_node = NULL;
 if (spn_access) {
  a22x_owner_put(a22x_ccci_cycle_ccb_access); spn_access = NULL;
  spn.cap_released = true;
 }
}

static int spn_irq_guard(void)
{
 unsigned int i; u32 pattern = 0; bool masked, active, pending_irq; int ret;
 for (i = 0; i < 3; ++i) {
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_MASKED, &masked); if (ret) return ret;
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_ACTIVE, &active); if (ret) return ret;
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_PENDING, &pending_irq); if (ret) return ret;
  if (!masked || active) return -EBUSY;
  if (pending_irq) pattern |= 1U << i;
 }
 spn.last_irq = pattern;
 if (!spn.irq_seen) { spn.initial_irq = pattern; spn.irq_seen = true; }
 return ((spn.phase != SPN_CLEANUP || !ready_finished) && (pattern & 5U)) ? -EIO : 0;
}

static int spn_guard(void *unused, enum sp16_operation op)
{
 int ret = 0; u64 now = ktime_get_ns(), entered = now; bool cleanup = op == SP16_OP_DETACH;
 (void)unused; lockdep_assert_held(&post_lock); ++spn.guards; spn.last_guard_time = now;
 if (spn.environment_error) { ret = spn.environment_error; goto out; }
 if (now < spn.start || now >= (cleanup ? spn.cleanup_deadline : spn.deadline)) {
  ret = -ETIMEDOUT; goto out;
 }
 if (!spn_peer_enable || pcmon_capture_enable || dhl_peer_enable || !spn.passive_valid || !spn_access ||
     !spn.cap_acquired || spn.cap_released || !spn_node || !spn_secure ||
     !cycle_managed || !cycle_owned || !cycle_claim_fn || !cycle_release_fn ||
     !ccif_map || !runtime_map || !debug_map || !ccb_diag.map || !ccb_diag.resource_owned ||
     !ccb_diag.owned || !ccb_diag.finalized || ccb_diag.begin_error || ccb_diag.tx.error ||
     ccb_diag.node || ccb_diag.io || ccb_diag.guard_device || !ready_started ||
     (!cleanup && ready_finished) || !spn.event_start ||
     !rt_loaded || !post_finished || post_result || !post_ack.verified || result ||
     strcmp(stage, "hs2") || !nv_hs2) {
  ret = -EPROTO; goto unsafe;
 }
 ret = spn_access(spn_cap.generation, ACCB_SP16_CHECK, 0, 0, NULL, 0); if (ret) goto unsafe;
 ret = guard_device(spn_node); if (ret) goto unsafe;
 ret = spn_irq_guard(); if (ret) goto unsafe;
 if (readl(spn_secure) != a22x_mem.nc_secure_md || readl(spn_secure + 4) != a22x_mem.nc_secure_size ||
     readl(ccif_map + 0x2f8) != FC_MD_BASE || readl(ccif_map + 0x2fc) != FC_MDSS_SIZE) {
  ret = -EPROTO; goto unsafe;
 }
 spn.last_pending = readl(ccif_map + 0x10); spn.last_busy = readl(ccif_map + 4);
 /* Admit bit7 only after our source-bound publication was attempted.
  * Normal operation rejects exception/unknown bits. Cleanup changes tails only. */
 if ((!cleanup || !ready_finished) && ((spn.last_pending | spn.last_busy) &
     ~(0x17fU | ((spn_core.receipt.effects_attempted & SP16_E_UL_PUBLISH) ? 0x80U : 0)))) { ret = -EPROTO; spn.abort_error=ret; goto out; }
 now = ktime_get_ns(); spn.last_guard_time = now;
 if (now < spn.start || now >= (cleanup ? spn.cleanup_deadline : spn.deadline)) {
  ret = -ETIMEDOUT; goto out;
 }
 spn.guard_total_ns += ktime_get_ns() - entered;
 return 0;
unsafe:
 spn_error(ret, true);
out:
 if (!spn.first_guard_error) { spn.first_guard_error = ret; spn.first_guard_time = now; }
 spn.guard_total_ns += ktime_get_ns() - entered;
 return spn_error(ret, false);
}

static int spn_boundary(enum sp16_operation op, u32 bit)
{
 int ret; u64 copy_start; spn.boundary_attempts |= bit;
 ret = spn_guard(NULL, op); if (ret) return ret;
 copy_start=ktime_get_ns();
 rmb(); memcpy_fromio(spn_runtime, runtime_map, sizeof(spn_runtime)); rmb();
 spn.runtime_copy_total_ns+=ktime_get_ns()-copy_start;
 spn.runtime_copy_bytes+=sizeof(spn_runtime);
 if (memcmp(spn_runtime, ap, sizeof(spn_runtime))) return spn_error(-ESTALE, true);
 ret = spn_guard(NULL, op); if (!ret) spn.boundary_completed |= bit;
 return ret;
}

static bool spn_control_word(u32 off)
{ return !(off & 3U) && off <= 60; }
static int spn_read32(void *unused, enum sp16_area area, u32 off, u32 *out)
{
 (void)unused;
 if (area != SP16_CONTROL || !out || !spn_control_word(off)) return spn_error(-ERANGE, false);
 *out = readl(ccb_diag.map + off); return 0;
}
static int spn_write32(void *unused, enum sp16_area area, u32 off, u32 value)
{
 u32 page = spn_core.receipt.ul_page, rem = off % 1024U; int ret;
 (void)unused;
 if (area == SP16_CONTROL) {
  if ((off == 28 || off == 60) && (value == 0x1100ffee || value == 0xeeff0011)) {
   writel(value, ccb_diag.map + off); return 0;
  }
  if (((off == 8 || off == 12) && value < 32) ||
      ((off == 36 || off == 48) && value < 32)) {
   writel(value, ccb_diag.map + off); return 0;
  }
  return spn_error(-ERANGE, false);
 }
 if (area != SP16_UL || page >= 32 || off >= SP16_UL_BYTES || off / 1024U != page ||
     !((rem == 0 && (value == 0x11111111 || value == 0x22222222)) ||
       (rem == 4 && (value == 0 || value == 12)))) return spn_error(-ERANGE, false);
 ret = spn_access(spn_cap.generation, ACCB_WRITE32, ACCB_SP16_UL, off, &value, 4);
 return ret ? spn_error(ret, false) : 0;
}
static int spn_copy_from(void *unused, enum sp16_area area, u32 off, unsigned char *out, u32 bytes)
{
 u32 page = spn_core.dl_read, rem = off % 1024U; int ret;
 (void)unused;
 if (area != SP16_DL || !out || page >= 32 || off >= SP16_DL_BYTES ||
     off / 1024U != page || !((rem == 0 && bytes == 8) || (rem == 8 && bytes == 16))) return spn_error(-ERANGE, false);
 ret = spn_access(spn_cap.generation, ACCB_COPY_FROM, ACCB_SP16_DL, off, out, bytes);
 return ret ? spn_error(ret, false) : 0;
}
static int spn_copy_to(void *unused, enum sp16_area area, u32 off, const unsigned char *in, u32 bytes)
{
 unsigned char expected[12]; u32 page = spn_core.receipt.ul_page; int ret;
 (void)unused; sp16_request(expected, spn_core.token, spn_core.sequence);
 if (area != SP16_UL || !in || bytes != 12 || page >= 32 || off != page * 1024 + 8 ||
     memcmp(in, expected, 12)) return spn_error(-ERANGE, false);
 ret = spn_access(spn_cap.generation, ACCB_COPY_TO, ACCB_SP16_UL, off, expected, 12);
 return ret ? spn_error(ret, false) : 0;
}
static int spn_barrier(void *unused) { (void)unused; mb(); return 0; }

static int spn_notify(void *unused)
{
 int ret; (void)unused;
 if (spn.notify.attempted) return spn_error(-EALREADY, false);
 spn.notify.attempted = 1; spn.notify.begin = ktime_get_ns();
 ret = spn_guard(NULL, SP16_OP_SEND); if (ret) goto out;
 spn.notify.busy_before = readl(ccif_map + 4);
 spn.notify.pending_before = readl(ccif_map + 0x10); spn.notify.valid |= 1;
 if (spn.notify.busy_before & SPN_CCB_MASK) { ret = -EBUSY; goto out; }
 spn.notify.intent |= 1; spn.notify.busy_time = ktime_get_ns();
 wmb(); writel(SPN_CCB_MASK, ccif_map + 4); mb(); spn.notify.completed |= 1;
 ret = spn_guard(NULL, SP16_OP_SEND); if (ret) goto out;
 spn.notify.busy_middle = readl(ccif_map + 4);
 spn.notify.pending_middle = readl(ccif_map + 0x10); spn.notify.valid |= 2;
 if (!(spn.notify.busy_middle & SPN_CCB_MASK)) { ret = -ESTALE; goto out; }
 spn.notify.intent |= 2; spn.notify.trigger_time = ktime_get_ns();
 wmb(); writel(7, ccif_map + 0x0c); mb(); spn.notify.completed |= 2;
 ret = spn_guard(NULL, SP16_OP_SEND); if (ret) goto out;
 spn.notify.busy_after = readl(ccif_map + 4);
 spn.notify.pending_after = readl(ccif_map + 0x10); spn.notify.valid |= 4;
out:
 spn.notify.error = ret; spn.notify.end = ktime_get_ns();
 return ret ? spn_error(ret, false) : 0;
}
static const struct sp16_io spn_io = {
 NULL, spn_guard, spn_read32, spn_write32, spn_copy_from, spn_copy_to, spn_barrier, spn_notify
};

static int spn_peer_prepare(void)
{
 struct dentry *entry; int ret;
 if (!spn_peer_enable) return 0;
 lockdep_assert_held(&post_lock);
 if (spn.prepare_attempted) return -EALREADY;
 spn.prepare_attempted = true; spn.phase = SPN_PREPARING;
 spn.prepare_start = spn.instance = ktime_get_ns();
 entry = debugfs_create_blob("ready-sp16-peer", 0400, root, &spn_blob);
 if (IS_ERR_OR_NULL(entry)) { ret = entry ? PTR_ERR(entry) : -ENOMEM; goto fail; }
 if (pcmon_capture_enable || dhl_peer_enable || !cycle_managed || !cycle_owned || !cycle_claim_fn || !cycle_release_fn ||
     !ccb_diag.finalized || !ccb_diag.owned || !ccb_diag.map || !ccb_diag.resource_owned ||
     ccb_diag.begin_error || ccb_diag.tx.error || ccb_diag.node || ccb_diag.io ||
     ccb_diag.guard_device || !post_finished || post_result || !post_ack.verified ||
     result || strcmp(stage, "hs2") || !nv_hs2 ||
     ready_started || !rt_loaded) { ret = -EPROTO; goto fail; }
 spn_node = of_find_compatible_node(NULL, NULL, "mediatek,mddriver");
 if (!spn_node) { ret = -ENODEV; goto fail; }
 ret = guard_device(spn_node); if (ret) goto fail;
 spn_access = a22x_owner_get(a22x_ccci_cycle_ccb_access);
 if (!spn_access) { ret = -EOPNOTSUPP; goto fail; }
 ret = spn_access(0, ACCB_SP16_QUERY, 0, 0, &spn_cap, sizeof(spn_cap)); if (ret) goto fail;
 if (spn_cap.abi != A22X_CCB_SP16_ABI || spn_cap.generation != 1 ||
     spn_cap.bank_base != a22x_mem.ccb_data_ap || spn_cap.bank_size != a22x_mem.ccb_data_size) {
  ret = -EPROTO; goto fail;
 }
 ret = spn_access(spn_cap.generation, ACCB_SP16_CHECK, 0, 0, NULL, 0); if (ret) goto fail;
 spn.cap_acquired = true;
 /* Only the established read-only NC secure pair gets a new mapping. Data
  * access uses the owner's retained whole-bank mapping and generation check. */
 spn_secure = ioremap(A22X_SECURE_PAIR, 8);
 if (!spn_secure) { ret = -ENOMEM; goto fail; }
 spn.prepared = true; spn.phase = SPN_PREPARED_PHASE; spn_encode(); return 0;
fail:
 spn.prepare_error = ret; spn_error(ret, false); spn_peer_release_maps();
 spn_encode(); return ret;
}

/* READY uses this pure policy after a source-bound publication attempt.
 * The cycle claim remains held after diagnostic symbol-reference cleanup. */
static u32 spn_ready_mask(void)
{
 return 0x17fU | ((spn_peer_enable && spn.prepared && spn.attempted &&
  ready_started && !ready_finished && cycle_owned && !spn.environment_error &&
  spn_cap.generation == 1 &&
  (spn_core.receipt.effects_attempted & SP16_E_UL_PUBLISH)) ? 0x80U : 0);
}

static void spn_complete(void)
{
 int ret=0;
 if (spn.complete || (spn.abort_error && !ready_finished)) return;
 if (spn_core.initialized) {
  spn.phase=SPN_CLEANUP;spn.cleanup_start=ktime_get_ns();
  spn.cleanup_deadline=spn.cleanup_start+SPN_CLEANUP_NS;
  ret=spn_boundary(SP16_OP_DETACH,1U<<10);
  spn.detach_return=sp16_detach(&spn_core);
  if (!ret) ret=spn.detach_return;
  if (ret) {spn.cleanup_error=ret;spn_error(ret,false);}
 }
 spn.end=ktime_get_ns();spn.complete=true;spn.phase=SPN_FINISHED;
 spn_peer_release_maps();spn_encode();
}

static int spn_peer_begin(u64 event_start)
{
 unsigned char random[5],request[12];int ret;
 if (!spn_peer_enable || spn.attempted) return spn_ready_error();
 lockdep_assert_held(&post_lock);
 spn.attempted=true;spn.phase=SPN_ADMISSION;
 spn.start=ktime_get_ns();spn.deadline=spn.start+SPN_RUN_NS;
 spn.event_start=event_start;
 if (!spn.prepared || spn.prepare_error || !ready_started || ready_finished ||
     !event_start || event_start>spn.start) {
  spn_error(spn.prepare_error ?: -EPROTO,false);goto done;
 }
 spn.passive_valid=true; /* current READY event, not a postfault admission */
 ret=spn_boundary(SP16_OP_ATTACH,1U);if(ret)goto done;
 spn.admitted=true;spn.random_attempted=true;
 get_random_bytes(random,sizeof(random));
 if (!get_unaligned_le32(random)) {spn_error(-ENODATA,false);goto clear;}
 ret=sp16_init(&spn_core,&spn_io,get_unaligned_le32(random),random[4]);
 if(ret){spn_error(ret,false);goto clear;}
 memzero_explicit(random,sizeof(random));spn.phase=SPN_RUNNING;
 spn.attach_return=sp16_attach(&spn_core);
 if(spn.attach_return){spn_error(spn.attach_return,false);goto done;}
 ret=spn_boundary(SP16_OP_SEND,2U);if(ret)goto done;
 sp16_request(request,spn_core.token,spn_core.sequence);
 spn.send_return=sp16_send(&spn_core,request);
 memzero_explicit(request,sizeof(request));
 if(spn.send_return){spn_error(spn.send_return,false);goto done;}
 spn_next_poll=ktime_get_ns();spn_encode();return spn_ready_error();
clear:
 memzero_explicit(random,sizeof(random));
done:
 spn_complete();return spn_ready_error();
}

static int spn_peer_tick(void)
{
 unsigned int i;int ret;u64 now;
 if(!spn_peer_enable || !spn.attempted || spn.complete || spn.abort_error)return spn_ready_error();
 lockdep_assert_held(&post_lock);now=ktime_get_ns();
 if(now>=spn.deadline){spn_error(-ETIMEDOUT,false);spn_complete();return spn_ready_error();}
 if(now<spn_next_poll)return spn_ready_error();
 i=spn_core.receipt.polls;
 if(i>=SP16_MAX_POLLS){spn_error(-ENODATA,false);spn_complete();return spn_ready_error();}
 ret=spn_boundary(SP16_OP_POLL,1U<<(i+2));if(ret){spn_complete();return spn_ready_error();}
 spn.poll[i].attempted=1;spn.poll[i].begin=ktime_get_ns();
 ret=sp16_poll(&spn_core);spn.poll[i].result=ret;spn.poll[i].end=ktime_get_ns();
 if(ret==SP16_REPLY){spn_complete();return spn_ready_error();}
 if(ret!=SP16_AGAIN){spn_error(ret,false);spn_complete();return spn_ready_error();}
 if(spn_core.receipt.polls==SP16_MAX_POLLS){spn_error(-ENODATA,false);spn_complete();return spn_ready_error();}
 spn_next_poll=spn.poll[i].end+10000000ULL;
 spn_encode(); /* CPU receipt only; next iteration services FS and q1. */
 return spn_ready_error();
}

static void spn_peer_finish(void)
{
 if(!spn_peer_enable || !spn.attempted || spn_ready_bound)return;
 lockdep_assert_held(&post_lock);
 /* Called only after original passive capture and READY final fields. */
 if(!ready_finished){spn_error(-EPROTO,true);spn_complete();return;}
 if(!spn.complete){spn_error(-ECANCELED,false);spn_complete();}
 spn.saved_error=ready_error;spn.saved_count=ready_count;spn.saved_stop=ready_stop;
 spn.saved_pending=ready_pending;spn.saved_rx=ready_rx;spn.saved_tx=ready_tx;
 spn.event_last=get_unaligned_le64(terminal_fault_wire+40);
 spn.event_end=get_unaligned_le64(terminal_fault_wire+64);
 if(get_unaligned_le64(terminal_fault_wire+32)==spn.event_start &&
    spn.event_end>=spn.event_start)spn_ready_bound=true;
 else spn_error(-ESTALE,false);
 spn_encode();
}
