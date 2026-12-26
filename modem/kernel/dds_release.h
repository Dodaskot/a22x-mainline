/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_DDS_RELEASE_H
#define A22X_DDS_RELEASE_H
#include "dds_observer.h"

/* A positive, correlated deactivation verdict alone does not release a
 * bearer. Also require the later notification for the old Internet CID.
 * Missing, contradictory and late evidence preserve the original timer. */
#define DDS_RELEASE_NS 1000000000ULL
enum dds_release_phase { RELEASE_IDLE, RELEASE_ACK, RELEASE_STATUS, RELEASE_DONE };

struct dds_release {
	struct dds_keys keys;
	u64 issued, last;
	u8 old, seq, phase;
};

static inline bool release_bound(const struct dds_release *r,
				  struct dds_keys now, u64 at)
{
	return r->phase && dds_valid(now) && at >= r->last &&
	       at >= r->issued && at - r->issued < DDS_RELEASE_NS &&
	       mode_key_equal(r->keys.slot[0], now.slot[0]) &&
	       mode_key_equal(r->keys.slot[1], now.slot[1]);
}

static inline void release_start(struct dds_release *r, u32 old, u32 seq,
				 struct dds_keys keys, u64 at, bool committed)
{
	*r = (struct dds_release){};
	if (old > 1 || seq >= 255 || !committed || !dds_valid(keys) ||
	    at <= keys.slot[old].run_ns)
		return;
	r->keys = keys;
	r->old = old;
	r->seq = seq;
	r->issued = r->last = at;
	r->phase = RELEASE_ACK;
}

static inline void release_observe(struct dds_release *r, struct dds_keys keys,
				   u64 at, const u8 *p, u32 n, u32 word)
{
	struct dds_event e;

	if (!r->phase)
		return;
	if (!release_bound(r, keys, at) || n < 23 || n > 4096 ||
	    q1_u32(p + 8) != word || q1_u32(p) || q1_u32(p + 4) != n ||
	    q1_u32(p + 12) || ((u32)p[16] | (u32)p[17] << 8) != n - 16)
		goto invalid;
	e = dds_rx(p, n, word);
	if (!e.kind) {
		if ((n >= 25 && p[20] == 128 && p[21] == 1 &&
		     p[23] == 13 && p[24] == 4) ||
		    (p[20] == 13 && p[21] == 16 &&
		     (n < 24 || p[23] == (r->old ? 5 : 1))))
			goto invalid;
		return;
	}
	if (r->old != e.lane)
		goto invalid;
	if (r->phase == RELEASE_ACK && e.kind == DDS_ACTION_REPLY &&
	    n == 28 && p[19] == r->seq && p[25] == 3 && !p[26] &&
	    p[27] == 128 && at > r->issued) {
		r->last = at;
		r->phase = RELEASE_STATUS;
		return;
	}
	if (r->phase == RELEASE_STATUS && e.kind == DDS_STATUS &&
	    e.value == 3 && !e.cause && at > r->last) {
		r->last = at;
		r->phase = RELEASE_DONE;
		return;
	}
invalid:
	r->phase = RELEASE_IDLE;
}

static inline bool release_ready(struct dds_release *r, struct dds_keys now,
				  u64 at, u32 target, bool clean)
{
	if (!release_bound(r, now, at) || target != (r->old ^ 1U)) {
		r->phase = RELEASE_IDLE;
		return false;
	}
	if (!clean || r->phase != RELEASE_DONE || at <= r->last)
		return false;
	r->phase = RELEASE_IDLE;
	return true;
}
#endif
