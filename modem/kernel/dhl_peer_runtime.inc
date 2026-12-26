/* SPDX-License-Identifier: GPL-2.0-only */
/* One opt-in source-bound CCB LOOP_BACK48. Include after READY globals and
 * passive/PCMon declarations. Provider owns all data mappings; no fallback.
 * NC secure/trailer checks below are not cache-remap readback proof. */
#include "peer_core.h"
#include "peer_wire.h"
#include "dhl_peer_format.h"
#include "ccb_access.h"
#ifndef DHL_PEER_HOST_TEST
#include <linux/random.h>
#endif

static bool dhl_peer_enable;
module_param(dhl_peer_enable, bool, 0400);
#define DHL_RUN_NS 500000000ULL
#define DHL_CLEANUP_NS 100000000ULL
#define DHL_CCB_MASK 0x80U
#define DHL_EE_INIT 0x10000U
static int (*dhl_access)(u32, u32, u32, u32, void *, size_t);
static struct device_node *dhl_node;
static void __iomem *dhl_secure;
static struct a22x_ccb_cap dhl_cap;
static struct peer dhl_core;
static unsigned char dhl_wire[DP_BYTES], dhl_runtime[2048];
static struct debugfs_blob_wrapper dhl_blob = {
 .data = dhl_wire, .size = sizeof(dhl_wire)
};
static struct {
 bool prepare_attempted, prepared, attempted, passive_valid, admitted, complete, irq_seen;
 bool cap_acquired, cap_released, random_attempted;
 u32 phase, guards, boundary_attempts, boundary_completed;
 u32 initial_irq, last_irq, last_pending, last_busy;
 u32 saved_count, saved_stop, saved_pending, saved_rx, saved_tx;
 int saved_error, error, prepare_error, cleanup_error, environment_error;
 int first_guard_error, attach_return, send_return, detach_return;
 u64 prepare_start, start, end, deadline, cleanup_start, cleanup_deadline;
 u64 event_start, event_last, event_end, instance, first_guard_time, last_guard_time;
 struct {
  u32 attempted, intent, completed, valid;
  u32 busy_before, pending_before, busy_middle, pending_middle;
  u32 busy_after, pending_after;
  int error;
  u64 begin, end, busy_time, trigger_time;
 } notify;
 struct { u32 attempted; int result; u64 begin, end; } poll[PEER_MAX_POLLS];
} dhl;

static int dhl_error(int error, bool environment)
{
 if (error && !dhl.error) dhl.error = error;
 if (error && environment && !dhl.environment_error) dhl.environment_error = error;
 return error;
}

