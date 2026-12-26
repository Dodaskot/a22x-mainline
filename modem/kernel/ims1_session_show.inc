/* SPDX-License-Identifier: GPL-2.0-only */
#include "ims1_guard.inc"

/* Same ordered predicates as the original short-circuit expression.
 * Classify at the failing read rather than consulting the link again. */
static unsigned int ims1_unavailable(u32 index, u32 published)
{
	if (!index || index != READ_ONCE(ims1_ifindex) || !READ_ONCE(dpm_ims))
		return IG_LINK;
	if (READ_ONCE(dpm_ims_ch) != 2 || READ_ONCE(dpm_ims2_ch) == 2 ||
	    READ_ONCE(pdn_netif) == 2)
		return IG_CHANNEL;
	if (READ_ONCE(ims_phase) != 3 || READ_ONCE(ims_opens) != published)
		return IG_PHASE;
	if (!READ_ONCE(q1_packet_lte) || !(READ_ONCE(q1_reg_ok) & BIT(3)))
		return IG_PACKET;
	if (READ_ONCE(call_want))
		return IG_CALL;
	if (READ_ONCE(d17_guard.pending))
		return IG_PENDING;
	if (smp_load_acquire(&d18_want))
		return IG_SWITCH;
	if (smp_load_acquire(&ims1_published) != published)
		return IG_TORN;
	return IG_NONE;
}

static int ims1_session_v1_show(struct seq_file *m, void *unused)
{
	struct d17_pair pair;
	struct a22x_mode_key k;
	struct ims1_session s;
	u32 index, published, now;
	unsigned int seq, why;

	(void)unused;
	seq = read_seqbegin(&d17_lock);
	if (d17_view(&pair, 0))
		return ims1_result(IG_PAIR);
	k = n86_key(&pair, 0);
	published = smp_load_acquire(&ims1_published);
	index = READ_ONCE(ims1_ifindex);
	why = ims1_unavailable(index, published);
	if (why)
		return ims1_result(why);
	spin_lock(&ims1_session_lock);
	s = ims1_committed;
	spin_unlock(&ims1_session_lock);
	now = ims1_clock();
	if (!ims1_session_visible(&s, k, published, now)) {
		if (s.uncertain)
			return ims1_result(IG_UNCERTAIN);
		if (!s.open_seen)
			return ims1_result(IG_OPEN);
		if (!mode_key_valid(k) || !mode_key_equal(k, s.key))
			return ims1_result(IG_OWNER);
		if (s.opened != s.configs || s.configs != published || published != s.losses + 1)
			return ims1_result(IG_COUNT);
		return ims1_result(IG_CLOCK);
	}
	if (k.owner != READ_ONCE(d17_guard.epoch))
		return ims1_result(IG_OWNER);
	if (d17_view(&pair, 0) || !mode_key_equal(k, n86_key(&pair, 0)))
		return ims1_result(IG_TORN);
	why = ims1_unavailable(index, published);
	if (why || read_seqretry(&d17_lock, seq))
		return ims1_result(why ? why : IG_TORN);
	seq_printf(m, "version=1 channel=193 cid=3 ifindex=%u run_ns=%llu "
		   "owner=%u epoch=%llu card_event=%llu opens=%u configs=%u "
		   "published=%u losses=%u closed_cs=%u act_cs=%u config_cs=%u now_cs=%u\n",
		   index, k.run_ns, k.owner, k.card_epoch, k.card_event,
		   s.opened, s.configs, published, s.losses,
		   s.closed_cs, s.act_cs, s.config_cs, now);
	return ims1_result(IG_OK);
}
DEFINE_SHOW_ATTRIBUTE(ims1_session_v1);
