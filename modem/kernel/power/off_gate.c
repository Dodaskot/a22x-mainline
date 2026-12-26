// SPDX-License-Identifier: GPL-2.0-only
/* Owner/RPM/OFF gate extracted from the qualified parked CCB initializer.
 * This helper maps no CCB memory and writes no modem, SPM or PMIC register.
 * The caller must separately prove sole LIVE genpd ownership and exclude
 * other controllers. __pm_runtime_disable(false) requests no resume, but
 * drains work already in flight; quiet checks precede and follow it.
 */
#include <linux/device.h>
#include <linux/err.h>
#include <linux/ktime.h>
#include <linux/mfd/syscon.h>
#include <linux/of.h>
#include <linux/of_platform.h>
#include <linux/platform_device.h>
#include <linux/pm_runtime.h>
#include <linux/regmap.h>
#include <linux/seq_file.h>
#include <linux/suspend.h>
#include "off_gate.h"

#if !IS_ENABLED(CONFIG_PM) || !IS_ENABLED(CONFIG_PM_SLEEP)
#error "This gate requires real runtime PM and system-sleep locking"
#endif
#define OWNER_COMPAT "mediatek,mt6833-modem-power"
#define OWNER_DRIVER "mt6833-modem-power"

static void sample_rpm(struct device *dev, struct a22x_off_gate_rpm_sample *s)
{
	unsigned long flags;
	s->ns = ktime_get_ns();
	spin_lock_irqsave(&dev->power.lock, flags);
	s->enabled = pm_runtime_enabled(dev);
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

static bool rpm_quiet(const struct a22x_off_gate_rpm_sample *s)
{
	return s->valid && s->suspended && !s->usage && !s->children &&
	       !s->error && !s->request_pending && !s->deferred_resume && !s->idle;
}

static struct device *find_owner(struct a22x_off_gate_evidence *e)
{
	struct device_node *node, *chosen = NULL;
	struct platform_device *pdev;
	for_each_compatible_node(node, NULL, OWNER_COMPAT) {
		if (!of_device_is_available(node))
			continue;
		e->owner_matches++;
		if (!chosen)
			chosen = of_node_get(node);
	}
	if (e->owner_matches != 1 || !chosen || !of_device_is_available(chosen)) {
		of_node_put(chosen);
		return ERR_PTR(-ENODEV);
	}
	pdev = of_find_device_by_node(chosen);
	of_node_put(chosen);
	return pdev ? &pdev->dev : ERR_PTR(-ENODEV);
}

static int check_domain_consumers(struct device *owner,
				  struct a22x_off_gate_evidence *e)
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
	e->domain_index = owned.args[0];
	e->domain_provider_phandle = owned.np->phandle;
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
				e->domain_matches++;
				if (node != owner->of_node)
					ret = -EBUSY;
			}
			of_node_put(parsed_domain.np);
			if (ret)
				goto out_node;
		}
	}
	ret = e->domain_matches == 1 ? 0 : -EBUSY;
	goto out;
out_node:
	of_node_put(node);
out:
	of_node_put(owned.np);
	return ret;
}

int a22x_off_gate_check(struct a22x_off_gate *a, struct a22x_off_gate_evidence *e)
{
	struct a22x_off_gate_sample *s;
	int ret;
	if (!a || !e)
		return -EINVAL;
	if (!a->owner || !a->spm || !e->sleep_locked || !e->device_locked ||
	    !e->owner_referenced || !e->rpm_disabled || e->released)
		return e->check_error = -EPERM;
	if (e->off_checks >= A22X_OFF_GATE_MAX_CHECKS)
		return e->check_error = -EOVERFLOW;
	s = &e->off[e->off_checks++];
	s->attempted = true;
	s->ns = ktime_get_ns();
	ret = regmap_read(a->spm, 0x16c, &s->status);
	if (ret)
		goto out;
	s->valid |= BIT(0);
	ret = regmap_read(a->spm, 0x300, &s->control);
	if (ret)
		goto out;
	s->valid |= BIT(1);
	ret = regmap_read(a->spm, 0x398, &s->isolation);
	if (ret)
		goto out;
	s->valid |= BIT(2);
	ret = !(s->status & BIT(0)) &&
	      !(s->control & (BIT(0) | BIT(2))) &&
	      (s->isolation & GENMASK(1, 0)) == GENMASK(1, 0) ? 0 : -EBUSY;
out:
	s->error = ret;
	e->check_error = ret;
	return ret;
}