static void dhl_encode(void)
{
 const struct peer_receipt *r = &dhl_core.receipt;
 const u32 core[DP_CORE_WORDS] = {
  r->attach_attempted, r->send_attempted, r->polls, r->detach_attempted,
  r->effects_attempted, r->effects_completed, r->io_calls, r->guards, r->barriers,
  (u32)r->error, (u32)r->io_error, (u32)r->guard_error, (u32)r->notify_error,
  (u32)r->cleanup_error, r->failed_callback, r->published, r->reply_validated,
  r->reply_collected, r->cleanup_done, r->protocol_quiescent,
  r->dl_tail_restored, r->ul_tail_restored, r->ul_page, r->dl_page,
  r->observed_ul_read_steps, r->observed_ul_free_steps,
  r->observed_dl_alloc_steps, r->observed_dl_write_steps,
  (u32)dhl.attach_return, (u32)dhl.send_return, (u32)dhl.detach_return
 };
 unsigned int i;
#define D32(off, v) dp_put32(dhl_wire + (off), (u32)(v))
#define D64(off, v) dp_put64(dhl_wire + (off), (u64)(v))
 memset(dhl_wire, 0, sizeof(dhl_wire)); memcpy(dhl_wire, DP_MAGIC, 8);
 D32(DP_VERSION_OFF, DP_VERSION); D32(DP_SIZE, DP_BYTES); D32(DP_ENABLED, 1);
 D32(DP_PREPARED, dhl.prepared); D32(DP_ATTEMPTED, dhl.attempted);
 D32(DP_ADMITTED, dhl.admitted); D32(DP_PHASE, dhl.phase);
 D32(DP_ERROR, dhl.error); D32(DP_PREPARE_ERROR, dhl.prepare_error);
 D32(DP_CLEANUP_ERROR, dhl.cleanup_error); D32(DP_ENVIRONMENT_ERROR, dhl.environment_error);
 D64(DP_PREPARE_START, dhl.prepare_start); D64(DP_START, dhl.start);
 D64(DP_END, dhl.end); D64(DP_DEADLINE, dhl.deadline);
 D64(DP_CLEANUP_START, dhl.cleanup_start); D64(DP_CLEANUP_DEADLINE, dhl.cleanup_deadline);
 D64(DP_EVENT_START, dhl.event_start); D64(DP_EVENT_LAST_SUCCESS, dhl.event_last);
 D64(DP_EVENT_FAULT_END, dhl.event_end); D64(DP_INSTANCE, dhl.instance);
 D32(DP_READY_ERROR, dhl.saved_error); D32(DP_READY_STOP, dhl.saved_stop);
 D32(DP_READY_COUNT, dhl.saved_count); D32(DP_READY_PENDING, dhl.saved_pending);
 D32(DP_READY_RX, dhl.saved_rx); D32(DP_READY_TX, dhl.saved_tx);
 D32(DP_FS_COUNT, fs_count); D32(DP_FS_PHASE, nv_hs2 ? 2U : 0U);
 D32(DP_POST_ACK, post_ack.verified); D32(DP_RANDOM_ATTEMPTED, dhl.random_attempted);
 D32(DP_TOKEN, dhl_core.token); memcpy(dhl_wire + DP_NONCE, dhl_core.nonce, 16);
 D32(DP_CORE_STATE, dhl_core.state);
 for (i = 0; i < DP_CORE_WORDS; ++i) D32(DP_CORE + 4 * i, core[i]);
 D32(DP_NOTIFY + DP_N_INTENT, dhl.notify.intent);
 D32(DP_NOTIFY + DP_N_COMPLETED, dhl.notify.completed);
 D32(DP_NOTIFY + DP_N_ERROR, dhl.notify.error);
 D32(DP_NOTIFY + DP_N_ATTEMPTED, dhl.notify.attempted);
 D64(DP_NOTIFY + DP_N_BEGIN, dhl.notify.begin); D64(DP_NOTIFY + DP_N_END, dhl.notify.end);
 D32(DP_NOTIFY + DP_N_BUSY_BEFORE, dhl.notify.busy_before);
 D32(DP_NOTIFY + DP_N_PENDING_BEFORE, dhl.notify.pending_before);
 D32(DP_NOTIFY + DP_N_BUSY_MIDDLE, dhl.notify.busy_middle);
 D32(DP_NOTIFY + DP_N_PENDING_MIDDLE, dhl.notify.pending_middle);
 D32(DP_NOTIFY + DP_N_BUSY_AFTER, dhl.notify.busy_after);
 D32(DP_NOTIFY + DP_N_PENDING_AFTER, dhl.notify.pending_after);
 D32(DP_NOTIFY + DP_N_VALID, dhl.notify.valid);
 D64(DP_NOTIFY + DP_N_BUSY_WRITE_TIME, dhl.notify.busy_time);
 D64(DP_NOTIFY + DP_N_TRIGGER_WRITE_TIME, dhl.notify.trigger_time);
 D32(DP_NOTIFY + DP_N_CHANNEL, 7); D32(DP_NOTIFY + DP_N_MASK, DHL_CCB_MASK);
 for (i = 0; i < PEER_MAX_POLLS; ++i) {
  u32 off = DP_POLLS + i * DP_POLL_STRIDE;
  D32(off + DP_P_ATTEMPTED, dhl.poll[i].attempted);
  D32(off + DP_P_RETURN, dhl.poll[i].result);
  D64(off + DP_P_BEGIN, dhl.poll[i].begin); D64(off + DP_P_END, dhl.poll[i].end);
 }
 D32(DP_GUARD_CALLS, dhl.guards); D32(DP_FIRST_GUARD_ERROR, dhl.first_guard_error);
 D64(DP_FIRST_GUARD_TIME, dhl.first_guard_time); D64(DP_LAST_GUARD_TIME, dhl.last_guard_time);
 D32(DP_INITIAL_IRQ, dhl.initial_irq); D32(DP_LAST_IRQ, dhl.last_irq);
 D32(DP_LAST_PENDING, dhl.last_pending); D32(DP_LAST_BUSY, dhl.last_busy);
 D32(DP_BOUNDARY_ATTEMPTS, dhl.boundary_attempts);
 D32(DP_BOUNDARY_COMPLETED, dhl.boundary_completed);
 D32(DP_CAPABILITY_ACQUIRED, dhl.cap_acquired); D32(DP_RESOURCE_MODE, 1);
 D64(DP_CONTROL_PHYS, a22x_mem.ccb_ctrl_ap); D64(DP_DL_PHYS, a22x_mem.ccb_data_ap + 0x10000ULL);
 D64(DP_UL_PHYS, a22x_mem.ccb_data_ap + 0x37080ULL); D32(DP_CONTROL_BYTES, PEER_CONTROL_BYTES);
 D32(DP_DL_BYTES, PEER_DL_BYTES); D32(DP_UL_BYTES, PEER_UL_BYTES);
 D64(DP_OPERATION_BUDGET_NS, DHL_RUN_NS); D64(DP_CLEANUP_BUDGET_NS, DHL_CLEANUP_NS);
 D32(DP_CAPABILITY_RELEASED, dhl.cap_released); D32(DP_CAPABILITY_RELEASE_ERROR, 0);
 D32(DP_CONTROL_RESOURCE_OWNED, ccb_diag.resource_owned);
 D32(DP_SAFE_MAPPING_CONTRACT, dhl.cap_acquired);
 D32(DP_PROVIDER_GENERATION, dhl_cap.generation); D32(DP_PROVIDER_ABI, dhl_cap.abi);
 D32(DP_PROVIDER_BANK_BASE, dhl_cap.bank_base); D32(DP_PROVIDER_BANK_SIZE, dhl_cap.bank_size);
 /* Collector must wait for COMPLETE; this is CPU-only, never a live MMIO fop. */
 smp_wmb(); D32(DP_COMPLETE, dhl.complete);
#undef D32
#undef D64
}

