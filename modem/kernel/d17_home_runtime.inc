/* SPDX-License-Identifier: GPL-2.0-only */
/* Service writer callbacks. No sends, no changes to the card tracker or
 * the radio state. Only the pre-existing event index ever reaches readers. */
static struct home_card d17_home_card(const struct d17_pair *v, unsigned int lane)
{
	const struct d17_slot *b = &v->slot[lane];
	const struct sim2_tracker *s = &b->v;
	unsigned int phase = lane ? READ_ONCE(q1_live.cap.ipc1_phase) :
				    READ_ONCE(q1_live.cap.phase);

	if (!v->valid || v->lost || b->gaps || s->status != SIM2_READY ||
	    v->run_ns != READ_ONCE(q1_ap_first_ns) || s->events == ~0ULL ||
	    !s->card_event || s->card_event < s->boundary ||
	    s->card_event > s->events || phase != Q1_CAP_DONE ||
	    READ_ONCE(q1_live.blocked))
		return (struct home_card){ 0 };
	return (struct home_card) {
		.run_ns = v->run_ns, .epoch = s->epoch, .card_event = s->card_event,
		.owner = READ_ONCE(q1_live.cap.owner_epoch),
		.channel = lane ? 195U : 193U,
	};
}

static bool d17_home_begin(unsigned int lane, unsigned int id, int is_get)
{
	struct home_card c = { 0 };
	int fresh = 0;

	if (lane > 1)
		return false;
	if (is_get) {
		c = d17_home_card(&d17_live, lane);
		fresh = home_valid(&c) && !d17_guard.pending &&
			q1_scan_at == q1_live.rx && d17_live.cursor == q1_live.rx &&
			q1_read(NULL, A22X_RPC_RING, 12) == q1_live.rx;
		/* No cursor advance and no new receipt. The existing observer
		 * can only classify this case as unsent on an unchanged cut. */
		if (!fresh)
			return false;
	}
	spin_lock(&d17_home_lock);
	home_offer(&d17_home[lane], &c, ktime_get_boottime_ns(), id, is_get, fresh);
	if (d17_home[lane].failure)
		home_last_failure[lane] = d17_home[lane].failure;
	fresh = !is_get || d17_home[lane].phase == HOME_ARMED;
	spin_unlock(&d17_home_lock);
	return fresh;
}

static void d17_home_done(unsigned int lane, unsigned int id)
{
	struct home_card c;

	if (lane > 1)
		return;
	c = d17_home_card(&d17_live, lane);
	spin_lock(&d17_home_lock);
	home_sent(&d17_home[lane], &c, ktime_get_boottime_ns(), id);
	if (d17_home[lane].failure)
		home_last_failure[lane] = d17_home[lane].failure;
	spin_unlock(&d17_home_lock);
}

static void d17_home_rx(unsigned int at, unsigned int word, unsigned int n,
			unsigned int master, unsigned int reply, unsigned int type,
			unsigned int side, unsigned int index)
{
	unsigned int channel = word & 65535U;
	unsigned int lane = channel == 195U;
	struct home_event e = { at, word, n, master, reply };
	struct home_card c;

	if (channel != 193U && channel != 195U)
		return;
	c = d17_home_card(&d17_live, lane);
	spin_lock(&d17_home_lock);
	home_observe(&d17_home[lane], &c, ktime_get_boottime_ns(), &e,
		     side, index, type == 2U && at < Q1_RX);
	if (d17_home[lane].failure)
		home_last_failure[lane] = d17_home[lane].failure;
	spin_unlock(&d17_home_lock);
}
