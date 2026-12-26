/* SPDX-License-Identifier: GPL-2.0-only */
static int ims2_session_v1_show(struct seq_file *m, void *unused)
{
	struct d17_pair pair;
	struct a22x_mode_key k;
	struct ims2_session s;
	u32 published;
	int ret = d17_view(&pair, 1);

	(void)unused;
	if (ret)
		return ret;
	k = n86_key(&pair, 1);
	published = smp_load_acquire(&ims2_cfg_n);
	spin_lock(&ims2_session_lock);
	s = ims2_committed;
	spin_unlock(&ims2_session_lock);
	if (d17_view(&pair, 1) || !mode_key_equal(k, n86_key(&pair, 1)) ||
	    published != smp_load_acquire(&ims2_cfg_n))
		return -EAGAIN;
	seq_printf(m, "version=1 channel=195 cid=6 run_ns=%llu epoch=%llu card_event=%llu "
		   "phase=%u configs=%u published=%u losses=%u config_ns=%llu closed_ns=%llu\n",
		   k.run_ns, k.card_epoch, k.card_event,
		   ims2_session_visible(&s, k, published, ktime_get_boottime_ns()) ?
		   (unsigned int)s.phase : IMS2_UNCERTAIN, s.configs, published,
		   s.losses, s.config_ns, s.closed_ns);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(ims2_session_v1);