static void dhl_peer_release_maps(void)
{
 if (!dhl_peer_enable) return;
 if (dhl_secure) { iounmap(dhl_secure); dhl_secure = NULL; }
 of_node_put(dhl_node); dhl_node = NULL;
 if (dhl_access) {
  a22x_owner_put(a22x_ccci_cycle_ccb_access); dhl_access = NULL;
  dhl.cap_released = true;
 }
}

static int dhl_irq_guard(void)
{
 unsigned int i; u32 pattern = 0; bool masked, active, pending_irq; int ret;
 for (i = 0; i < 3; ++i) {
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_MASKED, &masked); if (ret) return ret;
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_ACTIVE, &active); if (ret) return ret;
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_PENDING, &pending_irq); if (ret) return ret;
  if (!masked || active) return -EBUSY;
  if (pending_irq) pattern |= 1U << i;
 }
 dhl.last_irq = pattern;
 if (!dhl.irq_seen) { dhl.initial_irq = pattern; dhl.irq_seen = true; }
 return ((pattern ^ dhl.initial_irq) & 1U) ? -EIO : 0;
}

static int dhl_guard(void *unused, enum peer_operation op)
{
 int ret = 0; u64 now = ktime_get_ns(); bool cleanup = op == PEER_OP_DETACH;
 (void)unused; lockdep_assert_held(&post_lock); ++dhl.guards; dhl.last_guard_time = now;
 if (dhl.environment_error) { ret = dhl.environment_error; goto out; }
 if (now < dhl.start || now >= (cleanup ? dhl.cleanup_deadline : dhl.deadline)) {
  ret = -ETIMEDOUT; goto out;
 }
 if (!dhl_peer_enable || pcmon_capture_enable || !dhl.passive_valid || !dhl_access ||
     !dhl.cap_acquired || dhl.cap_released || !dhl_node || !dhl_secure ||
     !cycle_managed || !cycle_owned || !cycle_claim_fn || !cycle_release_fn ||
     !ccif_map || !runtime_map || !debug_map || !ccb_diag.map || !ccb_diag.resource_owned ||
     !ccb_diag.owned || !ccb_diag.finalized || ccb_diag.begin_error || ccb_diag.tx.error ||
     ccb_diag.node || ccb_diag.io || ccb_diag.guard_device || !ready_started || !ready_finished ||
     !rt_loaded || !post_finished || post_result || !post_ack.verified || result ||
     strcmp(stage, "hs2") || !nv_hs2 ||
     ready_error != dhl.saved_error || ready_count != dhl.saved_count ||
     ready_stop != dhl.saved_stop || ready_pending != dhl.saved_pending ||
     ready_rx != dhl.saved_rx || ready_tx != dhl.saved_tx ||
     get_unaligned_le64(terminal_fault_wire + 32) != dhl.event_start ||
     get_unaligned_le64(terminal_fault_wire + 40) != dhl.event_last ||
     get_unaligned_le64(terminal_fault_wire + 64) != dhl.event_end) {
  ret = -EPROTO; goto unsafe;
 }
 ret = dhl_access(dhl_cap.generation, ACCB_CHECK, 0, 0, NULL, 0); if (ret) goto unsafe;
 ret = guard_device(dhl_node); if (ret) goto unsafe;
 ret = dhl_irq_guard(); if (ret) goto unsafe;
 if (readl(dhl_secure) != a22x_mem.nc_secure_md || readl(dhl_secure + 4) != a22x_mem.nc_secure_size ||
     readl(ccif_map + 0x2f8) != FC_MD_BASE || readl(ccif_map + 0x2fc) != FC_MDSS_SIZE) {
  ret = -EPROTO; goto unsafe;
 }
 dhl.last_pending = readl(ccif_map + 0x10); dhl.last_busy = readl(ccif_map + 4);
 /* CCB reply may add bit7. Mutable low data/control bits are not an epoch.
  * Cleanup can restore only our tails even if the exception phase advanced. */
 if (!cleanup && (dhl.last_pending & ~0x1ffU) != DHL_EE_INIT) { ret = -EPROTO; goto out; }
 now = ktime_get_ns(); dhl.last_guard_time = now;
 if (now < dhl.start || now >= (cleanup ? dhl.cleanup_deadline : dhl.deadline)) {
  ret = -ETIMEDOUT; goto out;
 }
 return 0;
unsafe:
 dhl_error(ret, true);
out:
 if (!dhl.first_guard_error) { dhl.first_guard_error = ret; dhl.first_guard_time = now; }
 return dhl_error(ret, false);
}