int a22x_off_gate_acquire(struct a22x_off_gate *a, struct a22x_off_gate_evidence *e)
{
	struct device *owner;
	int ret;
	if (!a || !e)
		return -EINVAL;
	if (e->attempted || a->owner || a->spm)
		return -EALREADY;
	e->attempted = true;
	e->acquire_begin_ns = ktime_get_ns();
	e->machine_checked = true;
	if (!of_machine_is_compatible("samsung,a22x")) {
		ret = -ENODEV;
		goto out;
	}
	a->sleep_flags = lock_system_sleep();
	e->sleep_locked = true;
	owner = find_owner(e);
	if (IS_ERR(owner)) {
		ret = PTR_ERR(owner);
		goto out;
	}
	a->owner = owner;
	e->owner_referenced = true;
	device_lock(owner);
	e->device_locked = true;
	e->owner_driver_checked = true;
	if (!owner->driver || strcmp(owner->driver->name, OWNER_DRIVER) ||
	    owner->driver->owner || !owner->driver->suppress_bind_attrs || !owner->pm_domain) {
		ret = -ENODEV;
		goto out;
	}
	e->domain_checked = true;
	ret = check_domain_consumers(owner, e);
	if (ret)
		goto out;
	a->spm = syscon_regmap_lookup_by_phandle(owner->of_node, "mediatek,spm");
	if (IS_ERR(a->spm)) {
		ret = PTR_ERR(a->spm);
		a->spm = NULL;
		goto out;
	}
	sample_rpm(owner, &e->before);
	if (!rpm_quiet(&e->before) || !e->before.enabled || e->before.disable_depth) {
		ret = -EBUSY;
		goto out;
	}
	__pm_runtime_disable(owner, false);
	e->rpm_disabled = true;
	e->disable_calls++;
	sample_rpm(owner, &e->gated);
	if (!rpm_quiet(&e->gated) || e->gated.enabled ||
	    e->gated.disable_depth != e->before.disable_depth + 1) {
		ret = -EBUSY;
		goto out;
	}
	ret = a22x_off_gate_check(a, e);
	if (!ret)
		e->acquired = true;
out:
	e->acquire_error = ret;
	e->acquire_end_ns = ktime_get_ns();
	return ret;
}

int a22x_off_gate_release(struct a22x_off_gate *a, struct a22x_off_gate_evidence *e)
{
	if (!a || !e || !e->attempted)
		return -EINVAL;
	if (e->released)
		return e->restore_error;
	e->release_calls++;
	e->release_begin_ns = ktime_get_ns();
	if (e->rpm_disabled) {
		pm_runtime_enable(a->owner);
		e->enable_calls++;
		e->rpm_disabled = false;
	}
	if (a->owner && e->before.valid) {
		sample_rpm(a->owner, &e->after);
		if (e->after.disable_depth != e->before.disable_depth ||
		    e->after.enabled != e->before.enabled ||
		    (e->disable_calls && !rpm_quiet(&e->after)))
			e->restore_error = -EIO;
	}
	if (e->disable_calls != e->enable_calls)
		e->restore_error = -EIO;
	if (e->device_locked) {
		device_unlock(a->owner);
		e->device_locked = false;
	}
	if (e->owner_referenced) {
		put_device(a->owner);
		e->owner_referenced = false;
	}
	a->owner = NULL;
	a->spm = NULL;
	if (e->sleep_locked) {
		unlock_system_sleep(a->sleep_flags);
		e->sleep_locked = false;
	}
	e->released = true;
	e->release_end_ns = ktime_get_ns();
	return e->restore_error;
}

static void show_rpm(struct seq_file *s, const char *p, const char *name,
		     const struct a22x_off_gate_rpm_sample *r)
{
	seq_printf(s, "%s.rpm.%s=%u,%llu,%u,%u,%u,%d,%d,%d,%d,%u,%u,%u\n",
		p, name, r->valid, r->ns, r->enabled, r->suspended,
		r->disable_depth, r->status, r->usage, r->children, r->error,
		r->request_pending, r->deferred_resume, r->idle);
}

void a22x_off_gate_show(struct seq_file *s, const char *p,
			const struct a22x_off_gate_evidence *e)
{
	unsigned int i;
#define U(field) seq_printf(s, "%s." #field "=%u\n", p, e->field)
#define I(field) seq_printf(s, "%s." #field "=%d\n", p, e->field)
#define N(field) seq_printf(s, "%s." #field "=%llu\n", p, e->field)
	U(attempted); U(acquired); U(released);
	U(machine_checked); U(owner_driver_checked); U(domain_checked);
	U(sleep_locked); U(device_locked); U(owner_referenced); U(rpm_disabled);
	U(owner_matches); U(domain_matches); U(domain_index); U(domain_provider_phandle);
	U(disable_calls); U(enable_calls); U(release_calls); U(off_checks);
	I(acquire_error); I(check_error); I(restore_error);
	N(acquire_begin_ns); N(acquire_end_ns); N(release_begin_ns); N(release_end_ns);
	show_rpm(s, p, "before", &e->before);
	show_rpm(s, p, "gated", &e->gated);
	show_rpm(s, p, "after", &e->after);
	for (i = 0; i < e->off_checks && i < A22X_OFF_GATE_MAX_CHECKS; i++) {
		const struct a22x_off_gate_sample *o = &e->off[i];
		seq_printf(s, "%s.off.%u=%u,%llu,%u,%08x,%08x,%08x,%d\n",
			p, i, o->attempted, o->ns, o->valid, o->status,
			o->control, o->isolation, o->error);
	}
#undef U
#undef I
#undef N
}
