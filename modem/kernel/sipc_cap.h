/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_SIPC_CAP_H
#define A22X_SIPC_CAP_H

/* Single owner of AP IPC0 during this READY session. No user port writes
 * and no pre-READY IPC0 transmissions exist in this probe. CCCI OUT starts
 * at zero on each logical channel; it is unrelated to the RPC sequence. */
#define Q1_CAP_GET 20U
#define Q1_CAP_RSP 21U
#define Q1_IPC1_CAP_GET 32U
#define Q1_IPC1_CAP_RSP 33U
#define Q1_CAP_REQUEST_SIZE 28U
#define Q1_APPS_GET 24U
#define Q1_APPS_REQUEST_SIZE 23U
enum q1_cap_phase { Q1_CAP_IDLE, Q1_CAP_WAIT, Q1_CAP_DONE, Q1_CAP_RESTARTED };
struct q1_cap_state {
 u32 tx_next, master_next, outstanding_master;
 u32 owner_epoch; /* Incremented only by the committed primary power/reset owner. */
 u32 rx_last[2], rx_seen[2];
 u32 apps_issued, apps_master, apps_floor, apps_attempted;
 u32 atr_issued,atr_attempted,atr_master,atr_floor;
 /* IPC1 has no earlier transmitter in this build. Its one outstanding GET
  * owns master/CCCI zero independently of IPC0 and stops after reboot. */
 enum q1_cap_phase ipc1_phase;
 enum q1_cap_phase phase;
};

/* A rejected or unsupported frame updates neither the counters nor ownership.
 * Mirror the vendor check_rx_seq_num zero exception and don't assert the MD
 * on a gap. A nonasserting packet still updates the last RX sequence at commit. */
static int q1_cap_rx_seq_ok(const struct q1_cap_state *cap, u32 channel_word)
{
 u32 slot = (channel_word & 0xffff) == 195;
 u32 last = cap->rx_seen[slot] ? cap->rx_last[slot] : 0x7fff;
 u32 seq = (channel_word >> 16) & 0x7fff;
 return !(channel_word & 0x80000000U) || !last || ((seq - last) & 0x7fff) == 1;
}

static int q1_cap_plan(const struct q1_cap_state *cap, const u8 *p, u32 n, u8 *out)
{
 static const u8 power_up[] = {7, 0, 0xff, 0xff, 1, 1, 3};
 u32 word = q1_u32(p + 8);
 u32 slot = (word & 0xffff) == 195;
 if ((word & 0xffff) != 193 && !slot)
  return -EOPNOTSUPP;
 if (q1_u32(p) || q1_u32(p + 4) != n || q1_u32(p + 12))
  return -EPROTO;
 if (n == 23 && !memcmp(p + 16, power_up, sizeof(power_up))) {
  if (!q1_cap_rx_seq_ok(cap, word))
   return -EPROTO;
  if ((slot ? cap->ipc1_phase : cap->phase) != Q1_CAP_IDLE)
   return 3;
  memset(out, 0, Q1_CAP_REQUEST_SIZE);
  q1_put(out + 4, Q1_CAP_REQUEST_SIZE);
  q1_put(out + 8, 0x80000000U | ((slot ? 0U : (cap->tx_next & 0x7fff)) << 16) | (slot ? 196U : 194U));
  out[16] = 12;                         /* SIPC length LE16 */
  out[18] = slot ? 0 : (u8)cap->master_next;        /* AP mseq; aseq is zero on GET */
  out[20] = 0x0f; out[21] = 0x3a;       /* IpcTxCfgGetModemCapability */
  out[22] = 2; out[23] = slot ? 2 : 1;              /* GET, selector 1, u32 argument 0 */
  return slot ? Q1_IPC1_CAP_GET : Q1_CAP_GET;
 }
 if (slot) {
  /* All seven healthy captures returned a 68-byte SIPC message on IPC1.
   * Check its envelope and owner without copying the capability vector out. */
  if (cap->ipc1_phase != Q1_CAP_WAIT || n != 84 || p[16] != 68 || p[17] ||
      p[19] != 0 || p[20] != 0x0f || p[21] != 0x3a || p[22] != 2 || p[23] != 2)
   return -EOPNOTSUPP;
  if (!q1_cap_rx_seq_ok(cap, word)) return -EPROTO;
  return Q1_IPC1_CAP_RSP;
 }
 if (n != 29 || p[16] != 13 || p[17] || p[20] != 0x0f ||
     p[21] != 0x3a || p[22] != 2 || p[23] != 1)
  return -EOPNOTSUPP;
 if (cap->phase != Q1_CAP_WAIT || p[19] != cap->outstanding_master)
  return -EOPNOTSUPP;
 if (!q1_cap_rx_seq_ok(cap, word))
  return -EPROTO;
 /* The remaining five payload bytes and MD mseq are returned by the modem.
  * They are retained verbatim in ready-q1; none is a card-status field. */
 return Q1_CAP_RSP;
}

static void q1_cap_committed(struct q1_cap_state *cap, u32 kind, const u8 *p)
{
 u32 word = q1_u32(p + 8);
 u32 slot = (word & 0xffff) == 195;
 if ((word & 0xffff) != 193 && !slot)
  return;
 if (!slot && (kind==Q1_CAP_GET || kind==3 ||
     (kind==26 && p[20]==5 && p[21]==1 && p[22]==3 && p[23]==128)))
  cap->owner_epoch++;
 cap->rx_seen[slot] = 1;
 cap->rx_last[slot] = (word >> 16) & 0x7fff;
 if (slot) {
  if (kind == Q1_IPC1_CAP_GET)
   cap->ipc1_phase = Q1_CAP_WAIT;
  else if (kind == Q1_IPC1_CAP_RSP)
   cap->ipc1_phase = Q1_CAP_DONE;
  else if (kind == 3 && cap->ipc1_phase != Q1_CAP_IDLE)
   cap->ipc1_phase = Q1_CAP_RESTARTED;
  return;
 }
 if (kind == 3 && cap->phase != Q1_CAP_IDLE)
  cap->phase = Q1_CAP_RESTARTED;
 if (kind == Q1_CAP_GET) {
  cap->outstanding_master = cap->master_next;
  cap->master_next = (cap->master_next + 1) & 0xff;
  cap->tx_next = (cap->tx_next + 1) & 0x7fff;
  cap->phase = Q1_CAP_WAIT;
 } else if (kind == Q1_CAP_RSP) {
  cap->phase = Q1_CAP_DONE;
 }
}
#endif