static int dhl_boundary(enum peer_operation op, u32 bit)
{
 int ret; dhl.boundary_attempts |= bit;
 ret = dhl_guard(NULL, op); if (ret) return ret;
 rmb(); memcpy_fromio(dhl_runtime, runtime_map, sizeof(dhl_runtime)); rmb();
 if (memcmp(dhl_runtime, ap, sizeof(dhl_runtime))) return dhl_error(-ESTALE, true);
 ret = dhl_guard(NULL, op); if (!ret) dhl.boundary_completed |= bit;
 return ret;
}

static bool dhl_control_word(u32 off)
{ return !(off & 3U) && ((off >= 64 && off <= 92) || (off >= 160 && off <= 188)); }
static int dhl_read32(void *unused, enum peer_area area, u32 off, u32 *out)
{
 (void)unused;
 if (area != PEER_CONTROL || !out || !dhl_control_word(off)) return dhl_error(-ERANGE, false);
 *out = readl(ccb_diag.map + off); return 0;
}
static int dhl_write32(void *unused, enum peer_area area, u32 off, u32 value)
{
 u32 page = dhl_core.receipt.ul_page, rem = off % 1024U; int ret;
 (void)unused;
 if (area == PEER_CONTROL) {
  if ((off == 92 || off == 188) && (value == 0x1100ffee || value == 0xeeff0011)) {
   writel(value, ccb_diag.map + off); return 0;
  }
  if (((off == 72 || off == 76) && value < 6) ||
      ((off == 164 || off == 176) && value < 32)) {
   writel(value, ccb_diag.map + off); return 0;
  }
  return dhl_error(-ERANGE, false);
 }
 if (area != PEER_UL || page >= 32 || off >= PEER_UL_BYTES || off / 1024U != page ||
     !((rem == 0 && (value == 0x11111111 || value == 0x22222222)) ||
       (rem == 4 && (value == 0 || value == 60)))) return dhl_error(-ERANGE, false);
 ret = dhl_access(dhl_cap.generation, ACCB_WRITE32, 2, off, &value, 4);
 return ret ? dhl_error(ret, false) : 0;
}
static int dhl_copy_from(void *unused, enum peer_area area, u32 off, unsigned char *out, u32 bytes)
{
 u32 page = dhl_core.dl_read, rem = off % 20480U; int ret;
 (void)unused;
 if (area != PEER_DL || !out || page >= 6 || off >= PEER_DL_BYTES ||
     off / 20480U != page || !((rem == 0 && bytes == 8) || (rem == 8 && bytes == 40) ||
     (rem == 56 && bytes == 4) || (rem == 60 && bytes == 16))) return dhl_error(-ERANGE, false);
 ret = dhl_access(dhl_cap.generation, ACCB_COPY_FROM, 1, off, out, bytes);
 return ret ? dhl_error(ret, false) : 0;
}
static int dhl_copy_to(void *unused, enum peer_area area, u32 off, const unsigned char *in, u32 bytes)
{
 unsigned char expected[60]; u32 page = dhl_core.receipt.ul_page; int ret;
 (void)unused; peer_request(expected, dhl_core.token, dhl_core.nonce);
 if (area != PEER_UL || !in || bytes != 60 || page >= 32 || off != page * 1024 + 8 ||
     memcmp(in, expected, 60)) return dhl_error(-ERANGE, false);
 ret = dhl_access(dhl_cap.generation, ACCB_COPY_TO, 2, off, expected, 60);
 return ret ? dhl_error(ret, false) : 0;
}
static int dhl_barrier(void *unused) { (void)unused; mb(); return 0; }

