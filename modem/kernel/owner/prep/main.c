// SPDX-License-Identifier: GPL-2.0-only
/* One-shot pre-release qualification. Root harness parks/unparks the existing
 * MD1 owner. Initializes allowlisted shared DRAM/rings and CCIF. NO boot-vector release or PMIC access.
 * Intentionally non-unloadable: inherited-on clocks cannot safely be restored
 * by simply dropping new CCF refs. Harness MUST reboot after recording results.
 */
#include "a22x_ccci_clear_plan.h"
#include "layout.h"
#include "memory.h"
#include "../cycle_api.h"
#include <linux/mutex.h>
#include <linux/io.h>
#include <linux/unaligned.h>
#include <linux/arm-smccc.h>
#include <linux/clk.h>
#include <linux/clk-provider.h>
#include <linux/debugfs.h>
#include <linux/mfd/syscon.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/of_platform.h>
#include <linux/platform_device.h>
#include <linux/pm_runtime.h>
#include <linux/regmap.h>
#include <linux/seq_file.h>

#include "../stages.h"
/* n103: one run_test parameter for both owner stages of the merged module. */
bool a22x_owner_run_test;
module_param_named(run_test, a22x_owner_run_test, bool, 0400);
#define run_test a22x_owner_run_test
static struct clk *gates[10];
static struct regmap *spm, *top, *infra;
static void __iomem *ccif_ap, *ccif_md;
static struct a22x_clear_plan plan;
static u32 ap_busy, ap_pending, md_busy, md_pending;
static u32 sram_mismatches, md_nonzero, md_not_ap;
static long scp_ret = -999;
static bool reset_done;
static DEFINE_MUTEX(audit_lock);
static bool memory_started;
static int post_power_result = -EAGAIN;
static u32 post_sram_mismatches;
static struct dentry *root;
static unsigned int acquired, attempted;
static int error;
static long flight_ret = -999;
static const char *stage = "preflight";
static u32 top_before, top_after, spm_before, spm_after, key_before, key_after;
static const char * const names[] = {
	"infra-dpmaif-clk", "infra-dpmaif-blk-clk", "infra-ccif-ap",
	"infra-ccif-md", "infra-ccif1-ap", "infra-ccif1-md",
	"infra-ccif2-ap", "infra-ccif2-md", "infra-ccif4-md", "infra-ccif5-md",
};

