/* SPDX-License-Identifier: GPL-2.0-only */
/* Append a packet-domain witness to state. Never replace the legacy report.
 * D17 has independent card, CS and PS counters on IPC0. Its clock is MONOTONIC.
 * Do not read the ring, change a cursor, or promote a registration here. */
static void primary_ps_show(struct seq_file *m, u32 mask, u8 domain, u8 state, u8 act)
{
	struct d17_pair pair;
	const struct d17_slot *slot = &pair.slot[0];
	const struct sim2_tracker *s = &slot->v;
	struct a22x_mode_key k;
	u32 owner = READ_ONCE(q1_live.cap.owner_epoch);
	unsigned int seq = read_seqbegin(&d17_lock);
	unsigned int last, code, access;
	bool registered;

	if (d17_view(&pair, 0))
		goto unknown;
	k = n86_key(&pair, 0);
	if (!mode_key_valid(k) || k.owner != owner || READ_ONCE(d17_guard.pending) ||
	    k.owner != READ_ONCE(d17_guard.epoch) || k.card_epoch > s->boundary ||
	    s->boundary > k.card_event || s->reg_event[1] <= k.card_event ||
	    s->reg_event[1] > s->events || s->events == ~0ULL ||
	    !s->reg[1] || !s->act[1] || s->reg[1] > 256 || s->act[1] > 256 ||
	    slot->card_ns < k.run_ns || slot->reg_ns[1] < slot->card_ns)
		goto unknown;

	/* The newest D17 report must also be the one printed by state.
	 * A later CS indication may hide but cannot supply the packet RAT. */
	last = s->reg_event[0] > s->reg_event[1] ? 0 : 1;
	code = s->reg[1] - 1U;
	access = s->act[1] - 1U;
	registered = code == 2 || code == 6;
	if (domain != last + 2 || act + 1U != s->act[last] || state + 1U != s->reg[last] ||
	    s->reg_event[0] == s->reg_event[1] || s->reg_event[last] > s->events ||
	    slot->reg_ns[last] < slot->reg_ns[1] || slot->reg_ns[last] > ktime_get_ns() ||
	    (mask & ~12U) || !!(mask & BIT(3)) != registered ||
	    !!(mask & BIT(domain)) != (state == 2 || state == 6) ||
	    READ_ONCE(q1_packet_lte) != (registered && access == 33) ||
	    k.owner != READ_ONCE(q1_live.cap.owner_epoch) ||
	    k.run_ns != READ_ONCE(q1_ap_first_ns) || READ_ONCE(d17_guard.pending) ||
	    k.owner != READ_ONCE(d17_guard.epoch) || d17_running() ||
	    read_seqretry(&d17_lock, seq))
		goto unknown;

	seq_printf(m, "ps1_v=1 ps1_valid=1 ps1_run=%llu ps1_owner=%u ps1_epoch=%llu "
		   "ps1_boundary=%llu ps1_card=%llu ps1_card_ns=%llu ps1_event=%llu "
		   "ps1_ns=%llu ps1_latest=%llu ps1_code=%u ps1_act=%u\n",
		   k.run_ns, k.owner, k.card_epoch, s->boundary, k.card_event,
		   slot->card_ns, s->reg_event[1], slot->reg_ns[1],
		   s->reg_event[last], code, access);
	return;
unknown:
	seq_puts(m, "ps1_v=1 ps1_valid=0\n");
}
