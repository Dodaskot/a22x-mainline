// SPDX-License-Identifier: GPL-2.0-only
/* Explicit cold-first-boot native candidate. Root owns hardware admission.
 * Host-disarmed controllers, sole LIVE genpd ownership (including non-DT
 * consumers), and lock ordering are INDEPENDENT admission requirements.
 * DT checks and physical-off samples do not establish those requirements.
 * __pm_runtime_disable(false) drains in-flight work without requesting resume;
 * a transition already in flight can finish. No private drvdata is accessed.
 */
#include <linux/debugfs.h>
#include <linux/device.h>
#include <linux/err.h>
#include <linux/io.h>
#include <linux/ioport.h>
#include <linux/ktime.h>
#include <linux/mfd/syscon.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/of_platform.h>
#include <linux/platform_device.h>
#include <linux/pm_runtime.h>
#include <linux/regmap.h>
#include <linux/smp.h>
#include <linux/suspend.h>
#include <linux/utsname.h>
/* n104 (W06 step 2): this file is a part of the module a22x_ccci_modem. Its
 * former init is the stage "cold", its former exit the stage "cold-exit"
 * (stages.inc), at the places where the starter inserted and removed
 * cold-initializer.ko. */
#include "../owner/stages.h"
#include "cold_stage.h"

#if !IS_ENABLED(CONFIG_PM) || !IS_ENABLED(CONFIG_PM_SLEEP)
#error "This gate requires real runtime PM and system-sleep locking"
#endif

#define CCB_PHYS 0x8e0c5000ULL
#define CCB_MAP_BYTES 0x1000UL
#define CCB_BYTES 1280UL
#define BANK_PHYS 0x8e000000ULL
#define BANK_BYTES 0x1c0000UL
#define OWNER_COMPAT "mediatek,mt6833-modem-power"
#define OWNER_DRIVER "mt6833-modem-power"

#include "core/ccb_cold.h"

/* n104: one run_test parameter for the stages of the merged module */
#define run_test a22x_owner_run_test
static bool allow_write;
static bool cold_first_boot;
module_param(cold_first_boot, bool, 0400);
MODULE_PARM_DESC(cold_first_boot, "Explicit cold first-release authority, init-only; default inert");
module_param(allow_write, bool, 0400);
MODULE_PARM_DESC(allow_write, "Immutable init-only write opt-in; also requires run_test=1; no hardware admission");

struct rpm_sample {
	bool valid, enabled, suspended, request_pending, deferred_resume, idle;
	unsigned int disable_depth;
	int status, usage, children, error;
	u64 ns;
};
struct off_sample {
	bool attempted;
	u8 valid;
	u32 status, control, isolation;
	int error;
	u64 ns;
};
struct io_sample {
	bool attempted;
	u64 begin_ns, end_ns;
};
static struct ccb_cold_state cold_state = CCB_COLD_STATE_INITIALIZER;
#define core_state (cold_state.base)
static unsigned int first_release_checks;
static int first_release_error;
static struct {
	bool attempted, finalized, sleep_locked, device_locked, rpm_disabled;
	bool owner_referenced, region_owned, mapped, released;
	bool machine_checked, geometry_checked, owner_driver_checked, domain_checked;
	bool spm_lookup_attempted, rpm_gate_attempted, region_attempted, map_attempted;
	unsigned int owner_matches, bank_matches, domain_matches, domain_index;
	u32 domain_provider_phandle;
	unsigned int disable_calls, enable_calls, release_calls;
	unsigned int off_checks, read_attempts, write_calls, barrier_calls;
	unsigned int mmio_write_calls, mmio_write_bytes;
	int result, machine_error, geometry_error, owner_error, gate_error;
	int region_error, map_error, restore_error;
	u64 started_ns, finished_ns, acquire_begin_ns, acquire_end_ns;
	u64 release_begin_ns, release_end_ns, barrier_ns;
	size_t image_valid_bytes;
	struct rpm_sample before, gated, after;
	/* Fixed roles: acquire, core initial, core prewrite, core postread. */
	struct off_sample off[4];
	struct io_sample reads[3], write;
	char status[16384];
	size_t status_len;
} evidence;
/* Init-only resources. All are released before publishing finalized evidence. */
static struct adapter_context {
	struct device *owner;
	struct regmap *spm;
	void __iomem *map;
	unsigned int sleep_flags;
} adapter;
static struct dentry *debug_root;

