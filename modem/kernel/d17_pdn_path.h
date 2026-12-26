/* SPDX-License-Identifier: GPL-2.0-only */
/* Optional local observer. No data settings, addresses, selectors, subscriber
 * identities, traffic, packet bytes or modem command sequence numbers stored.
 * A stamp records the last local occurrence of a shape. No stamp is a grant. */
#ifndef A22X_D17_PDN_PATH_H
#define A22X_D17_PDN_PATH_H

enum d17d_type {
 D17D_OFFER, D17D_LOCAL, D17D_CFG1, D17D_CFG3, D17D_CFGX,
 D17D_UP1, D17D_DOWN1, D17D_STATUS1, D17D_STATUS3, D17D_STATUSX,
 D17D_UNKNOWN, D17D_TYPES
};
enum d17d_mapping {
 D17D_MAIN_NORMAL, D17D_MAIN_IMS, D17D_OTHER_NORMAL, D17D_OTHER_IMS,
 D17D_MAP_UNKNOWN, D17D_MAP_TYPES
};
struct d17d_path {
 u64 ordinal, stamp[2][D17D_TYPES], map[D17D_MAP_TYPES];
 u32 lost;
};
static struct d17d_path d17d;
static DEFINE_SPINLOCK(d17d_lock);

/* Only counters and ordinals of committed local events. These fields
 * are independent of device addresses, credentials and packet contents. */
struct d17e_detail {
 u64 tx[2][3], mapping[7][2];
};
static struct d17e_detail d17e;

static void d17d_pair(u64 *field, u64 *detail)
{
 spin_lock(&d17d_lock);
 if (!field || d17d.ordinal >= ~0ULL - 1)
  d17d.lost = 1;
 else if (!d17d.lost) {
  *field = ++d17d.ordinal;
  if (detail)
   *detail = *field;
 }
 spin_unlock(&d17d_lock);
}
static void d17d_mark(u64 *field)
{
 d17d_pair(field,NULL);
}

/* No payload access. Offer is after the dispatcher's admission checks.
 * Local is recorded only after the existing AP ring readback path. Neither
 * records acceptance by the radio nor assigns data ownership. */
static void d17d_ap(u32 slot, u32 main, u32 sub, u32 local)
{
 if (main != 0x0d || (sub != 1 && sub != 4 && sub != 0x25))
  return;
 if (slot >= 2) {
  d17d_mark(NULL);
  return;
 }
 d17d_pair(&d17d.stamp[slot][local ? D17D_LOCAL : D17D_OFFER],
           local ? &d17e.tx[slot][sub == 0x25 ? 0 : sub == 1 ? 1 : 2] : NULL);
}

/* The caller has committed this RX frame at the existing Q1 sink. Interpret
 * only the same shape as the existing primary reader. Keep the two channels
 * independent. The shape has no proven role on IPC1. */
static void d17d_sink(const u8 *p, u32 n, u32 word)
{
 u32 ch = word & 65535;
 enum d17d_type k = D17D_UNKNOWN;

 if (n < 23 || p[20] != 0x0d || (p[21] != 9 && p[21] != 0x10))
  return;
 if ((ch != 193 && ch != 195) || q1_u32(p + 8) != word) {
  d17d_mark(NULL);
  return;
 }
 if (p[22] == 3 && p[21] == 9 && n >= 280) {
  k = p[23] == 1 ? D17D_CFG1 : p[23] == 3 ? D17D_CFG3 : D17D_CFGX;
 } else if (p[22] == 3 && p[21] == 0x10 && n >= 26) {
  if (p[23] == 1)
   k = p[24] == 1 ? D17D_UP1 : p[24] == 3 ? D17D_DOWN1 : D17D_STATUS1;
  else
   k = p[23] == 3 ? D17D_STATUS3 : D17D_STATUSX;
 }
 d17d_mark(&d17d.stamp[ch == 195][k]);
}

/* The existing q1_commit has returned success. The stock RPC describes an
 * uplink queue for a network interface. It does not carry a slot, APN or CID. */
