// SPDX-License-Identifier: GPL-2.0-only
/* Fixed MT6833 saved-selector restore and bounded diagnostic reads.
 * C18 adds one board-specific, verified secure flight/TOP pulse around those saved writes.
 * Controller initialization and stale-valid recovery are absent.
 */
#include <linux/module.h>
#include <linux/clk.h>
#include <linux/mutex.h>
#include <linux/notifier.h>
#include <linux/seq_file.h>
#include <linux/mfd/mt6397/core.h>
#include <linux/regmap.h>
#include "off_gate.h"
#include "restore_order_core.h"
#include "c18_edge_core.h"
#include <linux/mfd/syscon.h>
#include <linux/arm-smccc.h>
#include <linux/clk-provider.h>
#include <linux/debugfs.h>
#include <linux/delay.h>
#include <linux/io.h>
#include <linux/ioport.h>
#include <linux/ktime.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/of_platform.h>
#include <linux/platform_device.h>
#include <linux/pm_wakeup.h>
#include <linux/slab.h>
#include <linux/spmi.h>
#include <linux/suspend.h>
#include <linux/uaccess.h>
#include <linux/utsname.h>
#include "pmif_read_core.h"
/* n105 (W06 step 3): this file is a part of the module a22x_ccci_modem. Its
 * former init is the first stage, "power", run by the module's init
 * (stages.inc), where the starter inserted power-restore.ko first of all.
 * The module notifier which watched the later modules by name is replaced by
 * the stage control telling a22x_power_stage_event() which stage is coming. */
#include "../owner/stages.h"
#include "../stage_order.h"
#include "power_stage.h"

#define OBS_NAME "a22x_mt6315_restore"
#define CLOCKS 3
/* n105: one run_test parameter for the stages of the merged module. Was:
 * "Fresh-boot saved-selector capture only; restore commands are separately bounded" */
#define run_test a22x_owner_run_test
static bool allow_restore;
module_param(allow_restore, bool, 0400);
MODULE_PARM_DESC(allow_restore, "Immutable permission for one cold saved-selector restore; no caller voltage API");

static const char * const clock_names[CLOCKS] = {
 "pmif_sys_ck", "pmif_tmr_ck", "spmimst_clk_mux"
};
static const char * const expected_clock_names[CLOCKS] = {
 "ifrao_pmic_ap", "ifrao_pmic_tmr", "spmi_mst_sel"
};
static const char * const field_names[PMIF_FIELD_COUNT] = {
 "hwcid_l", "hwcid_h", "swcid_l", "swcid_h", "buck_top_con0",
 "buck1_rg", "buck1_rg_lsb", "buck4_rg", "buck4_rg_lsb",
 "buck1_da", "buck1_da_lsb", "buck1_dbg4", "buck4_da",
 "buck4_da_lsb", "buck4_dbg4"
};
struct clock_evidence {
 struct clk *clk;
 char name[64], parent_before[64], parent_after[64];
 unsigned long rate_before, rate_after;
 bool got, before_valid, enabled_before, enabled_after, enable_ok;
 int enable_error;
};
struct sample_set {
 struct pmif_read_evidence read[2][PMIF_FIELD_COUNT];
 unsigned int attempted, commands, valid_clears;
 u32 hwcid, swcid;
 bool identity_ok, id_stable, complete;
 int error;
};
struct vpu_sample {
 u32 hwcid, swcid, rg, da;
 u64 begin_ns, end_ns;
 int error;
 bool complete;
};
struct restore_epoch {
 unsigned int number;
 bool accepted, complete, quarantined, vpu_write_attempted;
 int error, vpu_write_error;
 u64 begin_ns, end_ns;
 struct sample_set before, after;
 struct pmif_write_evidence writes[2];
 struct pmif_read_evidence readbacks[2];
 struct vpu_sample vpu_before, vpu_after;
 struct a22x_off_gate_evidence gate;
 struct restore_order_evidence order;
};
struct active_snapshot {
 unsigned int number;
 bool accepted, complete;
 int error;
 u64 begin_ns, end_ns;
 struct sample_set sample;
 struct vpu_sample vpu[2];
};
static DEFINE_MUTEX(operation_lock);
static atomic_t runtime_present = ATOMIC_INIT(0);
static atomic_t ccci_seen = ATOMIC_INIT(0);
static atomic_t first_seen = ATOMIC_INIT(0);
static struct platform_device *vpu_device;
static struct regmap *vpu_map;
static struct sample_set initial;
static struct vpu_sample initial_vpu[2];
static struct a22x_off_gate_evidence initial_gate;
static struct restore_epoch epochs[3];
static struct restore_order_state order_state;
static struct active_snapshot snapshots[2];
static unsigned int snapshot_count;
static bool defaults_saved, permanently_quarantined;
static bool initial_exports_absent;
static u8 saved_buck1, saved_buck4, saved_vpu;
static struct {
 struct device_node *node;
 struct resource pmif, master;
 bool pmif_owned, master_owned, topology_ok, resources_ok;
 bool retained, capture_complete, identity_ok, id_stable, last_idle;
 bool quarantined, ready;
 unsigned int spmi_dt_nodes_checked, reads_attempted, commands, valid_clears;
 unsigned int clocks_got, clocks_enabled;
 u32 hwcid, swcid;
 int error;
 const char *phase;
 struct clock_evidence clocks[CLOCKS];
 struct wakeup_source *wake;
 void __iomem *base;
 struct pmif_read_evidence read[2][PMIF_FIELD_COUNT];
 struct dentry *dir;
 char *status;
 size_t status_len;
} obs;

