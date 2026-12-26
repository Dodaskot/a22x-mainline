/* SPDX-License-Identifier: GPL-2.0-only */ /* ABI additive to sim2_v2. Tie the latest allocation to the very same
 * card and registration cut. No channel-193 fallback, no addresses. */
static int sim2_nr_v1_show(struct seq_file *m, void *unused)
{
	struct d17_pair view;
	const struct sim2_tracker *s = &view.slot[1].v;
	const struct d17_nr *nr = &view.nr2;
	int ret = d17_view(&view, 1);

	(void)unused;
	if (ret)
		return ret;
	if (view.slot[1].gaps || !d17_nr_ready(s) || nr->active > 1 ||
	    !nr->observed || nr->observed < view.run_ns ||
	    nr->observed > ktime_get_boottime_ns())
		return -ENODATA;
	seq_printf(m, "version=1 run_ns=%llu channel=195 boundary=%llu card_event=%llu "
		   "cs_event=%llu ps_event=%llu epoch=%llu events=%llu status=READY "
		   "cs=%d ps=%d cs_act=%d ps_act=%d observed_boot_ns=%llu scg=%u\n",
		   view.run_ns, s->boundary, s->card_event, s->reg_event[0], s->reg_event[1],
		   s->epoch, s->events, (int)s->reg[0] - 1, (int)s->reg[1] - 1,
		   (int)s->act[0] - 1, (int)s->act[1] - 1, nr->observed, nr->active);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(sim2_nr_v1);