/* Native export absence supplements the host's boot-history/first-release
 * proof. It does not infer private claimed/prepared state or past loads.
 * n104: this was the absence of a22x_ccci_cycle_claim and
 * a22x_ccci_cycle_release, the exports of a22x_ccci_first_hs1.ko. That module
 * is the stage "hs1" of this one now, and its functions are not exported:
 * the first release is ahead exactly while that stage has not been entered. */
static int check_first_release(void)
{
	first_release_checks++;
	if (a22x_stage_hs1_entered())
		return first_release_error = -EBUSY;
	return 0;
}

static void sample_rpm(struct device *dev, struct rpm_sample *s)
{
	unsigned long flags;
	s->ns = ktime_get_ns();
	spin_lock_irqsave(&dev->power.lock, flags);
	s->enabled = pm_runtime_enabled(dev);
	/* pm_runtime_suspended() would incorrectly reject our disabled gate. */
	s->suspended = pm_runtime_status_suspended(dev);
	s->disable_depth = dev->power.disable_depth;
	s->status = dev->power.runtime_status;
	s->usage = atomic_read(&dev->power.usage_count);
	s->children = atomic_read(&dev->power.child_count);
	s->error = dev->power.runtime_error;
	s->request_pending = dev->power.request_pending;
	s->deferred_resume = dev->power.deferred_resume;
	s->idle = dev->power.idle_notification;
	s->valid = true;
	spin_unlock_irqrestore(&dev->power.lock, flags);
}

static bool rpm_quiet(const struct rpm_sample *s)
{
	return s->valid && s->suspended && !s->usage && !s->children &&
	       !s->error && !s->request_pending && !s->deferred_resume && !s->idle;
}

static int check_off(struct regmap *spm, struct off_sample *s)
{
	int ret;
	s->attempted = true;
	s->ns = ktime_get_ns();
	evidence.off_checks++;
	ret = regmap_read(spm, 0x16c, &s->status);
	if (ret)
		goto out;
	s->valid |= BIT(0);
	ret = regmap_read(spm, 0x300, &s->control);
	if (ret)
		goto out;
	s->valid |= BIT(1);
	ret = regmap_read(spm, 0x398, &s->isolation);
	if (ret)
		goto out;
	s->valid |= BIT(2);
	ret = !(s->status & BIT(0)) &&
	      !(s->control & (BIT(0) | BIT(2))) &&
	      (s->isolation & GENMASK(1, 0)) == GENMASK(1, 0) ? 0 : -EBUSY;
out:
	s->error = ret;
	return ret;
}

static int check_geometry(void)
{
	struct device_node *parent, *node;
	struct resource r;
	bool malformed = false, exact = false;
	parent = of_find_node_by_path("/reserved-memory");
	if (!parent)
		return -ENODEV;
	for_each_child_of_node(parent, node) {
		unsigned int i;
		int len, cells;
		const void *reg = of_get_property(node, "reg", &len);
		if (!reg)
			continue;
		cells = of_n_addr_cells(node) + of_n_size_cells(node);
		if (cells <= 0 || len <= 0 || len % (cells * sizeof(__be32))) {
			malformed = true;
			continue;
		}
		if (!of_get_address(node, 0, NULL, NULL))
			malformed = true;
		for (i = 0; of_get_address(node, i, NULL, NULL); ++i) {
			if (of_address_to_resource(node, i, &r)) {
				malformed = true;
				continue;
			}
			/* Reject any second reserved-memory alias of the entire bank. */
			if (r.start > BANK_PHYS + BANK_BYTES - 1 || r.end < BANK_PHYS)
				continue;
			evidence.bank_matches++;
			exact = r.start == BANK_PHYS && resource_size(&r) == BANK_BYTES &&
				of_property_read_bool(node, "no-map") && of_device_is_available(node);
		}
	}
	of_node_put(parent);
	if (malformed || evidence.bank_matches != 1 || !exact)
		return -EINVAL;
	if (CCB_PHYS < BANK_PHYS || CCB_PHYS + CCB_MAP_BYTES > 0x8e1b0000ULL)
		return -ERANGE;
	return region_intersects(BANK_PHYS, BANK_BYTES, IORESOURCE_SYSTEM_RAM,
				 IORES_DESC_NONE) == REGION_DISJOINT ? 0 : -EBUSY;
}

/* of_find_device_by_node() supplies the device reference we later put. */
static struct device *find_owner(void)
{
	struct device_node *node, *chosen = NULL;
	struct platform_device *pdev;
	for_each_compatible_node(node, NULL, OWNER_COMPAT) {
		if (!of_device_is_available(node))
			continue;
		evidence.owner_matches++;
		if (!chosen)
			chosen = of_node_get(node);
	}
	if (evidence.owner_matches != 1 || !chosen || !of_device_is_available(chosen)) {
		of_node_put(chosen);
		return ERR_PTR(-ENODEV);
	}
	pdev = of_find_device_by_node(chosen);
	of_node_put(chosen);
	return pdev ? &pdev->dev : ERR_PTR(-ENODEV);
}

