/* SPDX-License-Identifier: GPL-2.0-only */
/* A local upper bound, not a claim about a reader's retained history. */
static int home_head_v1_show(struct seq_file *m, void *unused)
{
	struct d17_head_cut cut;
	struct d17_pair view;
	unsigned int seq, head;
	unsigned long long now;
	int ret;

	(void)unused;
	seq = read_seqbegin(&d17_head_lock);
	cut = d17_head_public;
	if (!cut.source)
		return -EAGAIN;
	if (cut.continuous != 1U)
		return -ENODATA;
	ret = d17_view(&view, 0);
	if (ret)
		return ret;
	spin_lock(&call_lock);
	head = sec_seq;
	spin_unlock(&call_lock);
	now = ktime_get_boottime_ns();
	if (!d17_head_domain(&view, &cut) || head != cut.head || head == ~0U ||
	    cut.source == ~0ULL || cut.source > now || now == ~0ULL)
		return -ENODATA;
	if (read_seqretry(&d17_head_lock, seq))
		return -EAGAIN;
	ret = d17_running();
	if (ret)
		return ret;
	seq_printf(m, "version=1 run_ns=%llu control=%u source=%llu head=%u continuous=%u\n",
		   cut.run_ns, cut.control, cut.source, cut.head, cut.continuous);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(home_head_v1);