static u32 mmio_read(void *ctx, u32 offset)
{
 return readl((void __iomem *)ctx + offset);
}
static void mmio_write(void *ctx, u32 offset, u32 value)
{
 writel(value, (void __iomem *)ctx + offset);
}
static u64 monotonic_us(void *ctx)
{
 (void)ctx;
 return ktime_get_ns() / 1000;
}
static void poll_delay(void *ctx)
{
 (void)ctx;
 udelay(2);
}

/* This discovers compatible DT-backed controllers as well as clients: both embed dev
 * first. Only dev is inspected/dropped, never any spmi_device-only member.
 * The host wrapper must independently require an empty /sys/bus/spmi/devices.
 */
static int no_spmi_devices(void)
{
 struct device_node *np;
 struct spmi_device *sdev;
 for_each_node_with_property(np, "compatible") {
  sdev = spmi_find_device_by_of_node(np);
  obs.spmi_dt_nodes_checked++;
  if (sdev) {
   spmi_device_put(sdev);
   of_node_put(np);
   return -EBUSY;
  }
 }
 return 0;
}

static int check_topology(void)
{
 struct platform_device *pdev;
 struct device_node *child;
 const char *status;
 u32 start, channel, child_reg[4];
 int ret;

 if (!obs.node || !of_device_is_compatible(obs.node, "mediatek,mt6833-pmif-m") ||
     of_property_read_string(obs.node, "status", &status) || strcmp(status, "disabled") ||
     of_device_is_available(obs.node))
  return -ENODEV;
 if (of_property_read_u32(obs.node, "swinf_ch_start", &start) || start != 4 ||
     of_property_read_u32(obs.node, "ap_swinf_no", &channel) || channel != 2)
  return -EINVAL;
 pdev = of_find_device_by_node(obs.node);
 if (pdev) { /* Even an unbound platform device is an unexpected owner. */
  put_device(&pdev->dev);
  return -EBUSY;
 }
 child = of_get_child_by_name(obs.node, "mt6315");
 if (!child)
  return -ENODEV;
 ret = !of_device_is_compatible(child, "mediatek,mt6315") ||
       of_property_count_u32_elems(child, "reg") != 4 ||
       of_property_read_u32_array(child, "reg", child_reg, 4) ||
       child_reg[0] != 3 || child_reg[1] != 0 || child_reg[2] != 0xb || child_reg[3] != 1;
 of_node_put(child);
 if (ret)
  return -EINVAL;
 return no_spmi_devices();
}

static int acquire_resources(void)
{
 struct resource mpu;
 int ret;
 if (of_property_match_string(obs.node, "reg-names", "pmif") != 0 ||
     of_property_match_string(obs.node, "reg-names", "pmifmpu") != 1 ||
     of_property_match_string(obs.node, "reg-names", "spmimst") != 2)
  return -EINVAL;
 ret = of_address_to_resource(obs.node, 0, &obs.pmif);
 if (ret) return ret;
 ret = of_address_to_resource(obs.node, 1, &mpu);
 if (ret) return ret;
 ret = of_address_to_resource(obs.node, 2, &obs.master);
 if (ret) return ret;
 if (obs.pmif.start != 0x10027000 || resource_size(&obs.pmif) != 0x8ff ||
     mpu.start != 0x10027900 || resource_size(&mpu) != 0x500 ||
     obs.master.start != 0x10029000 || resource_size(&obs.master) != 0x100)
  return -EINVAL;
 obs.resources_ok = true;
 if (!request_mem_region(obs.pmif.start, resource_size(&obs.pmif), OBS_NAME))
  return -EBUSY;
 obs.pmif_owned = true;
 if (!request_mem_region(obs.master.start, resource_size(&obs.master), OBS_NAME))
  return -EBUSY;
 obs.master_owned = true;
 obs.base = ioremap(obs.pmif.start, resource_size(&obs.pmif));
 return obs.base ? 0 : -ENOMEM;
}

static void clock_snapshot(struct clock_evidence *c, bool after)
{
 struct clk *parent = clk_get_parent(c->clk);
 const char *parent_name = parent ? __clk_get_name(parent) : "none";
 if (after) {
  c->enabled_after = __clk_is_enabled(c->clk);
  c->rate_after = clk_get_rate(c->clk);
  strscpy(c->parent_after, parent_name, sizeof(c->parent_after));
 } else {
  c->enabled_before = __clk_is_enabled(c->clk);
  c->rate_before = clk_get_rate(c->clk);
  strscpy(c->parent_before, parent_name, sizeof(c->parent_before));
  c->before_valid = true;
 }
}

