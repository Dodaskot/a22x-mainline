/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_PRIMARY_RESUME_H
#define A22X_PRIMARY_RESUME_H

#include "primary_open.h"

/*
 * An established CID1 may be closed by the network on a RAT change.
 * Give the *existing* automatic re-open a new, one-shot profile window.
 * Keep only the old binding, never the previous APN. Neither an MM write
 * nor the expiry of a window starts, repeats or closes a transaction.
 */
#define PRIMARY_RESUME_DRAIN_NS 120000000ULL
#define PRIMARY_RESUME_MAX_NS 3500000000ULL
#define PRIMARY_RESUME_WAIT_NS 1200000000ULL

enum primary_resume_phase {
	RESUME_NONE, RESUME_SEEN, RESUME_VERIFIED, RESUME_STAGED
};

struct primary_resume {
	struct home_card cards[2];
	struct primary_open next;
	unsigned long long seen, waiting;
	unsigned int cursor, generation, switches;
	enum primary_resume_phase phase;
};

static inline void primary_resume_reset(struct primary_resume *r)
{
	memzero_explicit(r, sizeof(*r));
}

static inline bool primary_resume_start(struct primary_resume *r,
					 const struct home_card cards[2],
					 unsigned int cursor, unsigned int id,
					 unsigned int switches, unsigned long long now)
{
	if (r->phase || !id || id == ~0U || switches == ~0U || !now ||
	    !primary_pair_valid(cards))
		return false;
	r->cards[0] = cards[0];
	r->cards[1] = cards[1];
	r->cursor = cursor;
	r->generation = id;
	r->switches = switches;
	r->seen = now;
	r->phase = RESUME_SEEN;
	return true;
}

static inline bool primary_resume_current(const struct primary_resume *r,
					   const struct home_card cards[2],
					   unsigned int id, unsigned int switches,
					   unsigned long long now)
{
	return r->phase && r->generation == id && r->switches == switches &&
	       now >= r->seen && now - r->seen < PRIMARY_RESUME_MAX_NS &&
	       (!r->waiting || (now >= r->waiting &&
	        now - r->waiting < PRIMARY_RESUME_WAIT_NS)) &&
	       home_same_card(&r->cards[0], &cards[0]) &&
	       home_same_card(&r->cards[1], &cards[1]);
}

static inline bool primary_resume_commit(struct primary_resume *r,
					  unsigned int cursor, bool closed)
{
	if (r->phase != RESUME_SEEN || cursor != r->cursor)
		return false;
	if (!closed) {
		primary_resume_reset(r);
		return false;
	}
	r->phase = RESUME_VERIFIED;
	return true;
}

static inline bool primary_resume_offer(struct primary_resume *r,
					 const struct primary_open *p,
					 unsigned int id, unsigned int switches,
					 unsigned long long now)
{
	if (r->phase != RESUME_VERIFIED || p->type != 6 ||
	    !primary_resume_current(r, p->cards, id, switches, now) ||
	    !primary_name_valid(p->name))
		return false;
	r->next = *p;
	r->phase = RESUME_STAGED;
	return true;
}

enum primary_resume_result {
	RESUME_DEFAULT, RESUME_WAIT, RESUME_USED, RESUME_DROPPED
};

/* Called only for a definition already due on the old PDN path. */
static inline enum primary_resume_result
primary_resume_take(struct primary_resume *r, struct primary_open *out,
		    const struct home_card cards[2], unsigned int id,
		    unsigned int switches, unsigned long long now, bool eligible)
{
	enum primary_resume_result result = RESUME_DROPPED;

	if (!r->phase)
		return RESUME_DEFAULT;
	if (eligible && !out->type &&
	    primary_resume_current(r, cards, id, switches, now)) {
		if (!r->waiting)
			r->waiting = now;
		if (r->phase != RESUME_STAGED || now - r->seen < PRIMARY_RESUME_DRAIN_NS)
			return RESUME_WAIT;
		if (r->next.type == 6 && primary_unchanged(&r->next, cards)) {
			*out = r->next;
			result = RESUME_USED;
		}
	}
	primary_resume_reset(r);
	return result;
}
#endif