/* Verify the owner's actual provider/index pair, never a hard-coded phandle.
 * This proves enabled DT topology only. The host admission must independently
 * verify the live genpd consumer list and absence of dynamic non-DT consumers.
 */
static int check_domain_consumers(struct device *owner)
{
	struct of_phandle_args owned, parsed_domain;
	struct device_node *node;
	int ret, count, i;
	if (of_count_phandle_with_args(owner->of_node, "power-domains", "#power-domain-cells") != 1)
		return -EINVAL;
	ret = of_parse_phandle_with_args(owner->of_node, "power-domains", "#power-domain-cells", 0, &owned);
	if (ret)
		return ret;
	/* MT6833_POWER_DOMAIN_MD1 is 7 in the pinned binding. */
	if (owned.args_count != 1 || owned.args[0] != 7 || !of_device_is_available(owned.np)) {
		ret = -EINVAL;
		goto out;
	}
	evidence.domain_index = owned.args[0];
	evidence.domain_provider_phandle = owned.np->phandle;
	for_each_node_with_property(node, "power-domains") {
		if (!of_device_is_available(node))
			continue;
		count = of_count_phandle_with_args(node, "power-domains", "#power-domain-cells");
		if (count < 0) {
			ret = count;
			goto out_node;
		}
		for (i = 0; i < count; ++i) {
			ret = of_parse_phandle_with_args(node, "power-domains", "#power-domain-cells", i, &parsed_domain);
			if (ret)
				goto out_node;
			if (parsed_domain.np == owned.np && parsed_domain.args_count == 1 && parsed_domain.args[0] == owned.args[0]) {
				evidence.domain_matches++;
				if (node != owner->of_node)
					ret = -EBUSY;
			}
			of_node_put(parsed_domain.np);
			if (ret)
				goto out_node;
		}
	}
	ret = evidence.domain_matches == 1 ? 0 : -EBUSY;
	goto out;
out_node:
	of_node_put(node);
out:
	of_node_put(owned.np);
	return ret;
}

/* Failure leaves partial state for the core's exactly-once release callback. */
static int adapter_acquire(void *ctx)
{
	struct adapter_context *a = ctx;
	struct device *owner;
	int ret;

	evidence.acquire_begin_ns = ktime_get_ns();
	evidence.machine_checked = true;
	if (!of_machine_is_compatible("samsung,a22x") ||
	    !of_machine_is_compatible("mediatek,mt6833") ||
	    strcmp(init_uts_ns.name.release, "7.2.0-a22x-camid-r1-e4bt") ||
	    strcmp(init_uts_ns.name.version,
	           "#16609 SMP PREEMPT Mon Dec 14 06:57:37 UTC 2026")) {
		evidence.machine_error = -ENODEV;
		return -ENODEV;
	}
	ret = check_first_release();
	if (ret) return ret;
	evidence.geometry_checked = true;
	evidence.geometry_error = check_geometry();
	if (evidence.geometry_error)
		return evidence.geometry_error;
	a->sleep_flags = lock_system_sleep();
	evidence.sleep_locked = true;
	owner = find_owner();
	if (IS_ERR(owner)) {
		evidence.owner_error = PTR_ERR(owner);
		return evidence.owner_error;
	}
	a->owner = owner;
	evidence.owner_referenced = true;
	device_lock(owner);
	evidence.device_locked = true;
	evidence.owner_driver_checked = true;
	/* Exact builtin owner, no userspace bind/unbind attributes. */
	if (!owner->driver || strcmp(owner->driver->name, OWNER_DRIVER) ||
	    owner->driver->owner || !owner->driver->suppress_bind_attrs || !owner->pm_domain) {
		evidence.owner_error = -ENODEV;
		return -ENODEV;
	}
	evidence.domain_checked = true;
	ret = check_domain_consumers(owner);
	if (ret) {
		evidence.owner_error = ret;
		return ret;
	}
	evidence.spm_lookup_attempted = true;
	a->spm = syscon_regmap_lookup_by_phandle(owner->of_node, "mediatek,spm");
	if (IS_ERR(a->spm)) {
		evidence.owner_error = PTR_ERR(a->spm);
		a->spm = NULL;
		return evidence.owner_error;
	}
	evidence.rpm_gate_attempted = true;
	sample_rpm(owner, &evidence.before);
	if (!rpm_quiet(&evidence.before) || !evidence.before.enabled ||
	    evidence.before.disable_depth) {
		evidence.gate_error = -EBUSY;
		return -EBUSY;
	}
	/* Host-disarmed controllers and sole live genpd consumer still required. */
	__pm_runtime_disable(owner, false);
	evidence.rpm_disabled = true;
	evidence.disable_calls++;
	sample_rpm(owner, &evidence.gated);
	if (!rpm_quiet(&evidence.gated) || evidence.gated.enabled ||
	    evidence.gated.disable_depth != evidence.before.disable_depth + 1) {
		evidence.gate_error = -EBUSY;
		return -EBUSY;
	}
	ret = check_off(a->spm, &evidence.off[0]);
	if (ret)
		return ret;
	evidence.region_attempted = true;
	/* Explicit IORESOURCE_EXCLUSIVE in addition to the busy reservation. */
	if (!request_mem_region_exclusive(CCB_PHYS, CCB_MAP_BYTES, "a22x-ccb-cold-init")) {
		evidence.region_error = -EBUSY;
		return -EBUSY;
	}
	evidence.region_owned = true;
	evidence.map_attempted = true;
	a->map = ioremap_wc(CCB_PHYS, CCB_MAP_BYTES);
	if (!a->map) {
		evidence.map_error = -ENOMEM;
		return -ENOMEM;
	}
	evidence.mapped = true;
	evidence.acquire_end_ns = ktime_get_ns();
	return 0;
}

