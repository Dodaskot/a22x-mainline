/* SPDX-License-Identifier: GPL-2.0-only */
/* Root only, no carrier or subscriber data. Userspace must still verify
 * the current controller, the event floor and the card after consumption. */
static int home_v1_show(struct seq_file *m, void *unused)
{
	struct home_request copy[2];
	struct home_card cards[2];
	struct d17_pair view;
	unsigned int i, seq, owner;
	unsigned long long now;
	int ret;

	do {
		seq = read_seqbegin(&d17_lock);
		ret = d17_view(&view, 0);
		if (ret)
			return ret;
		owner = READ_ONCE(q1_live.cap.owner_epoch);
		spin_lock(&d17_home_lock);
		copy[0] = d17_home[0];
		copy[1] = d17_home[1];
		now = ktime_get_boottime_ns();
		spin_unlock(&d17_home_lock);
	} while (read_seqretry(&d17_lock, seq));
	if (READ_ONCE(q1_live.cap.owner_epoch) != owner)
		return -EAGAIN;
	/* A reader may run between preparation and the committed TX cursor.
	 * Never serialize that private intermediate phase as a rejection or
	 * a confirmed send. Reject both rows together until publication. */
	for (i = 0; i < 2; i++) {
		cards[i] = d17_home_card(&view, i);
		if ((home_valid(&cards[i]) && cards[i].owner != owner) ||
		    (copy[i].phase == HOME_ARMED && home_current(&copy[i], &cards[i], now)))
			return -EAGAIN;
	}
	for (i = 0; i < 2; i++) {
		struct home_card c = cards[i];
		unsigned int index, phase;

		index = home_index(&copy[i], &c, now);
		phase = index ? HOME_PAIRED :
			(!copy[i].serial ? HOME_IDLE :
			(home_current(&copy[i], &c, now) && copy[i].phase == HOME_WAIT ?
			 HOME_WAIT : HOME_INVALID));
		seq_printf(m, "version=1 run_ns=%llu channel=%u epoch=%llu card_event=%llu "
			   "serial=%llu phase=%u event=%u\n",
			   view.run_ns, i ? 195U : 193U, c.epoch, c.card_event,
			   copy[i].serial, phase, index);
	}
	return d17_running();
}
DEFINE_SHOW_ATTRIBUTE(home_v1);
