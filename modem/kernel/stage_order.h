/* SPDX-License-Identifier: GPL-2.0-only */
/* n103 (W06 step 1), n104 (step 2): the order of the stages of the merged module.
 * It repeats the order in which the starter inserted the modules that are now
 * one: a22x_ccci_memory_prep.ko (stage "prep", in the module's init),
 * a22x_ccci_first_hs1.ko (stage "hs1") and runtime.ko (stage "runtime").
 * Between them the starter does the same as before (cold-initializer, the power
 * pair, the reader), so it starts the two later stages itself, by a write.
 * n104: cold-initializer.ko (a22x_ccb_cold_init) is a part of the module too.
 * The starter inserted it right after the check of the prep stage and removed it
 * at once; its init is the stage "cold", its exit the stage "cold-exit". Then
 * come the power pair and the reader, as before, and "hs1".
 * n105: power-restore.ko (a22x_mt6315_restore) is a part of the module too. The
 * starter inserted it first of all, before a22x_ccci_memory_prep.ko; its init
 * is now the module's init, the stage "power". The insertion of
 * a22x_ccci_memory_prep.ko that followed becomes the write "prep" (its init,
 * unchanged), as the later insertions became writes in n103. Order: power
 * (init), prep, cold, cold-exit, hs1, runtime.
 * Plain C without kernel calls: the PC test builds the same file. */
#ifndef A22X_STAGE_ORDER_H
#define A22X_STAGE_ORDER_H
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#include <linux/types.h>
#else
#include <errno.h>
#include <stddef.h>
#include <string.h>
#endif

enum a22x_stage {
	A22X_STAGE_POWER, A22X_STAGE_PREP, A22X_STAGE_COLD, A22X_STAGE_COLD_EXIT, A22X_STAGE_HS1,
	A22X_STAGE_RUNTIME, A22X_STAGES
};

static const char *const a22x_stage_names[A22X_STAGES] = {
	"power", "prep", "cold", "cold-exit", "hs1", "runtime"
};

/* What has run, in the order it ran, and what each returned (the return value
 * the init of the former module would have given to insmod). */
struct a22x_stage_log {
	unsigned int count;
	int result[A22X_STAGES];
};

/* The command of one write: "prep", "cold", "cold-exit", "hs1" or "runtime", a
 * final newline allowed.
 * "power" is no command: it is the module's init (n105; up to n104 that was
 * "prep"). */
static inline int a22x_stage_parse(const char *buf, size_t n)
{
	int stage;

	if (n && buf[n - 1] == '\n')
		n--;
	for (stage = A22X_STAGE_PREP; stage < A22X_STAGES; stage++)
		if (n == strlen(a22x_stage_names[stage]) && !memcmp(buf, a22x_stage_names[stage], n))
			return stage;
	return -EINVAL;
}

/* May the stage run now? Only the next one, once, and only when the stage
 * before it "loaded" (returned 0): before, the module of the next stage
 * depended on the symbols of the one before (first_hs1 on memory_prep;
 * runtime.ko took first_hs1's with symbol_get and failed with -ENODEV
 * without it). n104: the same for cold, cold-exit and hs1: the starter went on
 * only when the insertion (cold) and the removal (cold-exit) had succeeded.
 * n105: the same for prep: the starter inserted a22x_ccci_memory_prep.ko only
 * when power-restore.ko had loaded (its init returned 0).
 * A stage that has run, even with an error, does not run again. */
static inline int a22x_stage_admit(const struct a22x_stage_log *log, int stage)
{
	if (stage <= A22X_STAGE_POWER || stage >= A22X_STAGES)
		return -EINVAL;
	if ((unsigned int)stage < log->count)
		return -EEXIST;
	if ((unsigned int)stage > log->count || log->result[stage - 1])
		return -ENODEV;
	return 0;
}

static inline void a22x_stage_record(struct a22x_stage_log *log, int stage, int result)
{
	if ((unsigned int)stage == log->count && log->count < A22X_STAGES)
		log->result[log->count++] = result;
}
#endif