static int status_show(struct seq_file *m, void *unused)
{
	unsigned int i;

	guard(mutex)(&audit_lock);
	seq_printf(m, "stage=%s error=%d acquired=%u attempted=%u modem_release=0 reboot_required=1\n",
		   stage, error, acquired, attempted);
	seq_printf(m, "flight_return=%ld\n", flight_ret);
	seq_printf(m, "top_before=0x%x top_after=0x%x\n", top_before, top_after);
	seq_printf(m, "spm_before=0x%x spm_after=0x%x\n", spm_before, spm_after);
	seq_printf(m, "key_before=0x%x key_after=0x%x\n", key_before, key_after);
	for (i = 0; i < ARRAY_SIZE(gates); i++)
		seq_printf(m, "gate%u=%u\n", i, !!__clk_is_enabled(gates[i]));
	seq_printf(m, "scp_return=%ld reset_done=%u sram_mismatches=%u md_nonzero=%u md_not_ap=%u\n",
		   scp_ret, reset_done, sram_mismatches, md_nonzero, md_not_ap);
	seq_printf(m, "ap_busy=0x%x ap_pending=0x%x md_busy=0x%x md_pending=0x%x\n",
		   ap_busy, ap_pending, md_busy, md_pending);
	seq_printf(m, "mdss_address=0x%x mdss_size=0x%x\n", plan.mdss_md_address, plan.mdss_size);
	a22x_smem_report(m);
	seq_printf(m, "memory_started=%u post_power_result=%d post_sram_mismatches=%u\n",
		   memory_started, post_power_result, post_sram_mismatches);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(status);

/* Read-only verification, including the DRAM image, after root unparks MD1.
 * Bounded to20s; sole root operator calls once. No request, ACK or mutation.
 */
static int prep_verify_locked(void)
{
	u32 power, control, isolation;
	unsigned int i;
	int ret;

	if (error || strcmp(stage, "prepared"))
		return -EAGAIN;
	ret = regmap_read(spm, 0x16c, &power);
	if (!ret)
		ret = regmap_read(spm, 0x300, &control);
	if (!ret)
		ret = regmap_read(spm, 0x398, &isolation);
	if (!ret && (!(power & 1) || control != 0xd || (isolation & 3)))
		ret = -EHOSTDOWN;
	post_sram_mismatches = 0;
	if (!ret) {
		for (i = 0; i < 512; i += 4) {
			u32 want = get_unaligned_le32(plan.ap_sram + i);
			post_sram_mismatches += readl(ccif_ap + 0x100 + i) != want;
			post_sram_mismatches += readl(ccif_md + 0x100 + i) != want;
		}
		if (post_sram_mismatches)
			ret = -EIO;
	}
	if (!ret)
		ret = a22x_smem_verify();
	post_power_result = ret;
	return ret;
}

int a22x_ccci_prep_verify(void)
{
	guard(mutex)(&audit_lock);
	return prep_verify_locked();
}

static int post_power_show(struct seq_file *m, void *unused)
{
	int ret;

	guard(mutex)(&audit_lock);
	ret = prep_verify_locked();
	seq_printf(m, "post_power_result=%d post_sram_mismatches=%u\n", ret, post_sram_mismatches);
	a22x_smem_report(m);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(post_power);

static int get_map(struct device_node *np, resource_size_t address, struct regmap **map)
{
	struct resource res;
	int ret;

	if (!np)
		return -ENODEV;
	ret = of_address_to_resource(np, 0, &res);
	if (ret)
		return ret;
	if (res.start != address || resource_size(&res) != 0x1000)
		return -EINVAL;
	*map = syscon_node_to_regmap(np);
	return PTR_ERR_OR_ZERO(*map);
}

static int preflight(void)
{
	struct device_node *md, *ccif, *dpmaif, *np = NULL;
	struct platform_device *owner = NULL;
	const char *name;
	u32 status, control, isolation;
	unsigned int i;
	int ret = -ENODEV;

	md = of_find_compatible_node(NULL, NULL, "mediatek,mt6833-modem-power");
	ccif = of_find_compatible_node(NULL, NULL, "mediatek,mddriver");
	dpmaif = of_find_compatible_node(NULL, NULL, "mediatek,dpmaif");
	if (!md || !ccif || !dpmaif)
		goto out;
	ret = -EBUSY;
	if (of_device_is_available(ccif) || of_device_is_available(dpmaif))
		goto out;
	owner = of_find_device_by_node(md);
	/* Sole power owner must already be parked by its own guarded sysfs API. */
	if (!owner || !owner->dev.driver || !owner->dev.pm_domain ||
	    !pm_runtime_suspended(&owner->dev))
		goto out;
	np = of_parse_phandle(md, "mediatek,spm", 0);
	ret = get_map(np, 0x10006000, &spm);
	of_node_put(np);
	np = NULL;
	if (ret)
		goto out;
	ret = regmap_read(spm, 0x16c, &status);
	if (!ret)
		ret = regmap_read(spm, 0x300, &control);
	if (!ret)
		ret = regmap_read(spm, 0x398, &isolation);
	if (ret)
		goto out;
	if ((status & BIT(0)) || control != 8 || (isolation & 3) != 3) {
		ret = -EHOSTDOWN;
		goto out;
	}
	np = of_find_compatible_node(NULL, NULL, "mediatek,mt6833-topckgen");
	ret = get_map(np, 0x10000000, &top);
	if (ret)
		goto out;
	ret = -EINVAL;
	if (of_count_phandle_with_args(ccif, "clocks", "#clock-cells") != 11)
		goto out;
	for (i = 0; i < ARRAY_SIZE(gates); i++) {
		ret = of_property_read_string_index(ccif, "clock-names", i + 1, &name);
		if (ret || strcmp(name, names[i])) {
			ret = -EINVAL;
			goto out;
		}
		gates[i] = of_clk_get(ccif, i + 1);
		if (IS_ERR(gates[i])) {
			ret = PTR_ERR(gates[i]);
			gates[i] = NULL;
			goto out;
		}
		if (!__clk_is_enabled(gates[i])) {
			ret = -EHOSTDOWN;
			goto out;
		}
	}
	of_node_put(np);
	np = of_find_compatible_node(NULL, NULL, "mediatek,infracfg_ao");
	ret = get_map(np, 0x10001000, &infra);
	if (ret)
		goto out;
	for (i = 0; i < 2; i++) {
		struct resource res;
		ret = of_address_to_resource(ccif, i, &res);
		if (ret)
			goto out;
		if (res.start != (i ? 0x1020a000 : 0x10209000) || resource_size(&res) != 0x1000) {
			ret = -EINVAL;
			goto out;
		}
	}
	ccif_ap = ioremap(0x10209000, 0x300);
	ccif_md = ioremap(0x1020a000, 0x300);
	if (!ccif_ap || !ccif_md) {
		ret = -ENOMEM;
		goto out;
	}
	ret = a22x_ccci_plan_first_boot(regions, ARRAY_SIZE(regions), &plan);
	if (ret)
		goto out;
	ret = regmap_read(top, 0, &top_before);
	if (!ret)
		ret = regmap_read(spm, 0, &key_before);
	if (!ret)
		ret = regmap_read(spm, 8, &spm_before);
out:
	if (owner)
		put_device(&owner->dev);
	of_node_put(np);
	of_node_put(dpmaif);
	of_node_put(ccif);
	of_node_put(md);
	return ret;
}

/* Reuse the qualified CCIF reset/SRAM/power preparation sequence. Clock
 * references and mappings remain owned once for the entire AP boot. */
static int prepare_ccif(void)
{
	struct arm_smccc_res res;
	unsigned int i;
	int ret;

	reset_done = false;
	sram_mismatches = md_nonzero = md_not_ap = 0;
	post_power_result = -EAGAIN;
	stage = "SCP";
	arm_smccc_smc(0xc2000505, 13, 0, 0, 0, 0, 0, 0, &res);
	scp_ret = (long)res.a0;
	if (scp_ret != -1) {
		ret = -EIO;
		return ret;
	}
	stage = "CCIF-reset";
	ret = regmap_write(infra, 0x150, BIT(8) | BIT(7));
	if (!ret)
		ret = regmap_write(infra, 0x154, BIT(8) | BIT(7));
	if (ret)
		return ret;
	reset_done = true;
	/* Same ordering as vendor: clear both SRAM views, then AP trailer. */
	for (i = 0; i < A22X_CCIF_SRAM_BYTES; i += 4) {
		writel(0, ccif_ap + 0x100 + i);
		writel(0, ccif_md + 0x100 + i);
	}
	for (i = 500; i < A22X_CCIF_SRAM_BYTES; i += 4)
		writel(get_unaligned_le32(plan.ap_sram + i), ccif_ap + 0x100 + i);
	for (i = 0; i < A22X_CCIF_SRAM_BYTES; i += 4) {
		u32 expected = get_unaligned_le32(plan.ap_sram + i);
		u32 ap = readl(ccif_ap + 0x100 + i);
		u32 md = readl(ccif_md + 0x100 + i);
		sram_mismatches += ap != expected;
		md_nonzero += md != 0;
		md_not_ap += md != expected;
	}
	ap_busy = readl(ccif_ap + 4);
	ap_pending = readl(ccif_ap + 0x10);
	md_busy = readl(ccif_md + 4);
	md_pending = readl(ccif_md + 0x10);
	if (sram_mismatches || (md_nonzero && md_not_ap) ||
	    ap_busy || ap_pending || md_busy || md_pending) {
		ret = -EIO;
		return ret;
	}
	stage = "topckgen";
	ret = regmap_update_bits(top, 0, BIT(8) | BIT(9), 0);
	if (!ret)
		ret = regmap_read(top, 0, &top_after);
	if (ret)
		return ret;
	if (top_after != (top_before & ~(BIT(8) | BIT(9)))) {
		ret = -EIO;
		return ret;
	}
	stage = "SPM";
	ret = regmap_write(spm, 0, 0x0b160001);
	if (!ret)
		ret = regmap_update_bits(spm, 8, BIT(21), BIT(21));
	if (!ret)
		ret = regmap_read(spm, 0, &key_after);
	if (!ret)
		ret = regmap_read(spm, 8, &spm_after);
	if (ret)
		return ret;
	if (spm_after != (spm_before | BIT(21))) {
		ret = -EIO;
		return ret;
	}
	stage = "flight";
	arm_smccc_smc(0xc2000505, 7, 0, 0, 0, 0, 0, 0, &res);
	flight_ret = (long)res.a0;
	ret = flight_ret ? -EIO : 0;
	if (!ret)
		stage = "prepared";
	return ret;
}

int a22x_ccci_reprepare(void)
{
	struct device_node *md;
	struct platform_device *owner;
	u32 status, control, isolation;
	unsigned int i;
	int ret = -EHOSTDOWN;

	guard(mutex)(&audit_lock);
	if (error || acquired != ARRAY_SIZE(gates) || strcmp(stage, "prepared"))
		return -EAGAIN;
	md = of_find_compatible_node(NULL, NULL, "mediatek,mt6833-modem-power");
	if (!md)
		return -ENODEV;
	owner = of_find_device_by_node(md);
	of_node_put(md);
	if (!owner)
		return -ENODEV;
	if (!owner->dev.driver || !owner->dev.pm_domain ||
	    !pm_runtime_suspended(&owner->dev))
		goto out;
	ret = regmap_read(spm, 0x16c, &status);
	if (!ret) ret = regmap_read(spm, 0x300, &control);
	if (!ret) ret = regmap_read(spm, 0x398, &isolation);
	if (ret) goto out;
	if ((status & 1) || control != 8 || (isolation & 3) != 3) {
		ret = -EHOSTDOWN;
		goto out;
	}
	for (i = 0; i < ARRAY_SIZE(gates); i++)
		if (!__clk_is_enabled(gates[i])) {
			ret = -EHOSTDOWN;
			goto out;
		}
	stage = "restart-rings";
	ret = a22x_smem_restart();
	if (!ret)
		ret = prepare_ccif();
	error = ret;
out:
	put_device(&owner->dev);
	return ret;
}

/* n105: not __init, it runs after the module's init, on the write "prep"
 * (__init is __cold in .init.text; here __cold in .text). */
static int __cold prep_init(void)
{
	struct dentry *entry;
	unsigned int i;
	int ret;

	if (!run_test || !of_machine_is_compatible("samsung,a22x"))
		return -EPERM;
	ret = preflight();
	if (!ret)
		ret = a22x_smem_prepare(&plan);
	if (ret)
		goto free;
	root = debugfs_create_dir("a22x_ccci_memory_prep", NULL);
	if (IS_ERR_OR_NULL(root)) {
		ret = root ? PTR_ERR(root) : -ENOMEM;
		goto free;
	}
	entry = debugfs_create_file("status", 0400, root, NULL, &status_fops);
	if (IS_ERR_OR_NULL(entry)) {
		ret = entry ? PTR_ERR(entry) : -ENOMEM;
		debugfs_remove_recursive(root);
		goto free;
	}
	entry = debugfs_create_file("post_power", 0400, root, NULL, &post_power_fops);
	if (IS_ERR_OR_NULL(entry)) {
		ret = entry ? PTR_ERR(entry) : -ENOMEM;
		debugfs_remove_recursive(root);
		goto free;
	}
	stage = "DRAM";
	memory_started = true;
	ret = a22x_smem_initialize();
	if (ret)
		goto done;
	/* After ANY shared-DRAM write, retain state until mandatory reboot. */
	/* From first enable attempt onwards retain every ref until reboot, even
	 * on failure. Returning init error would discard necessary bookkeeping.
	 */
	stage = "CCF";
	for (i = 0; i < ARRAY_SIZE(gates); i++) {
		attempted++;
		ret = clk_prepare_enable(gates[i]);
		if (ret)
			goto done;
		acquired++;
	}
	ret = prepare_ccif();
done:
	error = ret;
	pr_info("a22x_ccci_memory_prep: stage=%s error=%d acquired=%u flight=%ld; NO release, MUST reboot\n",
		stage, error, acquired, flight_ret);
	return 0;
free:
	a22x_smem_cleanup();
	if (ccif_ap)
		iounmap(ccif_ap);
	if (ccif_md)
		iounmap(ccif_md);
	pr_err("a22x_ccci_memory_prep: preflight=%d; no mutation\n", ret);
	for (i = 0; i < ARRAY_SIZE(gates); i++)
		if (gates[i])
			clk_put(gates[i]);
	return ret;
}
#include <linux/utsname.h>

/* n103: the first stage of the merged module, called from its module_init
 * (stages.inc), where the insertion of a22x_ccci_memory_prep.ko was.
 * n105: the second stage, on the write "prep" after the module's init (the
 * stage "power"); still where the insertion of a22x_ccci_memory_prep.ko was. */
int __cold a22x_owner_prep_stage(void)
{
    if (strcmp(init_utsname()->release, "7.2.0-a22x-camid-r1-e4bt") ||
        strcmp(init_utsname()->version, "#16609 SMP PREEMPT Mon Dec 14 06:57:37 UTC 2026"))
        return -ENODEV;
    return prep_init();
}
/* No module_exit: unloading cannot restore firmware-inherited CCF state. */

#include "exp_owner.inc"

#include "exp_reset_owner.inc"

#include "exp_control_owner.inc"

#include "ccb_owner.inc"