static int dhl_notify(void *unused)
{
 int ret; (void)unused;
 if (dhl.notify.attempted) return dhl_error(-EALREADY, false);
 dhl.notify.attempted = 1; dhl.notify.begin = ktime_get_ns();
 ret = dhl_guard(NULL, PEER_OP_SEND); if (ret) goto out;
 dhl.notify.busy_before = readl(ccif_map + 4);
 dhl.notify.pending_before = readl(ccif_map + 0x10); dhl.notify.valid |= 1;
 if (dhl.notify.busy_before & DHL_CCB_MASK) { ret = -EBUSY; goto out; }
 dhl.notify.intent |= 1; dhl.notify.busy_time = ktime_get_ns();
 wmb(); writel(DHL_CCB_MASK, ccif_map + 4); mb(); dhl.notify.completed |= 1;
 ret = dhl_guard(NULL, PEER_OP_SEND); if (ret) goto out;
 dhl.notify.busy_middle = readl(ccif_map + 4);
 dhl.notify.pending_middle = readl(ccif_map + 0x10); dhl.notify.valid |= 2;
 if (!(dhl.notify.busy_middle & DHL_CCB_MASK)) { ret = -ESTALE; goto out; }
 dhl.notify.intent |= 2; dhl.notify.trigger_time = ktime_get_ns();
 wmb(); writel(7, ccif_map + 0x0c); mb(); dhl.notify.completed |= 2;
 ret = dhl_guard(NULL, PEER_OP_SEND); if (ret) goto out;
 dhl.notify.busy_after = readl(ccif_map + 4);
 dhl.notify.pending_after = readl(ccif_map + 0x10); dhl.notify.valid |= 4;
out:
 dhl.notify.error = ret; dhl.notify.end = ktime_get_ns();
 return ret ? dhl_error(ret, false) : 0;
}
static const struct peer_io dhl_io = {
 NULL, dhl_guard, dhl_read32, dhl_write32, dhl_copy_from, dhl_copy_to, dhl_barrier, dhl_notify
};

