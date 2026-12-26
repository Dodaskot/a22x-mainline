/* SPDX-License-Identifier: GPL-2.0-only */
/* n103 (W06 step 1): one module for the owner of the first start and the
 * runtime. Included at the end of main_switch_ccb.c (reply_init is static).
 *
 * The starter used to insert, in this order and with its own work between them:
 *   power-restore.ko, a22x_ccci_memory_prep.ko, cold-initializer.ko (and removes
 *   it), a22x_ccci_first_hs1.ko, runtime.ko.
 * Now it inserts power-restore.ko, this module, cold-initializer.ko, and in place
 * of the two later insertions writes "hs1" and then "runtime" to
 * /sys/kernel/debug/a22x_ccci_modem/stage. Each stage runs the init of the former
 * module unchanged, in the writer's process, as finit_module ran it. The write
 * returns that init's result. Reading the file shows what has run.
 *
 * n104 (W06 step 2): cold-initializer.ko is a part of the module too. Where the
 * starter inserted it, it writes "cold" (its init, cold/cold_init_adapter.c,
 * unchanged); where it removed it, "cold-exit" (its exit). Order of the stages:
 * prep (init), cold, cold-exit, hs1, runtime.
 *
 * n105 (W06 step 3): power-restore.ko is a part of the module too. The starter
 * inserted it first, then a22x_ccci_memory_prep.ko. Now the module's init is
 * the init of power-restore.ko (stage "power", power/mt6315_restore.c, the
 * debugfs directory a22x_mt6315_restore as before) and the starter writes
 * "prep" where it inserted a22x_ccci_memory_prep.ko. Order of the stages:
 * power (init), prep, cold, cold-exit, hs1, runtime. power-restore.ko watched
 * the later modules by name (a module notifier); now each stage tells it
 * (a22x_power_stage_event) before it runs and when it failed.
 *
 * n106 (W06 step 4): the module is named a22x_modem and is the platform
 * driver a22x_modem of the node "mediatek,mddriver" (platform.c). The init
 * first binds it; its probe reads the node and makes this control file (the
 * same path), then the init runs the power stage as before. The stages and
 * their order are those of n105; only the starter starts them. */
#include "stage_order.h"
#include "platform.h"
#include "cold/cold_stage.h"
#include "power/power_stage.h"

static DEFINE_MUTEX(stage_lock);
static struct a22x_stage_log stage_log;
static struct dentry *stage_dir;
/* set before the stage hs1 runs, never cleared: the cold stage's check that the
 * first release of the modem is still ahead (it looked for first_hs1's exports) */
static bool hs1_entered;

bool a22x_stage_hs1_entered(void)
{
	return READ_ONCE(hs1_entered);
}

/* The former init (or, for cold-exit, exit) of the module of the stage. */
static int stage_run(int stage)
{
	switch (stage) {
	case A22X_STAGE_PREP:
		return a22x_owner_prep_stage();
	case A22X_STAGE_COLD:
		return a22x_cold_stage();
	case A22X_STAGE_COLD_EXIT:
		a22x_cold_exit_stage();
		return 0;
	case A22X_STAGE_HS1:
		WRITE_ONCE(hs1_entered, true);
		return a22x_owner_hs1_stage();
	default:
		return reply_init();
	}
}

static int stage_show(struct seq_file *m, void *unused)
{
	unsigned int i;

	(void)unused;
	guard(mutex)(&stage_lock);
	for (i = 0; i < stage_log.count; i++)
		seq_printf(m, "%s result=%d\n", a22x_stage_names[i], stage_log.result[i]);
	return 0;
}

static int stage_open(struct inode *inode, struct file *file)
{
	return single_open(file, stage_show, inode->i_private);
}

static ssize_t stage_write(struct file *file, const char __user *buffer,
			   size_t count, loff_t *ppos)
{
	char command[16];
	int stage, ret;

	(void)file;
	(void)ppos;
	if (!count || count >= sizeof(command))
		return -EINVAL;
	if (copy_from_user(command, buffer, count))
		return -EFAULT;
	stage = a22x_stage_parse(command, count);
	if (stage < 0)
		return stage;
	if (mutex_lock_interruptible(&stage_lock))
		return -ERESTARTSYS;
	ret = a22x_stage_admit(&stage_log, stage);
	if (!ret) {
		/* as the module of the stage was COMING, then GOING if its init failed */
		a22x_power_stage_event(stage, true);
		ret = stage_run(stage);
		if (ret)
			a22x_power_stage_event(stage, false);
		a22x_stage_record(&stage_log, stage, ret);
		pr_info("a22x_ccci_modem: stage %s result=%d\n", a22x_stage_names[stage], ret);
	}
	mutex_unlock(&stage_lock);
	return ret ? ret : (ssize_t)count;
}

static const struct file_operations stage_fops = {
	.owner = THIS_MODULE,
	.open = stage_open,
	.read = seq_read,
	.llseek = seq_lseek,
	.release = single_release,
	.write = stage_write,
};

/* n106: made by the probe of the platform driver (platform.c), removed by its
 * remove. Up to n105 the init made it in the same way. */
int a22x_stage_files_add(void)
{
	struct dentry *entry;
	int ret;

	stage_dir = debugfs_create_dir("a22x_ccci_modem", NULL);
	if (IS_ERR_OR_NULL(stage_dir)) {
		ret = stage_dir ? PTR_ERR(stage_dir) : -ENOMEM;
		stage_dir = NULL;
		return ret;
	}
	entry = debugfs_create_file("stage", 0600, stage_dir, NULL, &stage_fops);
	if (IS_ERR_OR_NULL(entry)) {
		a22x_stage_files_remove();
		return entry ? PTR_ERR(entry) : -ENOMEM;
	}
	return 0;
}

void a22x_stage_files_remove(void)
{
	debugfs_remove_recursive(stage_dir);
	stage_dir = NULL;
}

/* The init of a22x_mt6315_restore (n105; up to n104 that of
 * a22x_ccci_memory_prep). The control file exists before it, so that nothing
 * can fail after the stage has changed the hardware. A failed power stage has
 * changed nothing that stays: it returns an error only before its first
 * hardware access or after removing its own debugfs directory.
 * n106: the control file is made by the probe of the platform driver, which
 * a22x_modem_bind binds first; it reads the tree only. */
static int __init a22x_modem_init(void)
{
	int ret;

	ret = a22x_modem_bind();
	if (ret)
		return ret;
	ret = a22x_power_stage();
	a22x_stage_record(&stage_log, A22X_STAGE_POWER, ret);
	pr_info("a22x_ccci_modem: stage %s result=%d\n", a22x_stage_names[A22X_STAGE_POWER], ret);
	if (ret)
		a22x_modem_unbind();
	return ret;
}
module_init(a22x_modem_init);
MODULE_INFO(a22x_stages, "power,prep,cold,cold-exit,hs1,runtime");
MODULE_INFO(a22x_target_build, "#16609 SMP PREEMPT Mon Dec 14 06:57:37 UTC 2026");
