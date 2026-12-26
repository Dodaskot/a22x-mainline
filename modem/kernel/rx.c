// SPDX-License-Identifier: GPL-2.0-only
#include "rx.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif
static u32 get32(const u8 *p)
{ return (u32)p[0] | (u32)p[1] << 8 | (u32)p[2] << 16 | (u32)p[3] << 24; }
static void ring_copy(const u8 *ring, u32 length, u32 pos, void *out, u32 n)
{
 u32 first = length - pos;
 if (first > n) first = n;
 memcpy(out, ring + pos, first);
 memcpy((u8 *)out + first, ring, n - first);
}
int a22x_ring_rx_peek(const void *snapshot, size_t snapshot_size,
 u32 rx, u32 tx, void *out, size_t out_size, struct a22x_rx_result *result)
{
 const u8 *s = snapshot;
 u8 words[8];
 struct a22x_rx_result r;
 u32 read, write, len, footer, payload;
 size_t total;
 if (!snapshot || !out || !result) return -EINVAL;
 if (rx < 32 || rx > A22X_RX_DIAG_MAX_RING || tx > A22X_RX_DIAG_MAX_RING ||
     ((rx | tx) & 7)) return -EINVAL;
 total = 40 + (size_t)rx + tx;
 if (snapshot_size < total) return -EMSGSIZE;
 if (get32(s) != 0xee0000ee || get32(s + 4) != 0xee0000ee ||
     get32(s + total - 8) != 0xff0000ff ||
     get32(s + total - 4) != 0xff0000ff ||
     get32(s + 16) != rx || get32(s + 28) != tx) return -EPROTO;
 read = get32(s + 8); write = get32(s + 12);
 if (read >= rx || write >= rx || ((read | write) & 7)) return -EPROTO;
 r.available = write >= read ? write - read : rx - read + write;
 if (r.available < 32) return -EAGAIN;
 ring_copy(s + 32, rx, read, words, 8);
 if (get32(words) != 0xaabbaabb) return -EPROTO;
 len = get32(words + 4);
 if (len < 16 || len > rx - 16 || len > A22X_RX_DIAG_MAX_PACKET)
  return -EPROTO;
 /* len bounded above before additions/alignment; no u32 wrap. */
 r.extent = (len + 16 + 7) & ~7U;
 if (r.extent > r.available) return -EAGAIN;
 if (len > out_size) return -ENOSPC;
 footer = (read + r.extent - 8) % rx;
 ring_copy(s + 32, rx, footer, words, 8);
 if (get32(words) != 0xccddeeff || get32(words + 4) != 0xccddeeff)
  return -EPROTO;
 payload = (read + 8) % rx;
 r.packet_size = len;
 r.next_read = (read + r.extent) % rx;
 ring_copy(s + 32, rx, payload, out, len);
 *result = r;
 return 0;
}
int a22x_classify_packet(const void *packet, size_t size,
 struct a22x_packet_info *info)
{
 const u8 *p = packet;
 struct a22x_packet_info r = {0};
 u32 chseq;
 if (!packet || !info) return -EINVAL;
 if (size < 16 || size > A22X_RX_DIAG_MAX_PACKET) return -EMSGSIZE;
 r.data0 = get32(p); r.message = get32(p + 4);
 chseq = get32(p + 8); r.reserved = get32(p + 12);
 r.channel = chseq & 0xffff;
 r.sequence = (chseq >> 16) & 0x7fff;
 r.assert_sequence = chseq >> 31;
 r.kind = A22X_PACKET_OTHER_CHANNEL;
 if (!r.channel) {
  r.kind = A22X_PACKET_OTHER_CONTROL;
  if (!r.message) {
   if (r.reserved == 0x5555ffff) {
    struct a22x_hs1 hs1;
    if (a22x_ccci_parse_hs1(packet, size, &hs1)) return -EPROTO;
    r.kind = A22X_PACKET_HS1;
   } else r.kind = A22X_PACKET_HS2_CANDIDATE;
  } else if (r.message == 4 || r.message == 5 || r.message == 6 || r.message == 8)
   r.kind = A22X_PACKET_EXCEPTION;
 }
 *info = r;
 return 0;
}
