/* SPDX-License-Identifier: GPL-2.0-only */
/* A frame of the modem was lost, for example under a heavy load. What was
 * known of the card and its registration is void then, and the modem reports
 * only changes: it would stay unknown until the next one, or for good. Ask
 * for it with the requests of the stock RIL (DZC3): the card with 0501, there
 * only after a first report of the card, and then each domain with 0805.
 * Same worker as d17_capture(), so d17_live does not move meanwhile. */
static struct { unsigned long long next; unsigned int tries; unsigned char turn; } d17_asked[2];
static unsigned int d17_ask_n;

static void d17_ask_tick(unsigned long long now)
{
	static const u8 domain[2][2] = { { 255, 2 }, { 255, 3 } };
	unsigned int i;

	if (!d17_live.valid || d17_live.lost || d17_guard.pending || q1_live.blocked)
		return;
	for (i = 0; i < 2; i++) {
		const struct d17_slot *b = &d17_live.slot[i];
		struct q1_ap_step get = { 0, 0x05, 0x01, 2, 0, NULL, (u8)i };

		if (!b->stale) {
			d17_asked[i].tries = d17_asked[i].turn = 0;
			d17_asked[i].next = 0;
			continue;
		}
		/* The first report itself was lost: no other one may ever come. */
		if (!b->known && !d17_asked[i].next)
			d17_asked[i].next = now + 10000000000ULL;
		if (now < d17_asked[i].next ||
		    (i ? !q1_ipc1_available() : READ_ONCE(q1_live.cap.phase) != Q1_CAP_DONE))
			continue;
		if (b->v.card_event && b->v.status == SIM2_READY) {
			unsigned int want = d17_asked[i].turn & 1U;

			if (b->v.reg_event[want])
				want ^= 1U;
			get = (struct q1_ap_step){ 0, 0x08, 0x05, 2, 2, domain[want], (u8)i };
		}
		if (!q1_ap_publish(&get, now))
			return;
		d17_asked[i].turn++;
		d17_ask_n++;
		/* 0.3 s between the three questions of a round, then twice as
		 * long for each round, a minute at most. */
		d17_asked[i].next = now + min_t(u64, 300000000ULL << min_t(u32, d17_asked[i].tries, 8U),
						60000000000ULL);
		if (!(d17_asked[i].turn % 3U))
			d17_asked[i].tries++;
		return;		/* one frame at a time */
	}
}