static int acquire_clocks(void)
{
 unsigned int i;
 int ret;
 /* Snapshot all three before enabling any; never set parent/rate/policy. */
 for (i = 0; i < CLOCKS; i++) {
  struct clock_evidence *c = &obs.clocks[i];
  c->clk = of_clk_get_by_name(obs.node, clock_names[i]);
  if (IS_ERR(c->clk)) {
   ret = PTR_ERR(c->clk);
   c->clk = NULL;
   return ret;
  }
  c->got = true;
  obs.clocks_got++;
  strscpy(c->name, __clk_get_name(c->clk), sizeof(c->name));
  clock_snapshot(c, false);
  if (strcmp(c->name, expected_clock_names[i]))
   return -ENODEV;
 }
 /* Reboot-only ownership starts BEFORE the first enable attempt: a failed
  * clock provider operation may have changed state before returning.
  * spmi_mst_sel is a nongating software count; reboot-only lifetime is a
  * conservative ownership choice, not proof that disable gates hardware.
  */
 __module_get(THIS_MODULE);
 obs.retained = true;
 for (i = 0; i < CLOCKS; i++) {
  struct clock_evidence *c = &obs.clocks[i];
  c->enable_error = clk_prepare_enable(c->clk);
  if (c->enable_error)
   return c->enable_error;
  c->enable_ok = true;
  obs.clocks_enabled++;
 }
 return 0;
}

/* n105: the former module notifier. The modules it watched by name are stages
 * of this module now: a22x_ccci_memory_prep is "prep", a22x_ccci_first_hs1
 * "hs1", a22x_ccci_runtime_probe "runtime" (the three a22x_ccci_* modules);
 * a22x_ccb_cold_init ("cold", "cold-exit") was none of them. A module was
 * COMING before its init ran and GOING when its init failed; the stage control
 * calls this before a stage runs (coming) and after it failed (!coming).
 * So: the rails may be restored only before "hs1" (first_seen, c18_apply) and
 * "runtime" (runtime_present); the snapshots only after "runtime". */
void a22x_power_stage_event(int stage, bool coming)
{
 if (coming && (stage == A22X_STAGE_PREP || stage == A22X_STAGE_HS1 ||
                stage == A22X_STAGE_RUNTIME))
  atomic_set(&ccci_seen, 1);
 if (coming && stage == A22X_STAGE_HS1)
  atomic_set(&first_seen, 1);
 if (stage == A22X_STAGE_RUNTIME) {
  if (coming) atomic_set(&runtime_present, 1);
  if (!coming) atomic_set(&runtime_present, 0);
 }
}

/* n105: the five names were the exports of a22x_ccci_memory_prep (reprepare,
 * build_rings, prep_verify) and of a22x_ccci_first_hs1 (cycle_claim,
 * cycle_release). Those modules are the stages "prep" and "hs1" of this one,
 * their functions are not exported, and each counts from its start on
 * (ccci_seen), as its module counted from COMING on. noinline: called as
 * before, so that the former init keeps its code. */
static noinline int require_no_ccci_exports(void)
{
 return atomic_read(&ccci_seen) ? -EBUSY : 0;
}

static int select_vpu_regmap(void)
{
 struct device_node *node;
 struct platform_device *pdev;
 struct mt6397_chip *chip;
 unsigned int matches = 0;
 for_each_compatible_node(node, NULL, "mediatek,mt6359") {
  if (!of_device_is_available(node)) continue;
  pdev = of_find_device_by_node(node);
  if (!pdev) continue;
  if (!pdev->dev.driver || strcmp(pdev->dev.driver->name, "mt6397")) {
   put_device(&pdev->dev); continue;
  }
  matches++;
  if (vpu_device) put_device(&vpu_device->dev);
  vpu_device = pdev;
 }
 if (matches != 1) return -ENODEV;
 device_lock(&vpu_device->dev);
 chip = dev_get_drvdata(&vpu_device->dev);
 if (chip && chip->regmap && chip->chip_id == MT6359_CHIP_ID)
  vpu_map = chip->regmap;
 device_unlock(&vpu_device->dev);
 return vpu_map ? 0 : -ENODEV;
}

/* Caller holds PMIC device lock, so driver data/regmap cannot be unbound. */
static int vpu_binding_valid(void)
{
 struct mt6397_chip *chip;
 if (!vpu_device || !vpu_device->dev.driver ||
     strcmp(vpu_device->dev.driver->name, "mt6397")) return -ENODEV;
 chip = dev_get_drvdata(&vpu_device->dev);
 return chip && chip->regmap == vpu_map && chip->chip_id == MT6359_CHIP_ID ? 0 : -ENODEV;
}