static int dhl_peer_prepare(void)
{
 struct dentry *entry; int ret;
 if (!dhl_peer_enable) return 0;
 lockdep_assert_held(&post_lock);
 if (dhl.prepare_attempted) return -EALREADY;
 dhl.prepare_attempted = true; dhl.phase = DP_PREPARING;
 dhl.prepare_start = dhl.instance = ktime_get_ns();
 entry = debugfs_create_blob("terminal-dhl-peer", 0400, root, &dhl_blob);
 if (IS_ERR_OR_NULL(entry)) { ret = entry ? PTR_ERR(entry) : -ENOMEM; goto fail; }
 if (pcmon_capture_enable || !cycle_managed || !cycle_owned || !cycle_claim_fn || !cycle_release_fn ||
     !ccb_diag.finalized || !ccb_diag.owned || !ccb_diag.map || !ccb_diag.resource_owned ||
     ccb_diag.begin_error || ccb_diag.tx.error || ccb_diag.node || ccb_diag.io ||
     ccb_diag.guard_device || !post_finished || post_result || !post_ack.verified ||
     result || strcmp(stage, "hs2") || !nv_hs2 ||
     ready_started || !rt_loaded) { ret = -EPROTO; goto fail; }
 dhl_node = of_find_compatible_node(NULL, NULL, "mediatek,mddriver");
 if (!dhl_node) { ret = -ENODEV; goto fail; }
 ret = guard_device(dhl_node); if (ret) goto fail;
 dhl_access = a22x_owner_get(a22x_ccci_cycle_ccb_access);
 if (!dhl_access) { ret = -EOPNOTSUPP; goto fail; }
 ret = dhl_access(0, ACCB_QUERY, 0, 0, &dhl_cap, sizeof(dhl_cap)); if (ret) goto fail;
 if (dhl_cap.abi != A22X_CCB_ABI || !dhl_cap.generation ||
     dhl_cap.bank_base != a22x_mem.ccb_data_ap || dhl_cap.bank_size != a22x_mem.ccb_data_size) {
  ret = -EPROTO; goto fail;
 }
 ret = dhl_access(dhl_cap.generation, ACCB_CHECK, 0, 0, NULL, 0); if (ret) goto fail;
 dhl.cap_acquired = true;
 /* Only the established read-only NC secure pair gets a new mapping. Data
  * access uses the owner's retained whole-bank mapping and generation check. */
 dhl_secure = ioremap(A22X_SECURE_PAIR, 8);
 if (!dhl_secure) { ret = -ENOMEM; goto fail; }
 dhl.prepared = true; dhl.phase = DP_PREPARED_PHASE; dhl_encode(); return 0;
fail:
 dhl.prepare_error = ret; dhl_error(ret, false); dhl_peer_release_maps();
 dhl_encode(); return ret;
}

static int dhl_passive_admission(void)
{
 const u8 *f = terminal_fault_wire;
 if (!ready_started || !ready_finished || !ready_count || ready_stop ||
     (ready_error != -EIO && ready_error != -EPROTO) ||
     (ready_error == -EPROTO && (ready_pending & ~0x17fU) != DHL_EE_INIT) ||
     memcmp(f, "A22XTF01", 8) || fc_get32(f + 8) != 1 || fc_get32(f + 12) != FC_SIZE ||
     fc_get32(f + 16) != FC_HEADER || fc_get32(f + 20) != 1 || fc_get32(f + 24) != 1 ||
     fc_get32(f + 28) || fc_get32(f + 152) != (FC_FULL_EQUAL | FC_MDSS_EQUAL) ||
     (int)fc_get32(f + 104) != ready_error || fc_get32(f + 108) != ready_stop ||
     fc_get32(f + 112) != ready_count || fc_get32(f + 116) != ready_pending ||
     fc_get32(f + 180) != ready_rx || fc_get32(f + 184) != ready_tx ||
     fc_get32(f + 136) != FC_MD_BASE || fc_get32(f + 140) != FC_MDSS_SIZE ||
     fc_get32(f + 144) != FC_MD_BASE || fc_get32(f + 148) != FC_MDSS_SIZE ||
     !dhl.event_start || !dhl.event_last || dhl.event_last < dhl.event_start ||
     dhl.event_end < dhl.event_last || dhl.event_end > dhl.start) return -EPROTO;
 return 0;
}

