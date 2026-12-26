/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_PRIMARY_FIRST_H
#define A22X_PRIMARY_FIRST_H

#include "primary_open.h"

/* A one-use hint for the very first Internet definition. Never a switch,
 * attach profile, active bearer change, or persistent template update. */
#define PRIMARY_FIRST_TTL_NS 4500000000ULL

/* The first definition waits for the hint without being asked to. Once it
 * is out, a nameless session can stay without any traffic until something
 * opens it again, and whether the service gets a turn in time is nothing to
 * rely on. The wait ends with the hint, with a release by the service, or
 * 1.5 s after the definition was due, but not before the 8.5th second of
 * the modem's run: home lookups start at its 6th second, however early the
 * registration came. Without a service this is the whole loss. */
#define PRIMARY_FIRST_WAIT_NS 1500000000ULL
#define PRIMARY_FIRST_START_NS 8500000000ULL
/* SIM2 can pass through any status while its radio starts. */
#define PRIMARY_FIRST_STEADY_NS 500000000ULL

/* Terminal diagnostics, not a second decision or a ticket for retry.
 * The exported counters never contain a token, profile or identifier. */
enum primary_first_reason {
	PRIMARY_FIRST_PENDING,
	PRIMARY_FIRST_USED,
	PRIMARY_FIRST_ABSENT,
	PRIMARY_FIRST_CLOCK,
	PRIMARY_FIRST_EXPIRED,
	PRIMARY_FIRST_INELIGIBLE,
	PRIMARY_FIRST_ACTIVE,
	PRIMARY_FIRST_INVALID,
	PRIMARY_FIRST_RUN,
	PRIMARY_FIRST_OWNER,
	PRIMARY_FIRST_EPOCH,
	PRIMARY_FIRST_EVENT,
	PRIMARY_FIRST_SWITCH,
	PRIMARY_FIRST_BUSY,
	PRIMARY_FIRST_NO_PAIR,
	PRIMARY_FIRST_CHANGED,
	PRIMARY_FIRST_TEMPLATE,
};

struct primary_first {
	struct primary_open offer;
	unsigned long long accepted;
	unsigned int closed;
	unsigned int reason;
	unsigned long long age_ns;
	/* MONOTONIC, like the registration and the run of the modem. */
	unsigned long long due, held_ns, alone;
	unsigned int released;
};

/* No hint will come. One which comes nevertheless is still taken. */
static inline bool primary_first_release(struct primary_first *f)
{
	if (f->closed || f->accepted)
		return false;
	f->released = 1;
	return true;
}

/* Called only for a first definition which is already due. `busy` is any
 * request on its way to the modem. SIM2 has several of them during these
 * seconds. They end nothing, and an accepted hint waits for their end.
 * `alone` tells that the card of SIM2 cannot be used. */
static inline bool primary_first_wait(struct primary_first *f,
				      unsigned long long now,
				      unsigned long long run_ns, bool eligible,
				      bool alone, bool busy)
{
	if (f->closed || !run_ns || now < run_ns)
		return false;
	if (!f->due)
		f->due = now;
	if (now < f->due)
		return false;
	f->held_ns = now - f->due;
	if (!alone)
		f->alone = 0;
	else if (!f->alone)
		f->alone = now;
	if (alone && now - f->alone >= PRIMARY_FIRST_STEADY_NS)
		return false;
	return eligible && (f->accepted ? busy : !f->released) &&
	       (f->held_ns < PRIMARY_FIRST_WAIT_NS ||
		now - run_ns < PRIMARY_FIRST_START_NS);
}

static inline bool primary_first_accept(struct primary_first *f,
					const struct primary_open *p,
					unsigned long long now, bool eligible)
{
	if (!eligible || !now || f->closed || f->accepted || p->type != 6 ||
	    !primary_pair_valid(p->cards) || !primary_name_valid(p->name))
		return false;
	f->offer = *p;
	f->accepted = now;
	return true;
}

static inline unsigned int primary_first_denied(const struct primary_first *f,
						const struct home_card cards[2],
						unsigned long long now, bool eligible,
						const struct primary_open *out)
{
	unsigned int i;

	if (!f->accepted)
		return PRIMARY_FIRST_ABSENT;
	if (now < f->accepted)
		return PRIMARY_FIRST_CLOCK;
	if (now - f->accepted >= PRIMARY_FIRST_TTL_NS)
		return PRIMARY_FIRST_EXPIRED;
	if (!eligible)
		return PRIMARY_FIRST_INELIGIBLE;
	if (out->type)
		return PRIMARY_FIRST_ACTIVE;
	if (!primary_pair_valid(cards))
		return PRIMARY_FIRST_INVALID;
	for (i = 0; i < 2; i++) {
		const struct home_card *old = &f->offer.cards[i];

		if (old->run_ns != cards[i].run_ns)
			return PRIMARY_FIRST_RUN;
		if (old->owner != cards[i].owner)
			return PRIMARY_FIRST_OWNER;
		if (old->epoch != cards[i].epoch)
			return PRIMARY_FIRST_EPOCH;
		if (old->card_event != cards[i].card_event)
			return PRIMARY_FIRST_EVENT;
	}
	return PRIMARY_FIRST_INVALID;
}

/* Once closed this gate stays closed, even if a later PDN reuses CID 1. */
static inline bool primary_first_close(struct primary_first *f,
				       const struct home_card cards[2],
				       unsigned long long now, bool eligible,
				       struct primary_open *out)
{
	bool ok = !f->closed && f->accepted && now >= f->accepted &&
		  now - f->accepted < PRIMARY_FIRST_TTL_NS && eligible &&
		  !out->type && primary_unchanged(&f->offer, cards);

	if (!f->closed) {
		f->reason = ok ? PRIMARY_FIRST_USED :
			primary_first_denied(f, cards, now, eligible, out);
		if (f->accepted && now >= f->accepted)
			f->age_ns = now - f->accepted;
	}
	if (ok)
		*out = f->offer;
	memzero_explicit(&f->offer, sizeof(f->offer));
	f->closed = 1;
	return ok;
}
#endif