static int sample_vpu_locked(struct vpu_sample *s)
{
 int ret;
 s->begin_ns = ktime_get_ns();
 ret = vpu_binding_valid();
 if (ret) goto out;
 ret = regmap_read(vpu_map, 0x0008, &s->hwcid);
 if (ret) goto out;
 ret = regmap_read(vpu_map, 0x000a, &s->swcid);
 if (ret) goto out;
 if (s->hwcid < 0x5930 || s->hwcid > 0x59ff || (s->swcid >> 8) != 0x59) {
  ret = -ENODEV; goto out;
 }
 ret = regmap_read(vpu_map, 0x14ac, &s->rg);
 if (ret) goto out;
 ret = regmap_read(vpu_map, 0x14a6, &s->da);
 if (!ret) s->complete = true;
out:
 s->end_ns = ktime_get_ns();
 s->error = ret;
 return ret;
}
static int sample_vpu(struct vpu_sample *s)
{
 int ret;
 if (!vpu_device) return s->error = -ENODEV;
 device_lock(&vpu_device->dev);
 ret = sample_vpu_locked(s);
 device_unlock(&vpu_device->dev);
 return ret;
}

static struct pmif_io bus_io(void)
{
 return (struct pmif_io) { .ctx = obs.base, .read32 = mmio_read,
  .write32 = mmio_write, .now_us = monotonic_us, .delay = poll_delay };
}
static int read_evidence(u16 address, struct pmif_read_evidence *e)
{
 const struct pmif_io io = bus_io();
 int ret = pmif_read_byte(&io, address, e);
 obs.reads_attempted++;
 obs.commands += e->issued;
 obs.valid_clears += e->valid_clear;
 obs.last_idle = e->issued ? e->idle_after : (((e->admission[4] >> 1) & 7) == 0);
 return ret;
}
static int read_field(struct sample_set *s, unsigned int p, unsigned int i)
{
 struct pmif_read_evidence *e = &s->read[p][i];
 int ret = read_evidence(pmif_whitelist[i], e);
 s->attempted++;
 s->commands += e->issued;
 s->valid_clears += e->valid_clear;
 return ret;
}
static int capture_set(struct sample_set *s)
{
 unsigned int p, i;
 int ret;
 for (p = 0; p < 2; p++)
  for (i = 0; i < 4; i++) {
   ret = read_field(s, p, i);
   if (ret) goto out;
  }
 s->id_stable = true;
 for (i = 0; i < 4; i++)
  s->id_stable &= (s->read[0][i].raw_data & 255) == (s->read[1][i].raw_data & 255);
 s->hwcid = (s->read[0][0].raw_data & 255) | ((s->read[0][1].raw_data & 255) << 8);
 s->swcid = (s->read[0][2].raw_data & 255) | ((s->read[0][3].raw_data & 255) << 8);
 s->identity_ok = s->id_stable && (s->swcid >> 8) == 0x15;
 if (!s->identity_ok || (defaults_saved &&
     (s->hwcid != initial.hwcid || s->swcid != initial.swcid))) {
  ret = -ENODEV; goto out;
 }
 for (p = 0; p < 2; p++)
  for (i = 4; i < PMIF_FIELD_COUNT; i++) {
   ret = read_field(s, p, i);
   if (ret) goto out;
  }
 s->complete = true;
 ret = 0;
out:
 s->error = ret;
 return ret;
}

struct restore_context { struct restore_epoch *epoch; struct a22x_off_gate owner; };
#include "c18_native.inc"
static int restore_step_original(void *context, enum restore_stage stage)
{
 struct restore_context *ctx = context;
 struct restore_epoch *e = ctx->epoch;
 const struct pmif_io io = bus_io();
 unsigned int slot;
 u16 address;
 u8 saved;
 int ret;
 if (stage == RESTORE_RELEASE)
  return a22x_off_gate_release(&ctx->owner, &e->gate);
 if (atomic_read(&runtime_present)) return -EBUSY;
 switch (stage) {
 case RESTORE_GATE:
  ret = a22x_off_gate_acquire(&ctx->owner, &e->gate);
  if (ret) return ret;
  return check_topology();
 case RESTORE_BEFORE:
  return capture_set(&e->before);
 case RESTORE_OFF_BUCK4:
 case RESTORE_OFF_BUCK1:
 case RESTORE_OFF_VPU:
 case RESTORE_FINAL_OFF:
  return a22x_off_gate_check(&ctx->owner, &e->gate);
 case RESTORE_BUCK4_WRITE:
 case RESTORE_BUCK1_WRITE:
  slot = stage == RESTORE_BUCK4_WRITE ? 0 : 1;
  address = slot ? 0x1449 : 0x144f;
  saved = slot ? saved_buck1 : saved_buck4;
  return pmif_write_saved_byte(&io, address, saved, &e->writes[slot]);
 case RESTORE_BUCK4_READBACK:
 case RESTORE_BUCK1_READBACK:
  slot = stage == RESTORE_BUCK4_READBACK ? 0 : 1;
  address = slot ? 0x1449 : 0x144f;
  saved = slot ? saved_buck1 : saved_buck4;
  ret = read_evidence(address, &e->readbacks[slot]);
  if (ret) return ret;
  return (e->readbacks[slot].raw_data & 255) == saved ? 0 : -EIO;
 case RESTORE_VPU_WRITE:
  device_lock(&vpu_device->dev);
  ret = sample_vpu_locked(&e->vpu_before);
  if (!ret && (e->vpu_before.hwcid != initial_vpu[0].hwcid ||
               e->vpu_before.swcid != initial_vpu[0].swcid)) ret = -ENODEV;
  if (!ret) {
   e->vpu_write_attempted = true;
   ret = regmap_update_bits(vpu_map, 0x14ac, 0x7f, saved_vpu);
   e->vpu_write_error = ret;
  }
  device_unlock(&vpu_device->dev);
  return ret;
 case RESTORE_VPU_READBACK:
  ret = sample_vpu(&e->vpu_after);
  if (ret) return ret;
  return e->vpu_after.hwcid == e->vpu_before.hwcid &&
   e->vpu_after.swcid == e->vpu_before.swcid &&
   e->vpu_after.rg == ((e->vpu_before.rg & ~0x7fu) | saved_vpu) ? 0 : -EIO;
 case RESTORE_AFTER:
  /* DA/DBG4 are diagnostics; only RG bytes establish write readback. */
  ret = capture_set(&e->after);
  if (ret) return ret;
  return (e->after.read[0][5].raw_data & 255) == saved_buck1 &&
   (e->after.read[1][5].raw_data & 255) == saved_buck1 &&
   (e->after.read[0][7].raw_data & 255) == saved_buck4 &&
   (e->after.read[1][7].raw_data & 255) == saved_buck4 ? 0 : -EIO;
 default: return -EINVAL;
 }
}

