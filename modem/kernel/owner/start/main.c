// SPDX-License-Identifier: GPL-2.0-only
/* Reboot-only FIRST MD release and HS1 capture; requires qualified D25 prep. */
#include "window.h"
#include "../cycle_api.h"
#include <linux/arm-smccc.h>
#include <linux/clk.h>
#include <linux/clk-provider.h>
#include <linux/debugfs.h>
#include <linux/delay.h>
#include <linux/io.h>
#include <linux/irq.h>
#include <linux/irqdomain.h>
#include <linux/mfd/syscon.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of_address.h>
#include <linux/of_irq.h>
#include <linux/of_platform.h>
#include <linux/platform_device.h>
#include <linux/pm_runtime.h>
#include <linux/regmap.h>
#include <linux/seq_file.h>

#include "../stages.h"
#define run_test a22x_owner_run_test	/* n103: the parameter of prep/main.c */
static bool allow_restart;
module_param(allow_restart, bool, 0400);
static DEFINE_MUTEX(cycle_lock);
static bool cycle_ready, cycle_claimed, cycle_used, reset_prepared, cycle_failed;
static unsigned int generation = 1;
/* Public DT geometry is admitted by QUERY for this claim/generation only. */
static u32 ccb_admitted_generation, ccb_sp16_admitted_generation, ccb_nr_admitted_generation;
static bool reset_pending_before[3];
static struct a22x_irq_window window;
static struct dentry *root;
static const unsigned int spi[] = {78, 194, 195};
static const unsigned int types[] = {IRQ_TYPE_EDGE_RISING, IRQ_TYPE_LEVEL_HIGH, IRQ_TYPE_LEVEL_HIGH};
static const char *stage = "preflight";
static int result;
static bool mappings_started;
static u32 before_pending, before_busy;
static u32 after_pending, after_busy;
static void __iomem *secure_metadata;
static struct arm_smccc_res release_result;
static struct arm_smccc_res brom_flag_snapshot, brom_done_snapshot;
static long update_result = -999;
static bool release_attempted;
static u32 secure_address, secure_size;
static struct debugfs_blob_wrapper packet_blob;
static bool chip_masked[3], chip_active[3], chip_pending[3], sw_disabled[3];

static int check_gic_masks(void)
{
 unsigned int i;
 int ret;
 for (i = 0; i < 3; i++) {
  unsigned int irq = window.slots[i].irq;
  struct irq_data *d = irq_get_irq_data(irq);
  if (!d) return -EINVAL;
  sw_disabled[i] = irqd_irq_disabled(d);
  ret = irq_get_irqchip_state(irq, IRQCHIP_STATE_MASKED, &chip_masked[i]);
  if (!ret) ret = irq_get_irqchip_state(irq, IRQCHIP_STATE_ACTIVE, &chip_active[i]);
  if (!ret) ret = irq_get_irqchip_state(irq, IRQCHIP_STATE_PENDING, &chip_pending[i]);
  if (ret) return ret;
  if (!sw_disabled[i] || !chip_masked[i] || chip_active[i] || (i != 1 && chip_pending[i]))
   return -EBUSY;
 }
 return 0;
}

static int release_md(void)
{
 struct arm_smccc_res flag, done, update;
 /* D25 staging was completely verified before this insertion. Final
  * secure-read checks catch lost BROM state or pending stale traffic. */
 arm_smccc_smc(0xc2000505, 6, 2, 0, 0, 0, 0, 0, &flag);
 arm_smccc_smc(0xc2000505, 6, 3, 0, 0, 0, 0, 0, &done);
 brom_flag_snapshot = flag;
 brom_done_snapshot = done;
 if (flag.a0 != 1 || flag.a1 != 1 || flag.a2 != 1 || flag.a3 != 1 || done.a0)
  return -EHOSTDOWN;
 arm_smccc_smc(0xc2000505, 10, 0, 0, 0, 0, 0, 0, &update);
 update_result = (long)update.a0;
 secure_address = readl(secure_metadata);
 secure_size = readl(secure_metadata + 4);
 if (update_result != -1 || secure_address != 0x401b0000 || secure_size != 0x10000)
  return -EPROTO;
 if (completion_done(&window.done) || readl(window.ccif + 0x10))
  return -EINTR;
 /* Exact ATF writes MD_BOOT_VECTOR_EN=1 then reads status. No AP access
  * to MD image/register window; SMC return status and enable checked. */
 wmb();
 release_attempted = true;
 arm_smccc_smc(0xc2000505, 6, 0, 0, 0, 0, 0, 0, &release_result);
 if (release_result.a0 || release_result.a3 != 1)
  return -EIO;
 return 0;
}

