/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Register blocks of the SoC from the device tree (W12 item 6, n102). Each is
 * reg entry `index` of the one node with `compatible` (soc_regs.h). Nodes are
 * read whatever their status: most are "disabled" because no vendor driver
 * binds them here. A missing or second node, a missing entry or one smaller
 * than the module maps stops the start at stage dt-regs. An address other
 * than MT6833's is used, and named in the log.
 * Only reads the tree; nothing is mapped here.
 */
#include "soc_regs.h"
#define A22X_REG_ENUM_(name, compatible, index, need, mt6833) A22X_REG_##name,
enum { A22X_REG_TABLE(A22X_REG_ENUM_) A22X_REG_N };
#undef A22X_REG_ENUM_
struct a22x_reg { const char *compatible; unsigned int index; resource_size_t need; phys_addr_t mt6833, phys; };
#define A22X_REG_ROW_(name, compatible, index, need, mt6833) [A22X_REG_##name] = {compatible, index, need, mt6833, 0},
static struct a22x_reg a22x_regs[A22X_REG_N] = { A22X_REG_TABLE(A22X_REG_ROW_) };
#undef A22X_REG_ROW_
static u32 a22x_regs_same, a22x_regs_differ;
#define A22X_REG(name) (a22x_regs[A22X_REG_##name].phys)
#define A22X_SECURE_PAIR (A22X_REG(CCIF1) + A22X_CCIF1_SECURE_AT)

static int a22x_regs_read(void)
{
 unsigned int i;
 a22x_regs_same = a22x_regs_differ = 0;
 for (i = 0; i < A22X_REG_N; i++) {
  struct a22x_reg *r = &a22x_regs[i];
  struct device_node *np, *other;
  struct resource res;
  int ret;
  r->phys = 0;
  np = of_find_compatible_node(NULL, NULL, r->compatible);
  if (!np) {
   pr_err("a22x_dt: no node %s\n", r->compatible);
   return -ENODEV;
  }
  /* of_find_compatible_node drops its `from`: keep np for the reg below */
  other = of_find_compatible_node(of_node_get(np), NULL, r->compatible);
  ret = other ? -ENOTUNIQ : of_address_to_resource(np, r->index, &res);
  of_node_put(other);
  of_node_put(np);
  if (!ret && resource_size(&res) < r->need)
   ret = -ERANGE;
  if (ret) {
   pr_err("a22x_dt: %s reg %u: %d\n", r->compatible, r->index, ret);
   return ret;
  }
  r->phys = res.start;
  if (r->phys == r->mt6833) {
   a22x_regs_same++;
  } else {
   a22x_regs_differ++;
   pr_warn("a22x_dt: %s reg %u at %pa, MT6833 has %pa\n", r->compatible, r->index, &r->phys, &r->mt6833);
  }
 }
 pr_info("a22x_dt: %u register blocks from the device tree: %u as MT6833, %u differ\n",
  (unsigned int)A22X_REG_N, a22x_regs_same, a22x_regs_differ);
 return 0;
}
