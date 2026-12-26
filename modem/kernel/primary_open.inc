/* SPDX-License-Identifier: GPL-2.0-only */
/* Implement only the existing Internet DEFINE. Do not retain an APN in
 * either template, change initial attach, or touch any IMS operation. */
static struct primary_open d18_queued;
static u32 d18_named_accept, d18_named_write, d18_named_drop;

static noinline int d18_cards(struct home_card cards[2])
{
	struct d17_pair view;

	if (d17_view(&view, 0))
		return 0;
	cards[0] = d17_home_card(&view, 0);
	cards[1] = d17_home_card(&view, 1);
	return primary_pair_valid(cards);
}

static void d18_named_show(struct seq_file *m)
{
	struct home_card cards[2];
	char pair[PRIMARY_PAIR_BYTES];

	seq_puts(m, " apn0=1");
	if (READ_ONCE(pdn_lane) && d18_cards(cards) && primary_pair_token(pair, cards))
		seq_printf(m, "/%s", pair);
	seq_printf(m, " named=%u/%u/%u", READ_ONCE(d18_named_accept),
		   READ_ONCE(d18_named_write), READ_ONCE(d18_named_drop));
}

static bool d18_blank(bool saved)
{
	BUILD_BUG_ON(sizeof(pdn_define) < 3 + PRIMARY_NAME_BYTES);
	BUILD_BUG_ON(sizeof(pdn_activate) <= 238);
	if (saved != !!READ_ONCE(pdn_lane) || (saved && !d18_saved))
		return false;
	return primary_untouched(saved ? d18_save_def : pdn_define,
				 saved ? d18_save_act : pdn_activate,
				 pdn_apn_set, pdn_apn_pending, pdn_apn_reopen);
}

static bool d18_still_valid(const struct primary_open *p, bool saved)
{
	struct home_card cards[2];
	unsigned long flags;
	bool valid;

	if (!d18_cards(cards) || !primary_unchanged(p, cards))
		return false;
	spin_lock_irqsave(&pdn_apn_lock, flags);
	valid = d18_blank(saved);
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
	return valid;
}

static int d18_submit_primary(const char *type, const char *name, const char *pair)
{
	struct home_card cards[2];
	struct primary_open next;
	unsigned long flags;
	int ret = -EAGAIN;

	if (!q1_ipc1_available() || !d18_cards(cards))
		return ret;
	if (!primary_prepare(&next, cards, type, name, pair))
		return -EINVAL;
	spin_lock_irqsave(&pdn_apn_lock, flags);
	if (d18_blank(true) && !d18_fail && !d18_step && !d18_want) {
		d18_queued = next;
		d18_named_accept++;
		smp_store_release(&d18_want, 2U);
		ret = 0;
	}
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
	memzero_explicit(&next, sizeof(next));
	if (!ret)
		md_wake_thread();
	return ret;
}

static int d18_publish_definition(const struct q1_ap_step *step, u64 now)
{
	struct q1_ap_step once = *step;
	u8 frame[sizeof(pdn_define)];
	u32 cursor;
	int sent;

	if (!d18_active.type)
		return q1_ap_publish(step, now);
	if (step->data != pdn_define || step->ipc1 || step->data_len != sizeof(frame) ||
	    !d18_still_valid(&d18_active, false))
		return 0;
	primary_definition(frame, pdn_define, sizeof(frame), &d18_active);
	once.data = frame;
	cursor = q1_live.tx;
	sent = q1_ap_publish(&once, now);
	memzero_explicit(frame, sizeof(frame));
	if (sent && q1_live.tx != cursor) {
		d18_named_write++;
		if (d18_active.type == 6)
			memcpy(d18_named_cards, d18_active.cards, sizeof(d18_named_cards));
	} else if (sent) {
		memset(d18_named_cards, 0, sizeof(d18_named_cards));
		d18_named_drop++;
	}
	return sent;
}
