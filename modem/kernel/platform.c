// SPDX-License-Identifier: GPL-2.0-only
/*
 * n106 (W06 step 4): the module is the platform driver "a22x_modem" of the one
 * device-tree node with compatible "mediatek,mddriver".
 *
 * The node stays "disabled", as the bootloader's tree has it: the runtime
 * (guard_device) refuses an available node, and so no other driver, and no
 * device made by the kernel at boot, ever owns it. The module's init therefore
 * makes the one device of the node itself, after it has checked that there is
 * exactly one such node and that nobody has made a device for it, and binds
 * this driver to it.
 *
 * The probe only reads the node (its first register block and its three
 * interrupts, without mapping either) and makes the stage control, the same
 * file as up to n105 (/sys/kernel/debug/a22x_ccci_modem/stage). It does not
 * start the modem and touches no hardware: every stage, from "power" (the
 * module's init, after the probe) to "runtime", runs as before, where and
 * when the starter says.
 *
 * Deliberately:
 *  - no MODULE_DEVICE_TABLE: no modalias, so nothing (udev) loads the module
 *    by the node without the starter, even if a later tree enabled the node;
 *  - suppress_bind_attrs: no unbind or bind from sysfs while the modem runs;
 *  - synchronous probe: the init knows the result before the power stage;
 *  - the device gets the node as of_node only, no fwnode: no device links to
 *    the suppliers of the node (clocks), so the probe waits for nobody; the
 *    runtime checks those clocks itself, as before;
 *  - no resources on the device and no request of the register range: the
 *    block of reg 0 is also reg 0 of the modem power domain's node
 *    (mediatek,mt6833-modem-power), owned by its own driver in the kernel.
 */
#include <linux/errno.h>
#include <linux/ioport.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/of_irq.h>
#include <linux/of_platform.h>
#include <linux/platform_device.h>
#include "platform.h"

static const struct of_device_id a22x_modem_of_match[] = {
	{ .compatible = A22X_MD_COMPATIBLE },
	{ }
};

/* The device the init made, and what its probe returned (-ENODEV: not run). */
static struct platform_device *a22x_modem_device;
static int a22x_modem_probed = -ENODEV;
/* The node, held from the bind until the unbind, marked populated. */
static struct device_node *a22x_modem_node;

static int a22x_modem_probe(struct platform_device *pdev)
{
	struct device_node *np = pdev->dev.of_node;
	struct resource res;
	unsigned int regs = 0;
	int irqs = 0, ret;

	if (pdev != a22x_modem_device || !np || np != a22x_modem_node ||
	    !of_device_is_compatible(np, A22X_MD_COMPATIBLE)) {
		ret = -ENODEV;
		goto out;
	}
	if (of_device_is_available(np)) {
		ret = -EBUSY;
		goto out;
	}
	/* the register blocks, read only: reg 0 (CCIF) is the one the module maps */
	while (!of_address_to_resource(np, regs, &res) && resource_size(&res))
		regs++;
	irqs = of_irq_count(np);
	ret = regs && irqs == A22X_MD_IRQS ? 0 : -EINVAL;
	if (!ret)
		ret = a22x_stage_files_add();
out:
	a22x_modem_probed = ret;
	if (ret)
		pr_err(A22X_MD_DRIVER ": probe: %d (reg entries %u, interrupts %d)\n", ret, regs, irqs);
	else
		pr_info(A22X_MD_DRIVER ": bound to %s: reg entries %u, interrupts %d\n",
			A22X_MD_COMPATIBLE, regs, irqs);
	return ret;
}

static void a22x_modem_remove(struct platform_device *pdev)
{
	(void)pdev;
	a22x_stage_files_remove();
	a22x_modem_probed = -ENODEV;
}

static struct platform_driver a22x_modem_driver = {
	.probe = a22x_modem_probe,
	.remove = a22x_modem_remove,
	.driver = {
		.name = A22X_MD_DRIVER,
		.of_match_table = a22x_modem_of_match,
		.suppress_bind_attrs = true,
		.probe_type = PROBE_FORCE_SYNCHRONOUS,
	},
};

int __init a22x_modem_bind(void)
{
	struct device_node *np, *other;
	struct platform_device *pdev;
	int ret;

	np = of_find_compatible_node(NULL, NULL, A22X_MD_COMPATIBLE);
	if (!np) {
		pr_err(A22X_MD_DRIVER ": no node %s\n", A22X_MD_COMPATIBLE);
		return -ENODEV;
	}
	/* of_find_compatible_node drops its `from`: keep np */
	other = of_find_compatible_node(of_node_get(np), NULL, A22X_MD_COMPATIBLE);
	if (other) {
		of_node_put(other);
		of_node_put(np);
		pr_err(A22X_MD_DRIVER ": more than one node %s\n", A22X_MD_COMPATIBLE);
		return -ENOTUNIQ;
	}
	pdev = of_find_device_by_node(np);
	if (pdev) {
		put_device(&pdev->dev);
		of_node_put(np);
		pr_err(A22X_MD_DRIVER ": %s already has a device\n", A22X_MD_COMPATIBLE);
		return -EBUSY;
	}
	if (of_node_test_and_set_flag(np, OF_POPULATED)) {
		of_node_put(np);
		pr_err(A22X_MD_DRIVER ": %s already populated\n", A22X_MD_COMPATIBLE);
		return -EBUSY;
	}
	a22x_modem_node = np;
	ret = platform_driver_register(&a22x_modem_driver);
	if (ret)
		goto node;
	pdev = platform_device_alloc(A22X_MD_DRIVER, PLATFORM_DEVID_NONE);
	if (!pdev) {
		ret = -ENOMEM;
		goto driver;
	}
	/* the device's own reference, dropped when the device is released */
	pdev->dev.of_node = of_node_get(np);
	a22x_modem_device = pdev;
	a22x_modem_probed = -ENODEV;
	ret = platform_device_add(pdev);
	if (ret) {
		platform_device_put(pdev);
		goto device;
	}
	if (!device_is_bound(&pdev->dev)) {
		ret = a22x_modem_probed ? a22x_modem_probed : -ENODEV;
		platform_device_unregister(pdev);
		goto device;
	}
	return 0;
device:
	a22x_modem_device = NULL;
driver:
	platform_driver_unregister(&a22x_modem_driver);
node:
	a22x_modem_node = NULL;
	of_node_clear_flag(np, OF_POPULATED);
	of_node_put(np);
	return ret;
}

void __init a22x_modem_unbind(void)
{
	struct device_node *np = a22x_modem_node;

	platform_device_unregister(a22x_modem_device);
	a22x_modem_device = NULL;
	platform_driver_unregister(&a22x_modem_driver);
	a22x_modem_node = NULL;
	of_node_clear_flag(np, OF_POPULATED);
	of_node_put(np);
}
