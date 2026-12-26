// SPDX-License-Identifier: GPL-2.0-only
#include "runtime.h"
struct a22x_mem_layout a22x_mem;
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif

static void put32(u8 *p, u32 value)
{
 p[0] = value; p[1] = value >> 8; p[2] = value >> 16; p[3] = value >> 24;
}

static int negotiate(u8 ms, u8 mv, const struct a22x_runtime_cap *ap, u8 *wire)
{
 u8 support = 0, version = 0;
 if (ms > 4 || mv > 15 || ap->support > 4 || ap->version > 15 ||
     ap->size > A22X_RUNTIME_PAYLOAD_MAX || (ap->size & 3))
  return -EINVAL;
 switch (ms) {
 case 0:
  version = mv;
  break;
 case 1:
  /* Vendor leaves zero-initialized support_info for NOT_SUPPORT. */
  break;
 case 2:
  if (ap->support < 2 || mv != ap->version)
   return -EOPNOTSUPP;
  support = 2; version = mv;
  break;
 case 3:
  support = ap->support >= 2 && mv == ap->version ? 2 : 1;
  version = ap->version;
  break;
 case 4:
  /* Unlike vendor, never claim an unimplemented backward-compatible cap. */
  support = ap->support >= 2 && mv >= ap->version ? 2 : 1;
  version = ap->version;
  break;
 }
 *wire = support | (version << 4);
 return 0;
}

int a22x_runtime_build(const struct a22x_hs1 *md,
 const struct a22x_runtime_cap caps[64], void *out, size_t capacity, size_t *used)
{
 u8 negotiated[64], *dst = out;
 size_t bytes = 0, pos = 0;
 unsigned int i;
 int ret;
 if (!md || !caps || !out || !used)
  return -EINVAL;
 if (capacity < A22X_RUNTIME_AP_SIZE)
  return -ENOSPC;
 /* Validate everything before touching output. Two passes avoid a large
  * kernel stack buffer while preserving atomic-on-error semantics. */
 for (i = 0; i < 64; i++) {
  ret = negotiate(md->support[i], md->version[i], &caps[i], &negotiated[i]);
  if (ret) return ret;
  bytes += 8 + ((negotiated[i] & 15) == 2 ? caps[i].size : 0);
  if (bytes > A22X_RUNTIME_AP_SIZE)
   return -ENOSPC;
 }
 memset(out, 0, A22X_RUNTIME_AP_SIZE);
 for (i = 0; i < 64; i++) {
  u32 len = (negotiated[i] & 15) == 2 ? caps[i].size : 0;
  dst[pos] = i;
  dst[pos + 1] = negotiated[i];
  put32(dst + pos + 4, len);
  if (len) memcpy(dst + pos + 8, caps[i].payload, len);
  pos += 8 + len;
 }
 *used = bytes;
 return 0;
}

int a22x_runtime_reply(const struct a22x_runtime_layout *l, void *out, size_t capacity)
{
 u8 *p = out;
 u32 offset;
 if (!l || !out) return -EINVAL;
 if (capacity < A22X_RUNTIME_REPLY_SIZE) return -ENOSPC;
 /* Structural aperture checks: 64 KiB alignment and bounds within the LK layout. */
 if (!l->nc.md_start || !l->nc.ap_usable_size || !l->nc.secure_size ||
     ((l->nc.md_start | l->nc.advertised_size | l->nc.ap_usable_size |
       l->nc.secure_ap_start | l->nc.secure_size) & 0xffffU) ||
     l->nc.advertised_size <= l->nc.ap_usable_size ||
     l->nc.secure_size != l->nc.advertised_size - l->nc.ap_usable_size ||
     !l->cached_md_address || !l->cached_size ||
     l->ap_runtime_md_address < l->nc.md_start)
  return -ERANGE;
 offset = l->ap_runtime_md_address - l->nc.md_start;
 if (offset > l->nc.ap_usable_size || l->nc.ap_usable_size - offset < 0x1000)
  return -ERANGE;
 memset(out, 0, A22X_RUNTIME_REPLY_SIZE);
 put32(p + 4, A22X_RUNTIME_REPLY_SIZE); /* AP data[1] IS packet size */
 put32(p + 8, 1); /* CONTROL_TX, first packet sequence0 */
 put32(p + 12, 0x5555ffff);
 p += 16;
 put32(p, 0x43434349);
 p[4 + 1] = 0x10; /* vendor feature_set[1]: support0, version1 */
 put32(p + 68, 2); /* MULTI_MD_MPU_SUPPORT */
 put32(p + 72, l->ap_runtime_md_address);
 put32(p + 76, 0x800);
 put32(p + 80, l->ap_runtime_md_address + 0x800);
 put32(p + 84, 0x800);
 put32(p + 88, l->nc.md_start);
 put32(p + 92, l->nc.advertised_size);
 put32(p + 96, l->cached_md_address);
 put32(p + 100, l->cached_size);
 put32(p + 152, 0x43434349);
 return 0;
}
