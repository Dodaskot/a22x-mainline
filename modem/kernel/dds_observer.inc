/* SPDX-License-Identifier: GPL-2.0-only */
#include "dds_observer.h"
#include "dds_release.h"

/* Deliberately separate from the debugfs log and its retention. */
static struct dds_release d18_release;
static u32 d18_early_count, d18_early_ms;

static DEFINE_SPINLOCK(dds_trace_lock);
static struct dds_trace dds_last;

static struct dds_keys dds_pair_keys(const struct d17_pair *pair)
{
	struct dds_keys keys = { .slot = { n86_key(pair, 0), n86_key(pair, 1) } };

	return keys;
}

static void dds_note(struct dds_event event)
{
	if (!event.kind)
		return;
	spin_lock(&dds_trace_lock);
	event.at = ktime_get_boottime_ns();
	dds_record(&dds_last, dds_pair_keys(&d17_live), event);
	spin_unlock(&dds_trace_lock);
}

static void dds_published(const struct q1_ap_step *st)
{
	if (st->main == 0x0d || (st->main == 8 && st->sub == 0x16))
		dds_note(dds_tx(st->ipc1, st->main, st->sub, st->type,
				st->data, st->data_len));
}

static void dds_committed(const u8 *p, u32 n, u32 word)
{
	if (d18_release.phase)
		release_observe(&d18_release, dds_pair_keys(&d17_live),
				ktime_get_ns(), p, n, word);
	if (n >= 24 && (p[20] == 8 || p[20] == 0x0d || p[20] == 0x80))
		dds_note(dds_rx(p, n, word));
}
