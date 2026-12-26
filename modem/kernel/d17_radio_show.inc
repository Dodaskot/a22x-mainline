/* SPDX-License-Identifier: GPL-2.0-only */
/* One paired seqlock cut. Zero timestamps mean unavailable. An NR signal
 * observation alone never proves an allocated secondary cell or NR traffic. */
static int radio_evidence_v1_show(struct seq_file *m, void *unused)
{
	struct d17_pair view;
	unsigned long long now;
	unsigned int i;
	int ret = d17_view(&view, 0);

	(void)unused;
	if (ret)
		return ret;
	now = ktime_get_boottime_ns();
	for (i = 0; i < 2; i++) {
		const struct d17_slot *b = &view.slot[i];
		const struct sim2_tracker *s = &b->v;
		const struct d17_radio *r = &view.radio[i];
		int current_ps = !b->gaps && d17_radio_attached(s) &&
			s->act[1] == r->act && s->reg[1] == r->reg;
		int scg = current_ps && r->act == 34 && r->scg_ns >= view.run_ns &&
			r->scg_ns <= now && r->scg <= 1;
		int signal = current_ps && r->signal_ns >= view.run_ns && r->signal_ns <= now;

		seq_printf(m, "version=1 run_ns=%llu channel=%u boundary=%llu card_event=%llu "
			   "ps_event=%llu epoch=%llu events=%llu gaps=%llu ps=%d act=%d "
			   "scg_boot_ns=%llu scg=%d signal_boot_ns=%llu nr_dbm=%d\n",
			   view.run_ns, i ? 195 : 193, s->boundary, s->card_event,
			   s->reg_event[1], s->epoch, s->events, b->gaps, (int)s->reg[1] - 1,
			   (int)s->act[1] - 1, scg ? r->scg_ns : 0ULL, scg ? (int)r->scg : -1,
			   signal ? r->signal_ns : 0ULL, signal ? (int)r->dbm : 0);
	}
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(radio_evidence_v1);
