/* SPDX-License-Identifier: GPL-2.0-only */
/* No request is generated on open/read. Expose one fixed-width domain per
 * file, and only the scalar of a committed response in the current run. */
static int n86_show(struct seq_file *m, unsigned int lane,
		    const struct a22x_mode_tracker *ports)
{
	struct d17_pair v;
	struct a22x_mode_record r;
	struct a22x_mode_key k;
	unsigned int phase;
	int ret = d17_view(&v, lane);

	if (ret)
		return ret;
	k = n86_key(&v, lane);
	if (!mode_key_valid(k))
		return -ENODATA;
	spin_lock(&n86_lock);
	r = ports[lane].last;
	spin_unlock(&n86_lock);
	if (d17_view(&v, lane) || !mode_key_equal(k, n86_key(&v, lane)))
		return -EAGAIN;
	phase = mode_phase_at(&r, k, ktime_get_boottime_ns());
	seq_printf(m, "version=1 slot=%u channel=%u run_ns=%llu card_epoch=%llu "
		   "card_event=%llu id=%llu seq=%u phase=%u type=%u requested=%u value=%d "
		   "sent_ns=%llu active_ns=%llu received_ns=%llu faults=%llu\n",
		   lane + 1, lane * 2 + 193, k.run_ns, k.card_epoch, k.card_event,
		   r.id, r.seq, phase, r.type, r.requested, phase == MODE_REPLY ? (int)r.value : -1,
		   r.sent_ns, r.active_ns, r.received_ns, r.faults);
	return 0;
}

static int net_mode1_v1_show(struct seq_file *m, void *unused)
{
	(void)unused;
	return n86_show(m, 0, n86_ports);
}
DEFINE_SHOW_ATTRIBUTE(net_mode1_v1);

static int net_mode2_v1_show(struct seq_file *m, void *unused)
{
	(void)unused;
	return n86_show(m, 1, n86_ports);
}
DEFINE_SHOW_ATTRIBUTE(net_mode2_v1);

static int net_nr_config1_v1_show(struct seq_file *m, void *unused)
{
	(void)unused;
	return n86_show(m, 0, nr_config_ports);
}
DEFINE_SHOW_ATTRIBUTE(net_nr_config1_v1);

static int net_nr_config2_v1_show(struct seq_file *m, void *unused)
{
	(void)unused;
	return n86_show(m, 1, nr_config_ports);
}
DEFINE_SHOW_ATTRIBUTE(net_nr_config2_v1);
