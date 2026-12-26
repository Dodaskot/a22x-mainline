/* SPDX-License-Identifier: GPL-2.0-only */
static int dds_events_v1_show(struct seq_file *m, void *unused)
{
	struct d17_pair pair;
	struct dds_trace t;
	struct dds_keys k, end;
	unsigned int i;
	int ret = d17_view(&pair, 0);

	(void)unused;
	if (ret)
		return ret;
	k = dds_pair_keys(&pair);
	spin_lock(&dds_trace_lock);
	t = dds_last;
	spin_unlock(&dds_trace_lock);
	if (d17_view(&pair, 0))
		return -EAGAIN;
	end = dds_pair_keys(&pair);
	for (i = 0; i < 2; i++)
		if (!mode_key_equal(k.slot[i], end.slot[i]))
			return -EAGAIN;
	if (!t.count || !dds_current(&t, k)) {
		seq_puts(m, "version=1 current=0\n");
		return 0;
	}
	seq_printf(m, "version=1 current=1 serial=%llu count=%u incomplete=%u\n",
		   t.serial, t.count, t.incomplete ? 1U : 0U);
	for (i = 0; i < t.count; i++) {
		const struct dds_event *e = &t.events[i];

		seq_printf(m, "at_ns=%llu lane=%u event=%u value=%u cause=%u\n",
			   e->at, e->lane, e->kind, e->value, e->cause);
	}
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(dds_events_v1);
