/* SPDX-License-Identifier: GPL-2.0-only */
/* Read-only fixed EXP capability. NULL output validates without a DRAM read.
 * Called under prep audit_lock and the claimed cycle's lock. The existing
 * prep resource/map remains owned until reboot; no new map or resource claim.
 */
int a22x_smem_exp_copy(void *out, size_t bytes)
{
 unsigned int i, matches = 0, index = 0;
 if (!layout || layout->count != 18 || layout->total_bytes != 0x289aa80 ||
     bytes != 0x1e400 || exception_capacity != bytes)
  return -EINVAL;
 for (i = 0; i < layout->count; i++) {
  const struct a22x_clear_span *s = &layout->spans[i];
  if (s->bank || s->id != 20)
   continue;
  if (++matches != 1 || s->ap_address != 0x8e18a400 ||
      s->size != 0x1e400 || !claimed[i] || !maps[i])
   return -ERANGE;
  index = i;
 }
 if (matches != 1)
  return -ENODEV;
 if (out) {
  rmb();
  memcpy_fromio(out, maps[index], bytes);
  rmb();
 }
 return 0;
}
