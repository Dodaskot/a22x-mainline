/* SPDX-License-Identifier: GPL-2.0-only */
/* Unchanged D27 power/clock guard. */
static int guard_device(struct device_node *ccif)
{
 struct device_node *md;
 struct platform_device *owner;
 struct regmap *spm;
 struct resource res;
 struct clk *gate;
 u32 power, control, isolation;
 unsigned int i;
 int ret;

 if (of_device_is_available(ccif) || of_irq_count(ccif) != 3)
  return -EBUSY;
 ret = of_address_to_resource(ccif, 0, &res);
 if (ret || res.start != A22X_MT6833_CCIF || resource_size(&res) != A22X_MT6833_CCIF_BYTES)
  return -EINVAL;
 md = of_find_compatible_node(NULL, NULL, "mediatek,mt6833-modem-power");
 if (!md)
  return -ENODEV;
 owner = of_find_device_by_node(md);
 spm = syscon_regmap_lookup_by_phandle(md, "mediatek,spm");
 of_node_put(md);
 ret = -EHOSTDOWN;
 if (!owner || !owner->dev.driver || !owner->dev.pm_domain ||
     !pm_runtime_active(&owner->dev) || IS_ERR(spm))
  goto out;
 ret = regmap_read(spm, 0x16c, &power);
 if (!ret) ret = regmap_read(spm, 0x300, &control);
 if (!ret) ret = regmap_read(spm, 0x398, &isolation);
 if (ret) goto out;
 if (!(power & 1) || control != 0xd || (isolation & 3)) {
  ret = -EHOSTDOWN;
  goto out;
 }
 for (i = 3; i <= 6; i++) {
  gate = of_clk_get(ccif, i);
  if (IS_ERR(gate)) { ret = PTR_ERR(gate); goto out; }
  ret = __clk_is_enabled(gate) ? 0 : -EHOSTDOWN;
  clk_put(gate);
  if (ret) goto out;
 }
out:
 if (owner) put_device(&owner->dev);
 return ret;
}