static int status_show(struct seq_file *m, void *unused)
{
 unsigned int i;
 guard(mutex)(&cycle_lock);
 seq_printf(m, "stage=%s result=%d modem_release=%u ccif_ack_writes=0 reboot_required=1\n", stage, result, release_attempted);
 seq_printf(m, "timer_fired=%u elapsed_ns=%llu before_pending=0x%x before_busy=0x%x\n",
  window.timer_fired, window.end_ns ? window.end_ns - window.start_ns : 0, before_pending, before_busy);
 seq_printf(m, "after_pending=0x%x after_busy=0x%x\n", after_pending, after_busy);
 seq_printf(m, "smc10=%ld secure_address=0x%x secure_size=0x%x smc6_a0=0x%lx smc6_a1=0x%lx smc6_a2=0x%lx smc6_a3=0x%lx\n",
  update_result, secure_address, secure_size, release_result.a0, release_result.a1, release_result.a2, release_result.a3);
 for (i = 0; i < 3; i++) {
  const struct a22x_irq_slot *s = &window.slots[i];
  seq_printf(m, "slot%u irq=%u spi=%u type=%u requested=%u armed=%d calls=%u pending=0x%x busy=0x%x packet=%u parse=%d\n",
   i, s->irq, spi[i], types[i], s->requested, atomic_read(&s->armed), s->calls,
   s->pending, s->busy, s->packet_copied, s->parse_result);
 }
 for (i = 0; i < 3; i++)
  seq_printf(m, "gic%u masked=%u active=%u pending=%u sw_disabled=%u\n",
   i, chip_masked[i], chip_active[i], chip_pending[i], sw_disabled[i]);
 seq_printf(m, "allow_restart=%u cycle_ready=%u claimed=%u prepared=%u failed=%u generation=%u\n",
  allow_restart, cycle_ready, cycle_claimed, reset_prepared, cycle_failed, generation);
 seq_printf(m, "reset_pending_before=%u,%u,%u\n",
  reset_pending_before[0], reset_pending_before[1], reset_pending_before[2]);
 seq_printf(m, "brom_flags=0x%lx,0x%lx,0x%lx,0x%lx brom_done=0x%lx\n",
  brom_flag_snapshot.a0, brom_flag_snapshot.a1, brom_flag_snapshot.a2,
  brom_flag_snapshot.a3, brom_done_snapshot.a0);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(status);

/* Runtime modules keep the claim until unload, including capture of results.
 * Serialize claims against reset/release; no IRQ/DRAM reset under a consumer.
 */
int a22x_ccci_cycle_claim(void)
{
 guard(mutex)(&cycle_lock);
 if (!cycle_ready || cycle_claimed || cycle_used || reset_prepared || cycle_failed ||
     result || strcmp(stage, "hs1"))
  return -EBUSY;
 cycle_claimed = true;
 cycle_used = true;
 return 0;
}

void a22x_ccci_cycle_release(void)
{
 guard(mutex)(&cycle_lock);
 cycle_claimed = false;
 ccb_admitted_generation = 0;
 ccb_sp16_admitted_generation = 0;
 ccb_nr_admitted_generation = 0;
}

static int restart_prepare(void)
{
 unsigned int i;
 bool masked, active, pending;
 int ret;

 a22x_window_quiesce(&window);
 for (i = 0; i < 3; i++) {
  struct a22x_irq_slot *s = &window.slots[i];
  struct irq_data *d = irq_get_irq_data(s->irq);
  if (!s->requested || !d || !irqd_irq_disabled(d)) return -EBUSY;
  ret = irq_get_irqchip_state(s->irq, IRQCHIP_STATE_MASKED, &masked);
  if (!ret) ret = irq_get_irqchip_state(s->irq, IRQCHIP_STATE_ACTIVE, &active);
  if (!ret) ret = irq_get_irqchip_state(s->irq, IRQCHIP_STATE_PENDING, &reset_pending_before[i]);
  if (ret) return ret;
  if (!masked || active) return -EBUSY;
 }
 /* This checks MD1 powered off, reset asserted and isolated, then resets
  * ring indices and CCIF busy/interrupt sources using the vendor sequence.
  */
 ret = a22x_ccci_reprepare();
 if (ret) return ret;
 if (readl(window.ccif + 0x10) || readl(window.ccif + 4)) return -EIO;
 for (i = 0; i < 3; i++) {
  /* Retire only the saved event from the stopped generation, AFTER its
   * hardware source has been reset. Never clear a fault during observation.
   */
  ret = irq_set_irqchip_state(window.slots[i].irq, IRQCHIP_STATE_PENDING, false);
  if (ret) return ret;
 }
 udelay(10);
 for (i = 0; i < 3; i++) {
  ret = irq_get_irqchip_state(window.slots[i].irq, IRQCHIP_STATE_PENDING, &pending);
  if (ret) return ret;
  if (pending) return -EIO;
 }
 for (i = 0; i < 3; i++) {
  struct a22x_irq_slot *s = &window.slots[i];
  s->calls = 0;
  s->pending = s->busy = 0;
  s->packet_copied = false;
  s->parse_result = -ENODATA;
  memset(s->packet, 0, sizeof(s->packet));
  memset(&s->decoded, 0, sizeof(s->decoded));
 }
 reinit_completion(&window.done);
 window.timer_fired = false;
 window.start_ns = window.end_ns = 0;
 memset(&release_result, 0, sizeof(release_result));
 memset(&brom_flag_snapshot, 0, sizeof(brom_flag_snapshot));
 memset(&brom_done_snapshot, 0, sizeof(brom_done_snapshot));
 release_attempted = false;
 update_result = -999;
 before_pending = before_busy = after_pending = after_busy = 0;
 reset_prepared = true;
 cycle_used = false;
 stage = "restart-prepared";
 return 0;
}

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
 if (ret || res.start != 0x10209000 || resource_size(&res) != 0x1000)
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

static int restart_release(void)
{
 struct device_node *ccif;
 int ret;

 ccif = of_find_compatible_node(NULL, NULL, "mediatek,mddriver");
 if (!ccif) return -ENODEV;
 ret = guard_device(ccif);
 of_node_put(ccif);
 if (!ret) ret = a22x_ccci_prep_verify();
 if (ret) return ret;
 before_pending = readl(window.ccif + 0x10);
 before_busy = readl(window.ccif + 4);
 if (before_pending || before_busy) return -EBUSY;
 ret = check_gic_masks();
 if (ret || chip_pending[1]) return ret ? ret : -EBUSY;
 stage = "restart-window";
 generation++;
 reset_prepared = false;
 ret = a22x_window_run(&window, release_md);
 after_pending = readl(window.ccif + 0x10);
 after_busy = readl(window.ccif + 4);
 if (!ret && (window.slots[0].calls || window.slots[2].calls ||
     window.slots[1].calls != 1 || window.slots[1].pending != BIT(15) ||
     !window.slots[1].packet_copied || window.slots[1].parse_result ||
     after_pending != BIT(15) || after_busy))
  ret = -EPROTO;
 if (!ret) ret = check_gic_masks();
 if (!ret) stage = "hs1";
 return ret;
}

/* Explicit two-step experiment: 1 while MD1 is parked, 2 after unpark.
 * A failed transition cannot be retried in place; evidence + AP recovery.
 */
static ssize_t cycle_write(struct file *file, const char __user *buffer,
                          size_t count, loff_t *ppos)
{
 unsigned int command;
 int ret = kstrtouint_from_user(buffer, count, 0, &command);

 if (ret) return ret;
 guard(mutex)(&cycle_lock);
 if (!allow_restart || !cycle_ready || cycle_failed) return -EPERM;
 if (cycle_claimed) return -EBUSY;
 if (command == 1 && !reset_prepared)
  ret = restart_prepare();
 else if (command == 2 && reset_prepared)
  ret = restart_release();
 else
  return -EINVAL;
 result = ret;
 if (ret) cycle_failed = true;
 pr_info("a22x_ccci_first_hs1: cycle=%u command=%u stage=%s result=%d\n",
  generation, command, stage, result);
 return ret ? ret : count;
}

static const struct file_operations cycle_fops = {
 .owner = THIS_MODULE,
 .write = cycle_write,
 .llseek = noop_llseek,
};

/* n103: not __init, it runs after the module's init, on the write "hs1". */
static noinline __cold int probe_init(void)
{
 struct device_node *ccif;
 struct of_phandle_args specs[3] = {};
 struct irq_data *data;
 struct irq_domain *domain;
 struct dentry *entry;
 unsigned int i;
 int ret;
 void __iomem *map;

 if (!run_test || !of_machine_is_compatible("samsung,a22x"))
  return -EPERM;
 ccif = of_find_compatible_node(NULL, NULL, "mediatek,mddriver");
 if (!ccif) return -ENODEV;
 ret = guard_device(ccif);
 if (ret) goto out;
 for (i = 0; i < 3; i++) {
  ret = of_irq_parse_one(ccif, i, &specs[i]);
  if (ret) goto out;
  if (specs[i].args_count != 3 || specs[i].args[0] != 0 ||
      specs[i].args[1] != spi[i] || specs[i].args[2] != types[i] ||
      !of_device_is_compatible(specs[i].np, "arm,gic-v3")) {
   ret = -EINVAL; goto out;
  }
  domain = irq_find_host(specs[i].np);
  if (!domain) { ret = -ENODEV; goto out; }
  ret = irq_find_mapping(domain, spi[i] + 32);
  if (ret && irq_has_action(ret)) { ret = -EBUSY; goto out; }
 }
 map = ioremap(0x10209000, 0x300);
 if (!map) { ret = -ENOMEM; goto out; }
 secure_metadata = ioremap(0x1020b1f8, 8);
 if (!secure_metadata) {ret = -ENOMEM; goto unmap;}
 a22x_window_init(&window, map);
 before_pending = readl(map + 0x10);
 before_busy = readl(map + 4);
 if (before_pending || before_busy) { ret = -EBUSY; goto unmap; }
 root = debugfs_create_dir("a22x_ccci_first_hs1", NULL);
 if (IS_ERR_OR_NULL(root)) {ret = root ? PTR_ERR(root) : -ENOMEM; goto unmap;}
 entry = debugfs_create_file("status", 0400, root, NULL, &status_fops);
 if (IS_ERR_OR_NULL(entry)) {
  ret = entry ? PTR_ERR(entry) : -ENOMEM;
  debugfs_remove_recursive(root); goto unmap;
 }
 packet_blob.data = window.slots[1].packet;
 packet_blob.size = A22X_HS1_SIZE;
 entry = debugfs_create_blob("packet", 0400, root, &packet_blob);
 if (IS_ERR_OR_NULL(entry)) {
  ret = entry ? PTR_ERR(entry) : -ENOMEM;
  debugfs_remove_recursive(root); goto unmap;
 }
 entry = debugfs_create_file("cycle", 0200, root, NULL, &cycle_fops);
 if (IS_ERR_OR_NULL(entry)) {
  ret = entry ? PTR_ERR(entry) : -ENOMEM;
  debugfs_remove_recursive(root); goto unmap;
 }
 /* IRQ mapping changes controller state. Retain diagnostic until reboot
  * after this boundary, including partial failures; no silent unwind. */
 mappings_started = true;
 stage = "map";
 for (i = 0; i < 3; i++) {
  window.slots[i].irq = irq_create_of_mapping(&specs[i]);
  data = irq_get_irq_data(window.slots[i].irq);
  if (!data || data->hwirq != spi[i] + 32 || data->parent_data ||
      irqd_get_trigger_type(data) != types[i] || irq_has_action(data->irq)) {
   ret = -EBUSY; goto done;
  }
 }
 stage = "request";
 ret = a22x_window_request(&window);
 if (ret) goto done;
 stage = "window";
 ret = a22x_window_run(&window, release_md);
 if (ret) goto done;
 after_pending = readl(window.ccif + 0x10);
 after_busy = readl(window.ccif + 4);
 if (window.slots[0].calls || window.slots[2].calls ||
     window.slots[1].calls != 1 || window.slots[1].pending != BIT(15) ||
     !window.slots[1].packet_copied || window.slots[1].parse_result ||
     after_pending != BIT(15) || after_busy) {
  ret = -EPROTO; goto done;
 }
 stage = "hs1";
done:
 a22x_window_quiesce(&window);
 if (!ret) {
  ret = check_gic_masks();
  if (ret) stage = "gic-mask";
 }
 after_pending = readl(window.ccif + 0x10);
 after_busy = readl(window.ccif + 4);
 result = ret;
 cycle_ready = !ret;
 pr_info("a22x_ccci_first_hs1: stage=%s result=%d; MUST reboot\n", stage, result);
 ret = 0;
 goto out;
unmap:
 if (secure_metadata) iounmap(secure_metadata);
 iounmap(map);
out:
 for (i = 0; i < 3; i++) of_node_put(specs[i].np);
 of_node_put(ccif);
 if (ret) pr_err("a22x_ccci_first_hs1: preflight=%d mappings_started=%u\n", ret, mappings_started);
 return ret;
}
#include <linux/utsname.h>

/* n103: the second stage of the merged module, where the insertion of
 * a22x_ccci_first_hs1.ko was (stages.inc, write "hs1"). */
int __cold a22x_owner_hs1_stage(void)
{
    if (strcmp(init_utsname()->release, "7.2.0-a22x-camid-r1-e4bt") ||
        strcmp(init_utsname()->version, "#16609 SMP PREEMPT Mon Dec 14 06:57:37 UTC 2026"))
        return -ENODEV;
    return probe_init();
}
/* Retain masked IRQs until reboot, not an unload-based controller rollback. */

/* n103: the runtime stage takes the CCIF data interrupt over from this stage
 * (a22x_mdirq.inc). It frees an action only when it is this stage's own:
 * the data slot of the window, requested here with the window as cookie. */
bool a22x_owner_hs1_irq_ours(unsigned int irq, const void *cookie)
{
 return window.slots[1].requested && window.slots[1].irq == irq && cookie == &window;
}

#include "exp_cycle.inc"

#include "exp_reset_cycle.inc"

#include "exp_control_cycle.inc"

#include "ccb_cycle.inc"