static void dhl_peer_after_fault(void)
{
 unsigned char random[20], request[60]; unsigned int i; bool any = false; int ret;
 if (!dhl_peer_enable) return;
 lockdep_assert_held(&post_lock);
 if (dhl.attempted) return;
 dhl.attempted = true; dhl.phase = DP_ADMISSION;
 dhl.start = ktime_get_ns(); dhl.deadline = dhl.start + DHL_RUN_NS;
 dhl.saved_error = ready_error; dhl.saved_count = ready_count; dhl.saved_stop = ready_stop;
 dhl.saved_pending = ready_pending; dhl.saved_rx = ready_rx; dhl.saved_tx = ready_tx;
 dhl.event_start = get_unaligned_le64(terminal_fault_wire + 32);
 dhl.event_last = get_unaligned_le64(terminal_fault_wire + 40);
 dhl.event_end = get_unaligned_le64(terminal_fault_wire + 64);
 if (!dhl.prepared || dhl.prepare_error) { dhl_error(dhl.prepare_error ?: -ENODEV, false); goto finish; }
 ret = dhl_passive_admission(); if (ret) { dhl_error(ret, false); goto finish; }
 dhl.passive_valid = true;
 ret = dhl_boundary(PEER_OP_ATTACH, 1U); if (ret) goto finish;
 dhl.admitted = true;
 dhl.random_attempted = true; get_random_bytes(random, sizeof(random));
 for (i = 0; i < 16; ++i) any |= random[i] != 0;
 if (!any || !get_unaligned_le32(random + 16)) { dhl_error(-ENODATA, false); goto clear_random; }
 ret = peer_init(&dhl_core, &dhl_io, get_unaligned_le32(random + 16), random);
 if (ret) { dhl_error(ret, false); goto clear_random; }
 memzero_explicit(random, sizeof(random)); dhl.phase = DP_RUNNING;
 dhl.attach_return = peer_attach(&dhl_core);
 if (dhl.attach_return) { dhl_error(dhl.attach_return, false); goto cleanup; }
 ret = dhl_boundary(PEER_OP_SEND, 2U); if (ret) goto cleanup;
 peer_request(request, dhl_core.token, dhl_core.nonce);
 dhl.send_return = peer_send(&dhl_core, request); memzero_explicit(request, sizeof(request));
 if (dhl.send_return) { dhl_error(dhl.send_return, false); goto cleanup; }
 for (i = 0; i < PEER_MAX_POLLS; ++i) {
  ret = dhl_boundary(PEER_OP_POLL, 1U << (i + 2)); if (ret) break;
  dhl.poll[i].attempted = 1; dhl.poll[i].begin = ktime_get_ns();
  ret = peer_poll(&dhl_core); dhl.poll[i].result = ret; dhl.poll[i].end = ktime_get_ns();
  if (ret == PEER_REPLY) break;
  if (ret != PEER_AGAIN) { dhl_error(ret, false); break; }
  /* Leave exception callbacks time to run; publication/notify are not repeated.
   * The next per-IO guard still enforces the independent 500 ms deadline. */
  if (i + 1 < PEER_MAX_POLLS) usleep_range(10000, 12000);
 }
 if (!dhl_core.receipt.reply_collected && !dhl.error) dhl_error(-ENODATA, false);
cleanup:
 dhl.phase = DP_CLEANUP; dhl.cleanup_start = ktime_get_ns();
 dhl.cleanup_deadline = dhl.cleanup_start + DHL_CLEANUP_NS;
 ret = dhl_boundary(PEER_OP_DETACH, 1U << 10);
 /* Consume the core's sole cleanup attempt even when its guard will reject
  * it. A failed boundary is sticky and cannot be bypassed by this call. */
 dhl.detach_return = peer_detach(&dhl_core);
 if (!ret) ret = dhl.detach_return;
 if (ret) { dhl.cleanup_error = ret; dhl_error(ret, false); }
 goto finish;
clear_random:
 memzero_explicit(random, sizeof(random));
finish:
 dhl.end = ktime_get_ns(); dhl.complete = true; dhl.phase = DP_FINISHED;
 dhl_peer_release_maps(); dhl_encode();
}
