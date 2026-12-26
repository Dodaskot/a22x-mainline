/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_MT6315_OFF_GATE_H
#define A22X_MT6315_OFF_GATE_H
#include <linux/types.h>

struct device;
struct regmap;
struct seq_file;
#define A22X_OFF_GATE_MAX_CHECKS 16

struct a22x_off_gate_rpm_sample {
	bool valid, enabled, suspended, request_pending, deferred_resume, idle;
	unsigned int disable_depth;
	int status, usage, children, error;
	u64 ns;
};
struct a22x_off_gate_sample {
	bool attempted;
	u8 valid;
	u32 status, control, isolation;
	int error;
	u64 ns;
};
struct a22x_off_gate_evidence {
	bool attempted, acquired, released;
	bool machine_checked, owner_driver_checked, domain_checked;
	bool sleep_locked, device_locked, owner_referenced, rpm_disabled;
	unsigned int owner_matches, domain_matches, domain_index;
	u32 domain_provider_phandle;
	unsigned int disable_calls, enable_calls, release_calls, off_checks;
	int acquire_error, check_error, restore_error;
	u64 acquire_begin_ns, acquire_end_ns, release_begin_ns, release_end_ns;
	struct a22x_off_gate_rpm_sample before, gated, after;
	struct a22x_off_gate_sample off[A22X_OFF_GATE_MAX_CHECKS];
};
struct a22x_off_gate {
	struct device *owner;
	struct regmap *spm;
	unsigned int sleep_flags;
};
/* A zero-initialized gate/evidence pair is used once per operation.
 * Always release after acquire, even if acquire failed. The caller serializes
 * operations and separately excludes CCCI runtime/controllers and verifies
 * sole LIVE genpd ownership; DT topology alone cannot prove those conditions.
 */
int a22x_off_gate_acquire(struct a22x_off_gate *, struct a22x_off_gate_evidence *);
int a22x_off_gate_check(struct a22x_off_gate *, struct a22x_off_gate_evidence *);
int a22x_off_gate_release(struct a22x_off_gate *, struct a22x_off_gate_evidence *);
/* CPU-only formatting: never samples hardware or changes gate state. */
void a22x_off_gate_show(struct seq_file *, const char *,
			const struct a22x_off_gate_evidence *);
#endif