static int restore_step(void *opaque, enum restore_stage stage)
{
 struct restore_context *ctx = opaque;
 int rc;

 if (stage == RESTORE_RELEASE) {
  c18_cleanup(&edge, &c18_ops, ctx);
  edge.release_error = restore_step_original(ctx, stage);
  edge.finished = true;
  if (!edge.error)
   edge.error = edge.release_error;
  return edge.release_error;
 }
 rc = c18_forward_time(&edge, &c18_ops, ctx);
 if (!rc)
  rc = restore_step_original(ctx, stage);
 if (!rc && stage == RESTORE_OFF_BUCK4)
  rc = c18_begin(&edge, &c18_ops, ctx);
 if (!rc && stage == RESTORE_FINAL_OFF)
  rc = c18_close(&edge, &c18_ops, ctx);
 if (!rc)
  rc = c18_forward_time(&edge, &c18_ops, ctx);
 if (rc)
  edge.error = rc;
 return rc;
}

static int perform_restore(unsigned int epoch)
{
 struct restore_epoch *e;
 struct restore_context context = {0};
 int ret;
 if (!epoch || epoch > 1 || epoch != order_state.attempts + 1 ||
     !defaults_saved || permanently_quarantined || snapshot_count) return -EPERM;
 e = &epochs[epoch - 1];
 /* n107: no sleep while the rails are restored (the same wakeup source as
  * the init's; it is not held between the init and the epoch) */
 if (obs.wake) __pm_stay_awake(obs.wake);
 e->number = epoch;
 e->begin_ns = ktime_get_ns();
 context.epoch = e;
 ret = restore_order_run(&order_state, epoch, restore_step, &context, &e->order);
 e->accepted = e->order.accepted;
 e->complete = e->order.complete;
 e->error = ret;
 e->quarantined = !!ret;
 e->end_ns = ktime_get_ns();
 if (ret) permanently_quarantined = true;
 if (obs.wake) __pm_relax(obs.wake);
 return ret;
}

static int perform_snapshot(unsigned int number)
{
 struct active_snapshot *s;
 int ret;
 if (!number || number > 2 || number != snapshot_count + 1 ||
     !defaults_saved || permanently_quarantined || order_state.attempts != 1 ||
     !epochs[0].complete || !atomic_read(&runtime_present)) return -EPERM;
 s = &snapshots[number - 1];
 s->accepted = true;
 s->number = number;
 snapshot_count++;
 s->begin_ns = ktime_get_ns();
 /* Active fixed reads only: no MD owner/RPM/OFF gate and no target writes. */
 ret = check_topology();
 if (!ret) ret = capture_set(&s->sample);
 if (!ret) ret = sample_vpu(&s->vpu[0]);
 if (!ret) ret = sample_vpu(&s->vpu[1]);
 if (!ret && (s->vpu[0].hwcid != initial_vpu[0].hwcid ||
              s->vpu[0].swcid != initial_vpu[0].swcid ||
              s->vpu[1].hwcid != initial_vpu[0].hwcid ||
              s->vpu[1].swcid != initial_vpu[0].swcid)) ret = -ENODEV;
 if (!ret && !atomic_read(&runtime_present)) ret = -EBUSY;
 s->error = ret;
 s->complete = !ret;
 s->end_ns = ktime_get_ns();
 if (ret) permanently_quarantined = true;
 return ret;
}

/* Only before any clock-enable attempt; retained refs/resources never unwind. */
static void release_pre_enable(void)
{
 unsigned int i;
 if (obs.retained) return;
 for (i = 0; i < CLOCKS; i++)
  if (obs.clocks[i].got) {
   clk_put(obs.clocks[i].clk);
   obs.clocks[i].clk = NULL;
   obs.clocks[i].got = false;
  }
 if (obs.base) iounmap(obs.base);
 obs.base = NULL;
 if (obs.master_owned) release_mem_region(obs.master.start, resource_size(&obs.master));
 if (obs.pmif_owned) release_mem_region(obs.pmif.start, resource_size(&obs.pmif));
 obs.master_owned = obs.pmif_owned = false;
 of_node_put(obs.node);
 obs.node = NULL;
}