static void d17d_mapping(const u8 *p, u32 n)
{
 u32 port, queue;
 enum d17d_mapping k = D17D_MAP_UNKNOWN;
 if (n != 36 || (q1_u32(p + 8) & 65535) != 32 || q1_u32(p + 16) != 0x400d)
  return;
 port = q1_u32(p + 28);
 queue = q1_u32(p + 32);
 if (q1_u32(p + 20) == 1 && q1_u32(p + 24) == 8 && port <= 20 && port != 8) {
  if (queue == 2)
   k = port ? D17D_OTHER_NORMAL : D17D_MAIN_NORMAL;
  if (queue == 3)
   k = port ? D17D_OTHER_IMS : D17D_MAIN_IMS;
 }
 d17d_pair(&d17d.map[k],port < 7 && k != D17D_MAP_UNKNOWN ?
           &d17e.mapping[port][queue == 3] : NULL);
}

/* n063mld keeps exact receive counters for 0..6. Bucket 7 combines
 * all higher indices. Sampling does not touch the RX or TX fast path.
 * The next d17d row must have the same run and ordinal. */
static void d17e_show(struct seq_file *m, u64 run, const u32 *rx, u32 ims)
{
 struct d17e_detail copy;
 u64 n;
 u32 i;
 spin_lock(&d17d_lock);
 copy = d17e;
 n = d17d.ordinal;
 spin_unlock(&d17d_lock);
 seq_printf(m,"d17e_run=%llu d17e_n=%llu d17e_ims=%u",run,n,ims);
 for (i = 0; i < 2; i++)
  seq_printf(m," d17e_%u_initial=%llu d17e_%u_define=%llu d17e_%u_action=%llu",
             i,copy.tx[i][0],i,copy.tx[i][1],i,copy.tx[i][2]);
 for (i = 0; i < 7; i++)
  seq_printf(m," d17e_norm%u=%llu d17e_voice%u=%llu d17e_rx%u=%u",
             i,copy.mapping[i][0],i,copy.mapping[i][1],i,READ_ONCE(rx[i]));
 seq_printf(m," d17e_more=%u\n",READ_ONCE(rx[7]));
}
static void d17d_show(struct seq_file *m, u64 run, u32 flags, u32 revision, u32 restarts)
{
 struct d17d_path s;
 u32 i;
 spin_lock(&d17d_lock);
 s = d17d;
 spin_unlock(&d17d_lock);
 seq_printf(m,"d17d_v=1 d17d_run=%llu d17d_n=%llu d17d_lost=%u "
            "d17d_flags=%u d17d_rev=%u d17d_restarts=%u",
            run,s.ordinal,s.lost,flags,revision,restarts);
 for (i = 0; i < 2; i++) {
  u64 *k = s.stamp[i];
  seq_printf(m," d17d_%u_offer=%llu d17d_%u_local=%llu d17d_%u_c1=%llu "
             "d17d_%u_c3=%llu d17d_%u_cx=%llu d17d_%u_up1=%llu "
             "d17d_%u_down1=%llu d17d_%u_s1=%llu d17d_%u_s3=%llu "
             "d17d_%u_sx=%llu d17d_%u_bad=%llu",
             i,k[D17D_OFFER],i,k[D17D_LOCAL],i,k[D17D_CFG1],
             i,k[D17D_CFG3],i,k[D17D_CFGX],i,k[D17D_UP1],
             i,k[D17D_DOWN1],i,k[D17D_STATUS1],i,k[D17D_STATUS3],
             i,k[D17D_STATUSX],i,k[D17D_UNKNOWN]);
 }
 seq_printf(m," d17d_main=%llu d17d_conflict=%llu d17d_other=%llu "
            "d17d_voice=%llu d17d_unmapped=%llu\n",
            s.map[D17D_MAIN_NORMAL],s.map[D17D_MAIN_IMS],s.map[D17D_OTHER_NORMAL],
            s.map[D17D_OTHER_IMS],s.map[D17D_MAP_UNKNOWN]);
}
#endif