static bool io_acquired(const struct adapter_context *a)
{
	return a->owner && a->spm && a->map && evidence.sleep_locked &&
	       evidence.device_locked && evidence.owner_referenced &&
	       evidence.rpm_disabled && evidence.region_owned && evidence.mapped &&
	       !evidence.released;
}

static int adapter_check_off(void *ctx)
{
	struct adapter_context *a = ctx;
	unsigned int index = core_state.postread_off_attempted ? 3 :
			     core_state.prewrite_off_attempted ? 2 : 1;

	if (!io_acquired(a))
		return -EPERM;
	if (core_state.prewrite_off_attempted && !core_state.postread_off_attempted) {
		int ret = check_first_release();
		if (ret) return ret;
	}
	return check_off(a->spm, &evidence.off[index]);
}

static int adapter_read1280(void *ctx, u8 *dst, size_t capacity, size_t *valid)
{
	struct adapter_context *a = ctx;
	unsigned int index = core_state.readback_attempted ? 2 :
                             cold_state.before_b_attempted ? 1 : 0;
	struct io_sample *s = &evidence.reads[index];

	if (!valid)
		return -EINVAL;
	*valid = 0;
	if (!dst || capacity != CCB_BYTES)
		return -EINVAL;
	if (!io_acquired(a) || s->attempted ||
	    dst != (index == 2 ? core_state.readback :
                    index == 1 ? cold_state.before_b : core_state.before))
		return -EPERM;
	s->attempted = true;
	s->begin_ns = ktime_get_ns();
	evidence.read_attempts++;
	memcpy_fromio(dst, a->map, CCB_BYTES);
	rmb();
	*valid = CCB_BYTES;
	s->end_ns = ktime_get_ns();
	return 0;
}

static int adapter_write1280(void *ctx, const u8 *src, size_t length, size_t *done)
{
	struct adapter_context *a = ctx;

	evidence.write_calls++;
	if (!done)
		return -EINVAL;
	*done = 0;
	if (!src || length != CCB_BYTES)
		return -EINVAL;
	if (!run_test || !allow_write || !cold_first_boot || !io_acquired(a) ||
	    evidence.write_calls != 1 || evidence.mmio_write_calls ||
	    src != core_state.image || !core_state.write_attempted ||
	    core_state.write_attempts != 1 ||
	    !cold_state.before_stable || !cold_state.before_b_attempted ||
            cold_state.before_b_valid_bytes != CCB_BYTES ||
            cold_state.before_b_read_error || cold_state.before_b_length_error ||
            cold_state.before_compare_error ||
	    !core_state.prewrite_off_attempted || core_state.prewrite_off_error)
		return -EPERM;
	evidence.write.attempted = true;
	evidence.write.begin_ns = ktime_get_ns();
	/* Sole MMIO write site. No padding, payload, runtime or MD-private writes.
	 * MMIO has no recoverable short-copy report here: done means the primitive
	 * returned, not a hardware persistence guarantee. No rollback or retry.
	 */
	evidence.mmio_write_calls++;
	memcpy_toio(a->map, src, CCB_BYTES);
	*done = CCB_BYTES;
	evidence.mmio_write_bytes = CCB_BYTES;
	evidence.write.end_ns = ktime_get_ns();
	return 0;
}

