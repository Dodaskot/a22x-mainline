/* SPDX-License-Identifier: GPL-2.0-only */
/* Optional one-shot home-network lookup. All values are local observation
 * metadata. Never accept a command, payload, network address, or identity.
 * The decoder expects exactly 21 little-endian 64-bit words. */
#ifndef A22X_D17_LOOKUP_H
#define A22X_D17_LOOKUP_H

#define D17_LOOKUP_WORDS 21U
#define D17_LOOKUP_SIZE (8U * D17_LOOKUP_WORDS)
#define D17_LOOKUP_NS 100000000ULL

struct d17_match_card {
	unsigned long long epoch, boundary, event, stamp, state, serial;
};

struct d17_selection {
	unsigned long long lane, run, source, control, floor, issued, until, ps;
	struct d17_match_card card[2];
};

static inline int d17_lookup_decode(const unsigned char *data, unsigned int len,
				    struct d17_selection *out)
{
	unsigned long long w[D17_LOOKUP_WORDS];
	struct d17_selection req;
	unsigned int i, j;

	if (!data || !out || len != D17_LOOKUP_SIZE)
		return 0;
	for (i = 0; i < D17_LOOKUP_WORDS; ++i) {
		w[i] = 0;
		for (j = 0; j < 8; ++j)
			w[i] |= (unsigned long long)data[8U*i+j] << (8U*j);
	}
	if (w[0] != 1 || (w[1] != 193 && w[1] != 195) ||
	    !w[2] || w[2] == ~0ULL || !w[3] || w[3] == ~0ULL ||
	    !w[4] || w[4] >= ~0U || w[5] >= ~0U-1U ||
	    !w[6] || w[6] < w[2] || w[6] < w[3] ||
	    w[7] <= w[6] || w[7] == ~0ULL || w[7]-w[6] > D17_LOOKUP_NS ||
	    w[8] > 6)	/* n087: any reported packet state, see d17_lookup_match */
		return 0;
	req = (struct d17_selection) {
		.lane = (w[1] == 195), .run = w[2], .source = w[3],
		.control = w[4], .floor = w[5], .issued = w[6],
		.until = w[7], .ps = w[8]
	};
	for (i = 0; i < 2; ++i) {
		const unsigned long long *v = &w[9U+6U*i];

		if (!v[0] || v[0] > v[1] || v[1] > v[2] || v[2] == ~0ULL ||
		    v[3] < req.run || v[3] > req.issued ||
		    (v[4] != SIM2_READY && v[4] != SIM2_ABSENT && v[4] != SIM2_PIN) ||
		    (v[4] != SIM2_READY && v[1] != v[2]) || v[5] >= ~0ULL-1ULL)
			return 0;
		req.card[i] = (struct d17_match_card) {
			v[0], v[1], v[2], v[3], v[4], v[5]
		};
	}
	if (req.card[req.lane].state != SIM2_READY)
		return 0;
	*out = req;
	return 1;
}

static inline int d17_lookup_fresh(const struct d17_selection *req, unsigned long long now)
{
	return req->issued <= now && now < req->until;
}

/* Called by the serialized service writer only. Both card generations and
 * the complete event index must still match. No independent radio scans. */
static inline int d17_lookup_match(const struct d17_selection *req,
		const struct d17_pair *pair, const struct d17_head_cut *cut,
		const struct home_request home[2], unsigned long long now)
{
	unsigned int i;

	if (!d17_lookup_fresh(req, now) || req->lane > 1 || !cut->continuous ||
	    !pair->valid || pair->lost || pair->run_ns != req->run ||
	    cut->run_ns != req->run || cut->head != req->floor ||
	    cut->control != req->control || cut->source != req->source ||
	    cut->cursor != pair->cursor)
		return 0;
	for (i = 0; i < 2; ++i) {
		const struct d17_match_card *c = &req->card[i];
		const struct d17_slot *b = &pair->slot[i];
		const struct sim2_tracker *s = &b->v;

		if (b->gaps || c->epoch != s->epoch || c->boundary != s->boundary ||
		    c->event != s->card_event || c->stamp != b->card_ns ||
		    c->state != s->status || s->events < c->event || s->events == ~0ULL ||
		    c->serial != home[i].serial || home[i].phase == HOME_ARMED ||
		    home[i].phase > HOME_INVALID ||
		    (home[i].phase == HOME_WAIT &&
		     (home[i].began > now || now-home[i].began < HOME_DEADLINE_NS)))
			return 0;
		/* The tracker stores states plus one; zero means no report. */
		if (i == req->lane &&
		    (s->status != SIM2_READY || s->reg_event[1] <= s->card_event ||
		     s->reg_event[1] > s->events || s->reg[1] != req->ps+1 ||
		     /* n087: the request only reads the card. In roaming over 2G
		      * the packet domain can search for minutes, and it is the
		      * answer that takes the card to LTE. A card registered in
		      * both domains must still agree on home or roaming. */
		     ((s->reg[0] == 3 || s->reg[0] == 7) &&
		      (s->reg[1] == 3 || s->reg[1] == 7) && s->reg[0] != s->reg[1])))
			return 0;
	}
	return 1;
}

#endif