static void show_read(struct seq_file *s, const char *key, const char *name,
                      u16 address, const struct pmif_read_evidence *e)
{
 seq_printf(s, "%s=%s,addr:%04x,admit:%08x/%08x/%08x/%08x/%08x,cmd:%08x,raw:%08x,final:%08x,polls:%u,begin_us:%llu,end_us:%llu,issued:%u,data_valid:%u,valid_clear:%u,idle_after:%u,error:%d\n",
  key, name, address, e->admission[0], e->admission[1], e->admission[2],
  e->admission[3], e->admission[4], e->command, e->raw_data, e->final_state,
  e->polls, e->begin_us, e->end_us, e->issued, e->data_valid,
  e->valid_clear, e->idle_after, e->error);
}
static void show_sample(struct seq_file *s, const char *p, const struct sample_set *a)
{
 unsigned int pass, i;
 char key[80];
 seq_printf(s, "%s.complete=%u\n%s.error=%d\n%s.identity_ok=%u\n%s.id_stable=%u\n%s.hwcid=0x%04x\n%s.swcid=0x%04x\n%s.reads_attempted=%u\n%s.commands=%u\n%s.valid_clears=%u\n",
  p, a->complete, p, a->error, p, a->identity_ok, p, a->id_stable,
  p, a->hwcid, p, a->swcid, p, a->attempted, p, a->commands, p, a->valid_clears);
 for (pass = 0; pass < 2; pass++)
  for (i = 0; i < PMIF_FIELD_COUNT; i++) {
   snprintf(key, sizeof(key), "%s.read.%u.%u", p, pass, i);
   show_read(s, key, field_names[i], pmif_whitelist[i], &a->read[pass][i]);
  }
}
static void show_vpu(struct seq_file *s, const char *p, const struct vpu_sample *v)
{
 seq_printf(s, "%s=begin_ns:%llu,end_ns:%llu,hwcid:%08x,swcid:%08x,rg:%08x,da:%08x,complete:%u,error:%d\n",
  p, v->begin_ns, v->end_ns, v->hwcid, v->swcid, v->rg, v->da, v->complete, v->error);
}
static void show_write(struct seq_file *s, const char *key, u16 address,
                       const struct pmif_write_evidence *e)
{
 seq_printf(s, "%s=addr:%04x,admit:%08x/%08x/%08x/%08x/%08x,cmd:%08x,data:%08x,final:%08x,polls:%u,begin_us:%llu,end_us:%llu,data_written:%u,issued:%u,idle_after:%u,error:%d\n",
  key, address, e->admission[0], e->admission[1], e->admission[2],
  e->admission[3], e->admission[4], e->command, e->write_data, e->final_state,
  e->polls, e->begin_us, e->end_us, e->data_written, e->issued, e->idle_after, e->error);
}
static int status_show(struct seq_file *s, void *unused)
{
 unsigned int i, j;
 char p[80];
 (void)unused;
 mutex_lock(&operation_lock);
 seq_puts(s, "A22X_MT6315_FIRST_RELEASE_V1\nrelease_limit=1\n");
 seq_printf(s, "init_error=%d\nphase=%s\nready=%u\nallow_restore=%u\ndefaults_saved=%u\nquarantined=%u\nepoch_count=%u\nsnapshot_count=%u\nsaved_buck1=0x%02x\nsaved_buck4=0x%02x\nsaved_vpu=0x%02x\ninitial_exports_absent=%u\nruntime_present=%u\nnative_claimed_state_observed=0\n",
  obs.error, obs.phase, obs.ready, allow_restore, defaults_saved, permanently_quarantined,
  order_state.attempts, snapshot_count, saved_buck1, saved_buck4, saved_vpu,
  initial_exports_absent, atomic_read(&runtime_present));
 seq_printf(s, "sid=3\nap_channel=2\ntopology_ok=%u\nresources_ok=%u\nspmi_dt_nodes_checked=%u\npmif_owned=%u\nmaster_owned=%u\nclock_gets=%u\nclock_enables=%u\nclock_disables=0\nretained_clock_refs=%u\nmodule_self_pinned=%u\nsafe_to_unload=%u\nreboot_required=%u\n",
  obs.topology_ok, obs.resources_ok, obs.spmi_dt_nodes_checked, obs.pmif_owned,
  obs.master_owned, obs.clocks_got, obs.clocks_enabled,
  obs.retained ? obs.clocks_enabled : 0, obs.retained, !obs.retained, obs.retained);
 for (i = 0; i < CLOCKS; i++) {
  const struct clock_evidence *c = &obs.clocks[i];
  seq_printf(s, "clock.%u=%s,%s,get:%u,before_valid:%u,enabled_before:%u,enabled_after:%u,rate_before:%lu,rate_after:%lu,parent_before:%s,parent_after:%s,enable_ok:%u,enable_error:%d\n",
   i, clock_names[i], c->name, c->got, c->before_valid, c->enabled_before,
   c->enabled_after, c->rate_before, c->rate_after, c->parent_before,
   c->parent_after, c->enable_ok, c->enable_error);
 }
 show_sample(s, "initial", &initial);
 show_vpu(s, "initial.vpu.0", &initial_vpu[0]);
 show_vpu(s, "initial.vpu.1", &initial_vpu[1]);
 a22x_off_gate_show(s, "initial.gate", &initial_gate);
 for (i = 0; i < order_state.attempts; i++) {
  const struct restore_epoch *e = &epochs[i];
  seq_printf(s, "epoch.%u.number=%u\nepoch.%u.accepted=%u\nepoch.%u.complete=%u\nepoch.%u.quarantined=%u\nepoch.%u.error=%d\nepoch.%u.begin_ns=%llu\nepoch.%u.end_ns=%llu\nepoch.%u.vpu_write_attempted=%u\nepoch.%u.vpu_write_error=%d\n",
   i+1,e->number,i+1,e->accepted,i+1,e->complete,i+1,e->quarantined,
   i+1,e->error,i+1,e->begin_ns,i+1,e->end_ns,
   i+1,e->vpu_write_attempted,i+1,e->vpu_write_error);
  for (j = 0; j < RESTORE_STAGE_COUNT; j++)
   seq_printf(s, "epoch.%u.stage.%u=attempted:%u,error:%d\n", i+1,j,
    e->order.attempted[j],e->order.result[j]);
  snprintf(p,sizeof(p),"epoch.%u.before",i+1); show_sample(s,p,&e->before);
  snprintf(p,sizeof(p),"epoch.%u.after",i+1); show_sample(s,p,&e->after);
  for (j = 0; j < 2; j++) {
   snprintf(p,sizeof(p),"epoch.%u.write.%u",i+1,j);
   show_write(s,p,j ? 0x1449 : 0x144f,&e->writes[j]);
   snprintf(p,sizeof(p),"epoch.%u.readback.%u",i+1,j);
   show_read(s,p,j ? "buck1_rg" : "buck4_rg",j ? 0x1449 : 0x144f,&e->readbacks[j]);
  }
  snprintf(p,sizeof(p),"epoch.%u.vpu_before",i+1); show_vpu(s,p,&e->vpu_before);
  snprintf(p,sizeof(p),"epoch.%u.vpu_after",i+1); show_vpu(s,p,&e->vpu_after);
  snprintf(p,sizeof(p),"epoch.%u.gate",i+1); a22x_off_gate_show(s,p,&e->gate);
 }
 for (i = 0; i < snapshot_count; i++) {
  const struct active_snapshot *a = &snapshots[i];
  seq_printf(s,"snapshot.%u.number=%u\nsnapshot.%u.accepted=%u\nsnapshot.%u.complete=%u\nsnapshot.%u.error=%d\nsnapshot.%u.begin_ns=%llu\nsnapshot.%u.end_ns=%llu\n",
   i+1,a->number,i+1,a->accepted,i+1,a->complete,i+1,a->error,i+1,a->begin_ns,i+1,a->end_ns);
  snprintf(p,sizeof(p),"snapshot.%u.sample",i+1); show_sample(s,p,&a->sample);
  for (j=0;j<2;j++) {
   snprintf(p,sizeof(p),"snapshot.%u.vpu.%u",i+1,j); show_vpu(s,p,&a->vpu[j]);
  }
 }
 seq_puts(s,"status_complete=1\n");
 mutex_unlock(&operation_lock);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(status);

static ssize_t control_write(struct file *file, const char __user *input,
                             size_t count, loff_t *position)
{
 char command[12];
 unsigned int number;
 bool snapshot;
 int ret;
 (void)file; (void)position;
 if (count != 10 && count != 11) return -EINVAL;
 if (copy_from_user(command,input,count)) return -EFAULT;
 command[count] = 0;
 snapshot = count == 11;
 if (snapshot) {
  if (memcmp(command,"snapshot ",9) || command[9] < '1' || command[9] > '2' || command[10] != '\n') return -EINVAL;
  number = command[9] - '0';
 } else {
  if (memcmp(command,"restore ",8) || command[8] < '1' || command[8] > '3' || command[9] != '\n') return -EINVAL;
  number = command[8] - '0';
 }
 if (mutex_lock_interruptible(&operation_lock)) return -ERESTARTSYS;
 if (!obs.ready || obs.error || !allow_restore) ret = -EPERM;
 else ret = snapshot ? perform_snapshot(number) : perform_restore(number);
 mutex_unlock(&operation_lock);
 return ret ? ret : count;
}
static const struct file_operations control_fops = {
 .owner = THIS_MODULE, .open = nonseekable_open, .write = control_write,
};

/* n105: the former module init, unchanged but the registration of the module
 * notifier (a22x_power_stage_event instead); the stage "power", called by the
 * module's init (stages.inc). */
int __init a22x_power_stage(void)
{
 struct a22x_off_gate owner = {0};
 struct dentry *file;
 unsigned int i;
 int ret, released;
 if (!run_test || !allow_restore || !c18_edge) return -EPERM;
 if (!of_machine_is_compatible("samsung,a22x") ||
     !of_machine_is_compatible("mediatek,mt6833") ||
     strcmp(init_uts_ns.name.release,"7.2.0-a22x-camid-r1-e4bt") ||
     strcmp(init_uts_ns.name.version,"#16609 SMP PREEMPT Mon Dec 14 06:57:37 UTC 2026")) return -ENODEV;
 obs.phase = "endpoint_allocation";
 obs.dir = debugfs_create_dir(OBS_NAME,NULL);
 if (IS_ERR(obs.dir)) return PTR_ERR(obs.dir);
 file = debugfs_create_file("status",0400,obs.dir,NULL,&status_fops);
 if (IS_ERR(file)) { ret=PTR_ERR(file); goto fail_endpoint; }
 file = debugfs_create_file("c18_edge",0400,obs.dir,NULL,&c18_status_fops);
 if (IS_ERR_OR_NULL(file)) { ret=file ? PTR_ERR(file) : -ENOMEM; goto fail_endpoint; }
 file = debugfs_create_file("control",0200,obs.dir,NULL,&control_fops);
 if (IS_ERR(file)) { ret=PTR_ERR(file); goto fail_endpoint; }
 mutex_lock(&operation_lock);
 obs.phase = "fresh_export_admission";
 obs.error = require_no_ccci_exports();
 if (obs.error) goto publish;
 initial_exports_absent = true;
 obs.wake = wakeup_source_register(NULL,OBS_NAME);
 if (!obs.wake) { obs.error=-ENOMEM; goto publish; }
 __pm_stay_awake(obs.wake);
 obs.phase = "initial_off_gate";
 obs.error = a22x_off_gate_acquire(&owner,&initial_gate);
 if (obs.error) goto release_gate;
 obs.phase = "topology";
 obs.node = of_find_node_by_path("/spmi@10027000");
 obs.error = check_topology();
 if (obs.error) goto release_gate;
 obs.topology_ok = true;
 obs.phase = "resource_claim";
 obs.error = acquire_resources();
 if (obs.error) goto release_gate;
 obs.error = check_topology();
 if (obs.error) goto release_gate;
 obs.phase = "vpu_regmap";
 obs.error = select_vpu_regmap();
 if (obs.error) goto release_gate;
 obs.phase = "clocks";
 obs.error = acquire_clocks();
 if (obs.error) goto release_gate;
 obs.phase = "initial_capture";
 obs.error = capture_set(&initial);
 if (obs.error) goto release_gate;
 obs.error = sample_vpu(&initial_vpu[0]);
 if (obs.error) goto release_gate;
 obs.error = sample_vpu(&initial_vpu[1]);
 if (obs.error) goto release_gate;
 saved_buck1 = initial.read[0][9].raw_data & 255;
 saved_buck4 = initial.read[0][12].raw_data & 255;
 saved_vpu = initial_vpu[0].rg & 0x7f;
 if (saved_buck1 < 0x30 || saved_buck1 > 0xbf || saved_buck4 < 0x30 ||
     saved_buck4 > 0xbf || !saved_vpu ||
     saved_buck1 != (initial.read[1][9].raw_data & 255) ||
     saved_buck4 != (initial.read[1][12].raw_data & 255) ||
     initial_vpu[0].hwcid != initial_vpu[1].hwcid || initial_vpu[0].swcid != initial_vpu[1].swcid ||
     initial_vpu[0].rg != initial_vpu[1].rg) { obs.error=-ERANGE; goto release_gate; }
 obs.error = require_no_ccci_exports();
 if (obs.error) goto release_gate;
 obs.error = a22x_off_gate_check(&owner,&initial_gate);
release_gate:
 for (i=0;i<CLOCKS;i++) if (obs.clocks[i].got) clock_snapshot(&obs.clocks[i],true);
 released = a22x_off_gate_release(&owner,&initial_gate);
 if (!obs.error) obs.error = released;
 if (!obs.error) {
  defaults_saved = true;
  order_state.defaults_ready = true;
  obs.phase = "defaults_saved_reboot_lifetime";
 }
 if (!obs.retained)
  release_pre_enable();
 /* n107: the stage is over (good or failed): end the sleep block here. It was
  * ended only when no clock had been enabled (!retained), so after every
  * normal start the phone could not sleep until reboot. retained keeps the
  * clocks and resources until reboot, not the sleep block. */
 if (obs.wake) __pm_relax(obs.wake);
publish:
 if (obs.error) permanently_quarantined = true;
 obs.ready = true;
 mutex_unlock(&operation_lock);
 return 0;
fail_endpoint:
 debugfs_remove_recursive(obs.dir);
 return ret;
}
/* n105: no exit. The former one did nothing once the clocks were retained
 * (reboot-only lifetime, the normal case); the merged module has no exit at all.
 * Was: "A22X fresh saved-selector restore, one cold pre-release epoch and two
 * fixed active read snapshots; reboot-only lifetime". The saved selectors are
 * read from this phone's PMIC on every start (initial capture), nothing is
 * recorded; the snapshots are reads only, evidence. */