static int adapter_barrier(void *ctx)
{
	struct adapter_context *a = ctx;

	evidence.barrier_calls++;
	if (!io_acquired(a) || evidence.barrier_calls != 1 ||
	    evidence.mmio_write_calls != 1 || evidence.mmio_write_bytes != CCB_BYTES)
		return -EPERM;
	wmb();
	evidence.barrier_ns = ktime_get_ns();
	return 0;
}

static int adapter_release(void *ctx)
{
	struct adapter_context *a = ctx;

	/* Idempotent even for an empty/partial acquire. Core calls exactly once. */
	if (evidence.released)
		return evidence.restore_error;
	evidence.release_calls++;
	evidence.release_begin_ns = ktime_get_ns();
	/* Failure exits in acquire are timestamped by release without more I/O. */
	if (!evidence.acquire_end_ns)
		evidence.acquire_end_ns = evidence.release_begin_ns;
	if (a->map) {
		iounmap(a->map);
		a->map = NULL;
		evidence.mapped = false;
	}
	if (evidence.region_owned) {
		release_mem_region(CCB_PHYS, CCB_MAP_BYTES);
		evidence.region_owned = false;
	}
	/* Both mapping and exclusive region are gone BEFORE runtime PM enable. */
	if (evidence.rpm_disabled) {
		pm_runtime_enable(a->owner);
		evidence.enable_calls++;
		evidence.rpm_disabled = false;
	}
	if (a->owner && evidence.before.valid) {
		sample_rpm(a->owner, &evidence.after);
		if (evidence.after.disable_depth != evidence.before.disable_depth ||
		    evidence.after.enabled != evidence.before.enabled ||
		    (evidence.disable_calls && !rpm_quiet(&evidence.after)))
			evidence.restore_error = -EIO;
	}
	if (evidence.disable_calls != evidence.enable_calls)
		evidence.restore_error = -EIO;
	if (evidence.device_locked) {
		device_unlock(a->owner);
		evidence.device_locked = false;
	}
	if (evidence.owner_referenced) {
		put_device(a->owner);
		evidence.owner_referenced = false;
	}
	a->owner = NULL;
	a->spm = NULL;
	if (evidence.sleep_locked) {
		unlock_system_sleep(a->sleep_flags);
		evidence.sleep_locked = false;
	}
	evidence.released = true;
	evidence.release_end_ns = ktime_get_ns();
	return evidence.restore_error;
}

static const struct ccb_prestart_ops adapter_ops = {
	.acquire = adapter_acquire,
	.check_off = adapter_check_off,
	.read1280 = adapter_read1280,
	.write1280 = adapter_write1280,
	.barrier = adapter_barrier,
	.release = adapter_release,
};

static size_t format_rpm(char *buf, size_t size, const char *p, const struct rpm_sample *s)
{
	return scnprintf(buf, size,
		"%s_valid=%u\n%s_ns=%llu\n%s_enabled=%u\n%s_suspended=%u\n"
		"%s_disable_depth=%u\n%s_status=%d\n%s_usage=%d\n%s_children=%d\n"
		"%s_error=%d\n%s_request_pending=%u\n%s_deferred_resume=%u\n%s_idle=%u\n",
		p, s->valid, p, s->ns, p, s->enabled, p, s->suspended, p, s->disable_depth,
		p, s->status, p, s->usage, p, s->children, p, s->error, p, s->request_pending,
		p, s->deferred_resume, p, s->idle);
}

