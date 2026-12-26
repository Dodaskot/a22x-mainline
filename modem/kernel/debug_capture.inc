/* SPDX-License-Identifier: GPL-2.0-only */
/* Fixed shared debug DRAM only. No pointers from firmware are followed. */
static int guard_debug_trailer(void)
{
 if (!a22x_mem.valid)
  return -ENODATA;
 if (readl(ccif_map + 0x2f8) != a22x_mem.debug_mdss_md ||
     readl(ccif_map + 0x2fc) != 0x3800)
  return -EPROTO;
 return 0;
}

static void capture_debug(unsigned int slot)
{
 if (slot >= 3 || !debug_map || (debug_captured & (1U << slot)))
  return;
 rmb();
 memcpy_fromio(debug_data[slot], debug_map, sizeof(debug_data[slot]));
 rmb();
 debug_capture_ns[slot] = ktime_get_ns();
 debug_captured |= 1U << slot;
 if (slot == 2 && (debug_captured & 2))
  debug_equal = !memcmp(debug_data[1], debug_data[2], sizeof(debug_data[1]));
}
