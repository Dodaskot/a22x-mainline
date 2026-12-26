/* SPDX-License-Identifier: GPL-2.0-only */
/* Associate an existing home network reply with a card and a local event
 * index. Never receives body bytes. Single writer, two independent lanes. */
#ifndef A22X_HOME_RECEIPT_H
#define A22X_HOME_RECEIPT_H

enum home_phase {
	HOME_IDLE, HOME_ARMED, HOME_WAIT, HOME_PAIRED, HOME_INVALID
};
enum home_side { HOME_DECODED = 1, HOME_DELIVERED = 2 };
enum home_failure {
	HOME_OK, HOME_OFFER_FAILED, HOME_REUSED, HOME_COMMIT_FAILED,
	HOME_DUPLICATE, HOME_SCOPE_CHANGED, HOME_WRONG_REPLY, HOME_EVENT_MISMATCH
};
#define HOME_DEADLINE_NS 5000000000ULL

struct home_card {
	unsigned long long run_ns, epoch, card_event;
	unsigned int owner, channel;
};

struct home_event {
	unsigned int cursor, word, bytes, master, reply;
};

struct home_request {
	struct home_card card;
	struct home_event event;
	unsigned long long serial, began, last;
	unsigned int phase, tx, sides, index, failure;
};

static inline int home_valid(const struct home_card *c)
{
	return c->run_ns && c->epoch && c->epoch <= c->card_event &&
		c->card_event < ~0ULL && c->owner &&
		(c->channel == 193U || c->channel == 195U);
}

static inline int home_same_card(const struct home_card *a, const struct home_card *b)
{
	return home_valid(a) && a->run_ns == b->run_ns &&
	       a->owner == b->owner && a->channel == b->channel &&
	       a->epoch == b->epoch && a->card_event == b->card_event;
}

static inline int home_current(const struct home_request *s,
			       const struct home_card *c, unsigned long long now)
{
	return home_same_card(&s->card, c) && now >= s->last &&
	       s->last >= s->began && now - s->began < HOME_DEADLINE_NS;
}

static inline void home_reject(struct home_request *s, enum home_failure why)
{
	if (!s->failure)
		s->failure = why;
	s->phase = HOME_INVALID;
	s->index = 0;
	s->sides = 0;
}

/* Cancel on index reuse even if the new operation is unrelated.
 * Open an empty receipt before the existing transmission attempt. */
static inline void home_offer(struct home_request *s, const struct home_card *card,
			      unsigned long long now, unsigned int seq, int is_get,
			      int fresh)
{
	unsigned long long serial;

	if (!is_get) {
		if (s->phase != HOME_IDLE && seq == s->tx)
			home_reject(s, HOME_REUSED);
		return;
	}
	serial = s->serial == ~0ULL ? ~0ULL : s->serial + 1U;
	*s = (struct home_request){ .serial = serial, .phase = HOME_INVALID };
	if (!home_valid(card) || !now || serial == ~0ULL ||
	    !fresh || seq > 255U || (card->channel == 195U && seq == 255U)) {
		s->failure = HOME_OFFER_FAILED;
		return;
	}
	s->card = *card;
	s->tx = seq;
	s->began = s->last = now;
	s->phase = HOME_ARMED;
}

/* Called only for a locally committed GET. */
static inline void home_sent(struct home_request *s, const struct home_card *card,
			     unsigned long long now, unsigned int seq)
{
	if (s->phase != HOME_ARMED || seq != s->tx || !home_current(s, card, now)) {
		home_reject(s, HOME_COMMIT_FAILED);
		return;
	}
	s->last = now;
	s->phase = HOME_WAIT;
}

static inline int home_same_event(const struct home_event *a, const struct home_event *b)
{
	return a->cursor == b->cursor && a->word == b->word &&
		a->bytes == b->bytes && a->master == b->master &&
		a->reply == b->reply;
}

/* A valid receipt needs the IPC reply number, both observations of one
 * committed reply, and its still-current existing event number. An index
 * alone is insufficient. Neither observer is allowed to supply both roles. */
static inline void home_observe(struct home_request *s, const struct home_card *card,
				unsigned long long now, const struct home_event *e,
				unsigned int side, unsigned int index, int reply)
{
	if (s->phase == HOME_IDLE || s->phase == HOME_INVALID)
		return;
	if (s->phase != HOME_WAIT || (s->sides & side)) {
		home_reject(s, HOME_DUPLICATE);
		return;
	}
	if (!home_current(s, card, now)) {
		home_reject(s, HOME_SCOPE_CHANGED);
		return;
	}
	if (!reply || (e->word & 65535U) != card->channel || e->reply != s->tx) {
		home_reject(s, HOME_WRONG_REPLY);
		return;
	}
	if ((side != HOME_DECODED && side != HOME_DELIVERED) ||
	    e->bytes != 39U || e->master > 255U || (e->cursor & 7U) ||
	    (side == HOME_DELIVERED ? index != 0 : (!index || index == ~0U)) ||
	    (s->sides && !home_same_event(&s->event, e))) {
		home_reject(s, HOME_EVENT_MISMATCH);
		return;
	}
	s->event = *e;
	if (side == HOME_DECODED)
		s->index = index;
	s->sides |= side;
	s->last = now;
	if (s->sides == (HOME_DECODED | HOME_DELIVERED))
		s->phase = HOME_PAIRED;
}

static inline unsigned int home_index(const struct home_request *s,
				      const struct home_card *card,
				      unsigned long long now)
{
	if (s->phase == HOME_PAIRED && s->sides == 3 && home_current(s, card, now))
		return s->index;
	return 0;
}
#endif