static int format_status(void)
{
	unsigned int i;
	size_t n = 0;

#define FIELD_FMT(key, fmt, value) \
	do { n += scnprintf(evidence.status + n, sizeof(evidence.status) - n, \
			    key "=" fmt "\n", (value)); } while (0)
#define FIELD_U(key, value) FIELD_FMT(key, "%u", (unsigned int)(value))
#define FIELD_I(key, value) FIELD_FMT(key, "%d", (int)(value))
#define FIELD_N(key, value) FIELD_FMT(key, "%llu", (unsigned long long)(value))
#define FIELD_Z(key, value) FIELD_FMT(key, "%zu", (size_t)(value))
#define FIELD_S(key, value) FIELD_FMT(key, "%s", (value))
	FIELD_U("version", 1);
	FIELD_S("candidate", "offline-native-cold-first-boot-v1");
	FIELD_S("state", evidence.attempted ? "attempt-finished" : "inert");
	FIELD_U("frozen", 1);
	FIELD_U("run_test", run_test);
	FIELD_U("allow_write", allow_write);
	FIELD_U("cold_first_boot", cold_first_boot);
	FIELD_U("cold_mode_explicit", 1);
	FIELD_U("native_boot_history_observed", 0);
	FIELD_U("native_private_claim_observed", 0);
	FIELD_U("first_release_checks", first_release_checks);
	FIELD_I("first_release_error", first_release_error);
	FIELD_U("cold_before_b_attempted", cold_state.before_b_attempted);
	FIELD_U("cold_before_stable", cold_state.before_stable);
	FIELD_Z("cold_before_b_valid_bytes", cold_state.before_b_valid_bytes);
	FIELD_I("cold_before_b_read_error", cold_state.before_b_read_error);
	FIELD_I("cold_before_b_length_error", cold_state.before_b_length_error);
	FIELD_I("cold_before_compare_error", cold_state.before_compare_error);
	FIELD_U("attempted", evidence.attempted);
	FIELD_I("result", evidence.result);
	FIELD_U("released", evidence.released);
	FIELD_N("started_ns", evidence.started_ns);
	FIELD_N("finished_ns", evidence.finished_ns);
	FIELD_N("acquire_begin_ns", evidence.acquire_begin_ns);
	FIELD_N("acquire_end_ns", evidence.acquire_end_ns);
	FIELD_N("release_begin_ns", evidence.release_begin_ns);
	FIELD_N("release_end_ns", evidence.release_end_ns);
	FIELD_S("ccb_physical", "0x8e0c5000");
	FIELD_U("map_bytes", CCB_MAP_BYTES);
	FIELD_U("copy_bytes", CCB_BYTES);
	FIELD_U("machine_checked", evidence.machine_checked);
	FIELD_U("geometry_checked", evidence.geometry_checked);
	FIELD_U("owner_driver_checked", evidence.owner_driver_checked);
	FIELD_U("domain_checked", evidence.domain_checked);
	FIELD_U("spm_lookup_attempted", evidence.spm_lookup_attempted);
	FIELD_U("rpm_gate_attempted", evidence.rpm_gate_attempted);
	FIELD_U("region_attempted", evidence.region_attempted);
	FIELD_U("map_attempted", evidence.map_attempted);
	FIELD_U("owner_matches", evidence.owner_matches);
	FIELD_U("bank_matches", evidence.bank_matches);
	FIELD_U("enabled_dt_domain_consumers", evidence.domain_matches);
	FIELD_U("domain_provider_phandle", evidence.domain_provider_phandle);
	FIELD_U("domain_index", evidence.domain_index);
	FIELD_I("machine_error", evidence.machine_error);
	FIELD_I("geometry_error", evidence.geometry_error);
	FIELD_I("owner_error", evidence.owner_error);
	FIELD_I("gate_error", evidence.gate_error);
	FIELD_I("region_error", evidence.region_error);
	FIELD_I("map_error", evidence.map_error);
	FIELD_I("restore_error", evidence.restore_error);
	FIELD_U("disable_calls", evidence.disable_calls);
	FIELD_U("enable_calls", evidence.enable_calls);
	FIELD_U("release_calls", evidence.release_calls);
	FIELD_U("read_attempts", evidence.read_attempts);
	FIELD_U("off_checks", evidence.off_checks);
	FIELD_U("write_calls", evidence.write_calls);
	FIELD_U("mmio_write_calls", evidence.mmio_write_calls);
	FIELD_U("mmio_write_bytes", evidence.mmio_write_bytes);
	FIELD_U("barrier_calls", evidence.barrier_calls);
	FIELD_N("barrier_ns", evidence.barrier_ns);
	FIELD_U("sleep_locked", evidence.sleep_locked);
	FIELD_U("device_locked", evidence.device_locked);
	FIELD_U("owner_referenced", evidence.owner_referenced);
	FIELD_U("rpm_disabled", evidence.rpm_disabled);
	FIELD_U("region_owned", evidence.region_owned);
	FIELD_U("mapped", evidence.mapped);
	FIELD_U("runtime_publish_calls", 0);
	FIELD_U("pm_disable_check_resume", 0);
	FIELD_U("hardware_admitted", 0);
	FIELD_U("SIM1_READY_confirmed", 0);
	FIELD_U("core_attempt_claim", atomic_read(&core_state.attempt_claim));
	FIELD_I("core_result", core_state.result);
	FIELD_U("core_preimage", core_state.preimage);
	FIELD_U("core_acquire_attempted", core_state.acquire_attempted);
	FIELD_U("core_resources_acquired", core_state.resources_acquired);
	FIELD_U("core_release_attempted", core_state.release_attempted);
	FIELD_U("core_initial_off_attempted", core_state.initial_off_attempted);
	FIELD_U("core_prewrite_off_attempted", core_state.prewrite_off_attempted);
	FIELD_U("core_postread_off_attempted", core_state.postread_off_attempted);
	FIELD_U("core_before_attempted", core_state.before_attempted);
	FIELD_U("core_write_attempted", core_state.write_attempted);
	FIELD_U("core_barrier_attempted", core_state.barrier_attempted);
	FIELD_U("core_readback_attempted", core_state.readback_attempted);
	FIELD_U("core_recovery_required", core_state.recovery_required);
	FIELD_U("core_completed", core_state.completed);
	FIELD_U("core_noop", core_state.noop);
	FIELD_U("core_write_attempts", core_state.write_attempts);
	FIELD_Z("core_before_valid_bytes", core_state.before_valid_bytes);
	FIELD_Z("core_write_done_bytes", core_state.write_done_bytes);
	FIELD_Z("core_readback_valid_bytes", core_state.readback_valid_bytes);
	FIELD_I("core_argument_error", core_state.argument_error);
	FIELD_I("core_builder_error", core_state.builder_error);
	FIELD_I("core_acquire_error", core_state.acquire_error);
	FIELD_I("core_release_error", core_state.release_error);
	FIELD_I("core_initial_off_error", core_state.initial_off_error);
	FIELD_I("core_prewrite_off_error", core_state.prewrite_off_error);
	FIELD_I("core_postread_off_error", core_state.postread_off_error);
	FIELD_I("core_before_read_error", core_state.before_read_error);
	FIELD_I("core_before_length_error", core_state.before_length_error);
	FIELD_I("core_preimage_error", core_state.preimage_error);
	FIELD_I("core_write_error", core_state.write_error);
	FIELD_I("core_write_length_error", core_state.write_length_error);
	FIELD_I("core_barrier_error", core_state.barrier_error);
	FIELD_I("core_readback_read_error", core_state.readback_read_error);
	FIELD_I("core_readback_length_error", core_state.readback_length_error);
	FIELD_I("core_readback_compare_error", core_state.readback_compare_error);
	FIELD_Z("image_valid_bytes", evidence.image_valid_bytes);
	FIELD_U("write_attempted", evidence.write.attempted);
	FIELD_N("write_begin_ns", evidence.write.begin_ns);
	FIELD_N("write_end_ns", evidence.write.end_ns);
	n += format_rpm(evidence.status + n, sizeof(evidence.status) - n, "rpm_before", &evidence.before);
	n += format_rpm(evidence.status + n, sizeof(evidence.status) - n, "rpm_gated", &evidence.gated);
	n += format_rpm(evidence.status + n, sizeof(evidence.status) - n, "rpm_after", &evidence.after);
	for (i = 0; i < ARRAY_SIZE(evidence.off); ++i) {
		const struct off_sample *s = &evidence.off[i];
		n += scnprintf(evidence.status + n, sizeof(evidence.status) - n,
			"off%u_attempted=%u\noff%u_ns=%llu\noff%u_valid_mask=%u\n"
			"off%u_status=0x%x\noff%u_control=0x%x\noff%u_isolation=0x%x\noff%u_error=%d\n",
			i, s->attempted, i, s->ns, i, s->valid, i, s->status, i, s->control,
			i, s->isolation, i, s->error);
	}
	for (i = 0; i < ARRAY_SIZE(evidence.reads); ++i) {
		const struct io_sample *s = &evidence.reads[i];
		n += scnprintf(evidence.status + n, sizeof(evidence.status) - n,
			"read%u_attempted=%u\nread%u_begin_ns=%llu\nread%u_end_ns=%llu\n",
			i, s->attempted, i, s->begin_ns, i, s->end_ns);
	}
#undef FIELD_S
#undef FIELD_Z
#undef FIELD_N
#undef FIELD_I
#undef FIELD_U
#undef FIELD_FMT
	/* Truncation must never produce a published, apparently valid record. */
	if (n >= sizeof(evidence.status) - 1)
		return -EOVERFLOW;
	evidence.status_len = n;
	return 0;
}

