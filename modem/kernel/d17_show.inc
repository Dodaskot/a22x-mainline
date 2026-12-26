/* SPDX-License-Identifier: GPL-2.0-only */
/* A pair is a single immutable read cut. Do not repair a partial cut by
 * borrowing rows from a different read or conventional SIM1 status. */
static int d17_running(void)
{
	if (!READ_ONCE(ready_started))
		return -EAGAIN;
	if (READ_ONCE(session_stop) || READ_ONCE(ready_stop) ||
	    READ_ONCE(ready_finished) || READ_ONCE(svc_finished) ||
	    READ_ONCE(svc_error) || READ_ONCE(q1_live.blocked))
		return -ENODATA;
	return 0;
}

static int d17_view(struct d17_pair *out, unsigned int first)
{
	unsigned int seq, phase[2], i;
	unsigned long long owner;
	int ret = d17_running();

	if (ret)
		return ret;
	do {
		seq = read_seqbegin(&d17_lock);
		owner = READ_ONCE(q1_ap_first_ns);
		phase[0] = READ_ONCE(q1_live.cap.phase);
		phase[1] = READ_ONCE(q1_live.cap.ipc1_phase);
		*out = d17_live;
	} while (read_seqretry(&d17_lock, seq));
	if (!owner || !out->valid || out->lost)
		return -EAGAIN;
	if (out->run_ns != owner || owner != READ_ONCE(q1_ap_first_ns) ||
	    owner == ~0ULL || phase[1] != READ_ONCE(q1_live.cap.ipc1_phase) ||
	    (!first && phase[0] != READ_ONCE(q1_live.cap.phase)))
		return -ENODATA;
	for (i = first; i < 2; i++) {
		const struct d17_slot *b = &out->slot[i];

		if (b->v.events == ~0ULL || b->gaps == ~0ULL || phase[i] == Q1_CAP_RESTARTED)
			return -ENODATA;
		if (b->v.events && phase[i] != Q1_CAP_DONE)
			return -EAGAIN;
	}
	return d17_running();
}

static void d17_write_row(struct seq_file *m, const struct d17_pair *view,
			  unsigned int slot, unsigned int version)
{
	const struct d17_slot *b = &view->slot[slot];
	const struct sim2_tracker *s = &b->v;

	seq_printf(m, "version=%u run_ns=%llu channel=%u boundary=%llu card_event=%llu "
		   "cs_event=%llu ps_event=%llu epoch=%llu events=%llu status=%s "
		   "cs=%d ps=%d cs_act=%d ps_act=%d",
		   version, view->run_ns, slot ? 195U : 193U,
		   s->boundary, s->card_event, s->reg_event[0], s->reg_event[1],
		   s->epoch, s->events, sim2_label(s->status),
		   (int)s->reg[0] - 1, (int)s->reg[1] - 1,
		   (int)s->act[0] - 1, (int)s->act[1] - 1);
	if (version == 1)
		seq_printf(m, " gaps=%llu card_ns=%llu cs_ns=%llu ps_ns=%llu",
			   b->gaps, b->card_ns, b->reg_ns[0], b->reg_ns[1]);
	seq_putc(m, '\n');
}

static int sim2_v2_show(struct seq_file *m, void *unused)
{
	struct d17_pair view;
	int ret = d17_view(&view, 1);

	(void)unused;
	if (ret)
		return ret;
	d17_write_row(m, &view, 1, 2);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(sim2_v2);

static int dual_v1_show(struct seq_file *m, void *unused)
{
	struct d17_pair view;
	int ret = d17_view(&view, 0);

	(void)unused;
	if (ret)
		return ret;
	d17_write_row(m, &view, 0, 1);
	d17_write_row(m, &view, 1, 1);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(dual_v1);

/* One row only. The timestamp is BOOTTIME at RX observation, not RF time. */
static int sim2_signal_v1_show(struct seq_file *m, void *unused)
{
	struct d17_pair view;
	const struct sim2_tracker *s = &view.slot[1].v;
	const struct d17_signal *rx = &view.signal2;
	unsigned long long now;
	unsigned int kind;
	int ret = d17_view(&view, 1);

	(void)unused;
	if (ret)
		return ret;
	kind = d17_metric_for(s, rx);
	now = ktime_get_boottime_ns();
	if (!kind || view.slot[1].gaps || !rx->boot_ns || rx->boot_ns < view.run_ns ||
	    now < rx->boot_ns || now - rx->boot_ns >= D17_SIGNAL_AGE_NS ||
	    rx->events != s->events || rx->quality > 100)
		return -ENODATA;
	seq_printf(m, "version=1 run_ns=%llu channel=195 boundary=%llu card_event=%llu "
		   "cs_event=%llu ps_event=%llu epoch=%llu events=%llu status=READY "
		   "cs=%d ps=%d cs_act=%d ps_act=%d observed_boot_ns=%llu metric=%s quality=%u\n",
		   view.run_ns, s->boundary, s->card_event, s->reg_event[0], s->reg_event[1],
		   s->epoch, s->events, (int)s->reg[0] - 1, (int)s->reg[1] - 1,
		   (int)s->act[0] - 1, (int)s->act[1] - 1, rx->boot_ns,
		   kind == D17_GSM_ASU ? "gsm_asu" : "lte_rsrp", rx->quality);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(sim2_signal_v1);
