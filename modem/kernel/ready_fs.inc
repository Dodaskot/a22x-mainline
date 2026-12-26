/* SPDX-License-Identifier: GPL-2.0-only */
static u32 spn_ready_mask(void);
static u32 nrn_ready_mask(void);
#define A22X_READY_CCIF_MASK() (spn_ready_mask() | nrn_ready_mask())

static u32 ready_started, ready_finished, ready_count, ready_stop, ready_pending;
static int ready_error;
static u64 ready_elapsed, ready_dropped;
static u32 rt_loaded, rt_frames, rt_sequence;
static u32 ready_next_size, ready_rx, ready_tx;
static u8 ready_next[4096];
static struct debugfs_blob_wrapper ready_next_blob = {.data = ready_next, .size = sizeof(ready_next)};

#include "terminal_runtime.inc"
#include "pcmon_runtime.inc"
#include "dhl_peer_runtime.inc"
#include "seq_profile.h"
#include "spn_runtime.inc"
#include "nrn_runtime.inc"
#include "seq_runtime.inc"
#include "q1_runtime.inc"
static void dpm_poll(void);
#include "system0_runtime.inc"
#include "ccism0_runtime.inc"
#include "busmon_runtime.inc"
#include "service_timing_runtime.inc"

static int ready_status_show(struct seq_file *m, void *unused)
{
 (void)unused;
 seq_printf(m, "started=%u finished=%u result=%d count=%u stop=%u next_size=%u rx=%u tx=%u pending=0x%x elapsed_ns=%llu\n",
  ready_started, ready_finished, ready_error, ready_count, ready_stop,
  ready_next_size, ready_rx, ready_tx, ready_pending, ready_elapsed);
 return 0;
}
static int ready_open(struct inode *i, struct file *f)
{
 return single_open(f, ready_status_show, i->i_private);
}

static bool session_stop;
static void md_idle(u32 fs_rx);
static bool aud_tick(u64 now);
static void md_pause(u32 us);

static int ready_execute_locked(void)
{
 u64 start;
 int ret = 0, svc_diagnostic = 0;
 u32 rx, tx;

 if (ready_started) { ret = -EALREADY; goto out; }
 if (!rt_loaded || !post_finished || post_result || !post_ack.verified ||
     result || strcmp(stage, "hs2") || !cycle_owned || !nv_hs2 || !nv_general) {
  ret = -EPROTO;
  goto out;
 }
 ret = svc_st_prepare(); if (ret) goto out;
 ret = busmon_prepare(); if (ret) goto out;
 ret = svc_timing_enabled() ? (svc_terminal_armed ? 0 : -EPROTO) : terminal_prepare(); if (ret) goto out;
 ret = pcmon_prepare(); if (ret) goto out;
 ret = dhl_peer_prepare(); if (ret) goto out;
 ret = q1_prepare(); if (ret) goto out;
 ret = system0_prepare(); if (ret) goto out;
 ret = seq_peer_prepare(); if (ret) goto out;
 terminal_last_success = 0;
 rx = nv_rx;
 tx = nv_tx;
 ready_started = 1;
 start = ktime_get_ns();
 svc_diagnostic = svc_st_begin(start);
 if (!svc_diagnostic) ret = seq_peer_begin(start);

 while (!ret && !svc_diagnostic && !READ_ONCE(session_stop) && !fatal_signal_pending(current)) {
  struct a22x_rx_result decoded;

  if (svc_st_tick()) break;
  ret = fault_check(NULL); if (ret) { svc_st_check_failure(ret); break; }
  ret = system0_tick(); if (ret) break;
  ccism0_tick();
  ret = seq_peer_tick(); if (ret) break;
  if (svc_st_q1_begin()) break;
  dpm_poll();
  ret = q1_tick(); svc_diagnostic = svc_st_q1_end(ret); if (ret || svc_diagnostic) break;
  ready_pending = readl(ccif_map + 16);
  if (ready_pending & ~A22X_READY_CCIF_MASK()) { ret = -EPROTO; break; }
  rmb();
  memcpy_fromio(snapshot, rings_map + A22X_FS_RING_OFFSET, A22X_RING_SIZE(A22X_FS_RING));
  if (get_unaligned_le32(snapshot + 8) != rx || get_unaligned_le32(snapshot + 24) != tx) {
   ret = -EPROTO;
   break;
  }
  ret = a22x_ring_rx_peek(snapshot, A22X_RING_SIZE(A22X_FS_RING), A22X_RING_RX(A22X_FS_RING), A22X_RING_TX(A22X_FS_RING), ready_next, sizeof(ready_next), &decoded);
  if (ret == -EAGAIN) { ret = 0; md_idle(rx); continue; }
  if (ret) break;
  ready_next_size = decoded.packet_size;
  ret = nv_fs_step(ready_next, ready_next_size, rx, decoded.next_read);
  /* the modem reads files slowly now; the sound of a call does not wait for that */
  if (ret > 0) { ret = 0; aud_tick(ktime_get_ns()); md_pause(200); continue; }
  if (ret) break;
  rx = nv_rx;
  tx = nv_tx;
  ready_count++;
  terminal_last_success = ktime_get_ns();
  ready_next_size = 0;
  memset(ready_next, 0, sizeof(ready_next));
 }

 svc_diagnostic = svc_st_finish(ret);
 ready_rx = readl(rings_map + A22X_FS_RING_OFFSET + 8);
 ready_tx = readl(rings_map + A22X_FS_RING_OFFSET + 24);
 terminal_fault_capture(start, terminal_last_success, ret, ready_stop, ready_count, ready_pending, ready_rx, ready_tx);
 pcmon_after_fault(start, terminal_last_success, ret, ready_stop, ready_count);
 busmon_after_fault(start, terminal_last_success, ret, ready_stop, ready_count);
 {
  int capture_result = tp_capture(&terminal_io, terminal_wire, sizeof(terminal_wire), start, terminal_last_success);
  if (!capture_result) sim_card_terminal();
  if (!ret && capture_result) ret = capture_result;
 }
 {
  int timing_emit = svc_st_emit();
  if (!svc_diagnostic && timing_emit) svc_diagnostic = timing_emit;
 }
 if (!ret && svc_diagnostic) ret = svc_diagnostic;
 ready_elapsed = ktime_get_ns() - start;
 ready_error = ret;
 ready_finished = 1;
 capture_debug(1);
 capture_debug(2);
 seq_peer_finish();
 dhl_peer_after_fault();
out:
 c26_end();
 c28_end();
 return ret;
}

static ssize_t ready_write(struct file *f, const char __user *input, size_t size, loff_t *pos)
{
 char command[2];
 int ret = 0;

 (void)f; (void)pos;
 if (svc_timing_enabled()) return -EBUSY;
 if (size != 2 || copy_from_user(command, input, 2) || memcmp(command, "1\n", 2))
  return -EINVAL;
 if (!mutex_trylock(&post_lock)) return -EBUSY;
 ret = ready_execute_locked();
 mutex_unlock(&post_lock);
 return ret ? ret : size;
}

static const struct file_operations ready_fops = {
 .owner = THIS_MODULE,
 .open = ready_open,
 .read = seq_read,
 .llseek = seq_lseek,
 .release = single_release,
 .write = ready_write,
};