static ssize_t evidence_read(struct file *file, char __user *buf, size_t count, loff_t *pos)
{
	unsigned long index = (unsigned long)file->private_data;
	const u8 *data;
	size_t length;

	if (!smp_load_acquire(&evidence.finalized))
		return -EAGAIN;
	switch (index) {
	case 0:
		return simple_read_from_buffer(buf, count, pos, evidence.status, evidence.status_len);
	case 1:
		data = core_state.before;
		length = core_state.before_valid_bytes;
		break;
	case 2:
        data = cold_state.before_b;
        length = cold_state.before_b_valid_bytes;
        break;
    case 3:
		/* CPU-built intended image; NEVER describe this as an actual read. */
		data = core_state.image;
		length = evidence.image_valid_bytes;
		break;
	case 4:
		data = core_state.readback;
		length = core_state.readback_valid_bytes;
		break;
	default:
		return -EINVAL;
	}
	if (length > CCB_BYTES)
		return -EOVERFLOW;
	return simple_read_from_buffer(buf, count, pos, data, length);
}
static const struct file_operations evidence_fops = {
	.owner = THIS_MODULE, .open = simple_open, .read = evidence_read, .llseek = default_llseek,
};

/* n104: the former module init, unchanged; the stage "cold" (stages.inc). */
int __cold a22x_cold_stage(void)
{
	static const char * const names[] = {
		"status", "control-before-a", "control-before-b", "control-image", "control-after"
	};
	unsigned long i;
	int ret;

	BUILD_BUG_ON(CCB_BYTES != A22X_CCB_CONTROL_SIZE);
	evidence.result = -ENODATA;
	for (i = 0; i < ARRAY_SIZE(evidence.off); ++i)
		evidence.off[i].error = -ENODATA;
	/* Reserve EVERY endpoint before the core, PM, or MMIO can be reached.
	 * Readers see -EAGAIN until the release-store below publishes CPU RAM.
	 */
	debug_root = debugfs_create_dir("a22x-ccb-cold-init", NULL);
	if (IS_ERR_OR_NULL(debug_root))
		return debug_root ? PTR_ERR(debug_root) : -ENOMEM;
	for (i = 0; i < ARRAY_SIZE(names); ++i) {
		struct dentry *file = debugfs_create_file(names[i], 0400, debug_root,
						 (void *)i, &evidence_fops);
		if (IS_ERR_OR_NULL(file)) {
			ret = file ? PTR_ERR(file) : -ENOMEM;
			debugfs_remove_recursive(debug_root);
			return ret;
		}
	}
	if (run_test && allow_write && cold_first_boot) {
		evidence.attempted = true;
		evidence.started_ns = ktime_get_ns();
		evidence.result = ccb_cold_run(&cold_state, &adapter_ops, &adapter);
		/* acquire_attempted implies a complete successful builder. */
		if (core_state.acquire_attempted && !core_state.builder_error)
			evidence.image_valid_bytes = CCB_BYTES;
		evidence.finished_ns = ktime_get_ns();
	}
	if (evidence.sleep_locked || evidence.device_locked ||
	    evidence.owner_referenced || evidence.rpm_disabled ||
	    evidence.region_owned || evidence.mapped || adapter.map ||
	    adapter.owner || adapter.spm ||
	    (core_state.acquire_attempted && !evidence.released))
		/* Preserve RAM, but do not publish without COMPLETE release. */
		return 0;
	ret = format_status();
	if (ret) {
		/* Loader failure here would discard possible mutation evidence.
		 * This deliberately incomplete failure record MUST fail audit;
		 * core results/flags and actual binary buffers remain untouched.
		 */
		evidence.status_len = scnprintf(evidence.status, sizeof(evidence.status),
			"version=1\ncandidate=offline-native-cold-first-boot-v1\n"
			"state=status-format-failed\nfrozen=1\naudit_reject=1\n"
			"status_format_error=%d\n", ret);
	}
	/* Inert metadata or COMPLETE release only; file reads are CPU-only. */
	smp_store_release(&evidence.finalized, true);
	/* Loader success is NOT experiment PASS. Failure evidence stays frozen. */
	return 0;
}

/* n104: the former module exit (the starter removed the module right after its
 * init); the stage "cold-exit". __exit was .exit.text, __cold and notrace. */
void __cold notrace a22x_cold_exit_stage(void)
{
	debugfs_remove_recursive(debug_root);
}
/* Was: "Explicit cold first-release CCB init: two stable preimages, fixed1280
 * image, frozen evidence". The image is a22x_ccb_control_image() of ccb_kernel.c,
 * built from the CCB rows of gear 4 (ccb_gear.h); the preimages are the two reads
 * of the CCB just before the write, on this start. Nothing recorded. */
