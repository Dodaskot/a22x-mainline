/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_IMS1_SESSION_H
#define A22X_IMS1_SESSION_H

#include "mode_observer.h"
#include "ims_v4.h"

/* One serialized AP/RX owner. Monitor only the existing CID 3 commands,
 * never an address, SIP state, extra transaction or permission to retry. */
/* Diagnostic only. Preserve the first violation even when an earlier
 * guard prevents publication of a session receipt. */
enum ims1_fault {
	I1_NONE, I1_ACT, I1_BEFORE_ACT, I1_OWNER, I1_CLOCK, I1_FRAME,
	I1_CONFIG, I1_SHORT, I1_OPEN, I1_STATUS, I1_LOSS
};

struct ims1_session {
	struct a22x_mode_key key;
	u32 opened, configs, losses;
	u32 act_cs, config_cs, closed_cs;
	bool uncertain, open_seen;
	u8 fault;
};

/* Every session which was opened has also ended, seen from its first to its
 * last message under this one card. */
static inline bool ims1_session_closed(const struct ims1_session *s,
				       struct a22x_mode_key k, u32 published, u32 now)
{
	return !s->uncertain && s->opened == published && s->configs == published &&
	       s->losses == published && now > s->closed_cs &&
	       (!s->opened || mode_key_equal(k, s->key));
}

/* An activation is only sent while no session of this CID is open. So it
 * begins a new record when the one before cannot be continued: another
 * card, an attempt which the network refused, or a message which was not
 * understood. The addresses published so far belong to sessions which are
 * over by now. Without this the first change of the card made the record
 * unusable until the next start. Returns the number of this session. */
static inline u32 ims1_session_activate(struct ims1_session *s,
					struct a22x_mode_key k, u32 published,
					u32 now, bool sent)
{
	if (!sent || !mode_key_valid(k) || now < 2 || published >= ~0U - 1) {
		if (!s->uncertain)
			s->fault = I1_ACT;
		s->uncertain = true;
		return published == ~0U ? published : published + 1;
	}
	if (!ims1_session_closed(s, k, published, now))
		*s = (struct ims1_session) {
			.opened = published, .configs = published,
			.losses = published, .closed_cs = published ? now - 1 : 0,
			.fault = s->fault,
		};
	s->key = k;
	s->act_cs = now;
	s->opened++;
	s->open_seen = false;
	return s->opened;
}

static inline void ims1_session_receive(struct ims1_session *s, const u8 *p,
					u32 n, u32 word, struct a22x_mode_key k, u32 now)
{
	if ((word & 65535) != 193 || n < 24 || p[20] != 0x0d ||
	    (p[21] != 9 && p[21] != 0x10) || p[23] != 3 || s->uncertain)
		return;
	if (!s->opened || !mode_key_equal(k, s->key) || !now ||
	    now < s->act_cs || now < s->config_cs || now < s->closed_cs ||
	    n > 4096 || q1_u32(p + 8) != word || q1_u32(p) || q1_u32(p + 4) != n ||
	    q1_u32(p + 12) || ((u32)p[16] | (u32)p[17] << 8) != n - 16 ||
	    p[22] != 3)
		goto uncertain;

	if (p[21] == 9) {
		if (n < 280 || (!(p[24] & 0x80) && !ims_v4_session(p + 24)) ||
		    s->opened != s->configs + 1)
			goto uncertain;
		s->configs++;
		s->config_cs = now;
		return;
	}
	if (n < 26)
		goto uncertain;
	if (p[24] == 1) {
		/* OPEN can precede or follow the matching configuration. */
		if (s->opened != s->losses + 1)
			goto uncertain;
		s->open_seen = true;
		return;
	}
	if (p[24] != 3)
		goto uncertain;
	/* Multiple close notifications for one established CID are one edge. */
	if (s->opened == s->losses)
		return;
	if (!s->open_seen || s->configs != s->opened ||
	    s->configs != s->losses + 1 || now <= s->config_cs)
		goto uncertain;
	s->losses++;
	s->closed_cs = now;
	return;
uncertain:
	/* All inputs are the private committed copy, never re-read a port. */
	if (!s->opened)
		s->fault = I1_BEFORE_ACT;
	else if (!mode_key_equal(k, s->key))
		s->fault = I1_OWNER;
	else if (!now || now < s->act_cs || now < s->config_cs || now < s->closed_cs)
		s->fault = I1_CLOCK;
	else if (n > 4096 || q1_u32(p + 8) != word || q1_u32(p) || q1_u32(p + 4) != n ||
		 q1_u32(p + 12) || ((u32)p[16] | (u32)p[17] << 8) != n - 16 || p[22] != 3)
		s->fault = I1_FRAME;
	else if (p[21] == 9)
		s->fault = I1_CONFIG;
	else if (n < 26)
		s->fault = I1_SHORT;
	else if (p[24] == 1)
		s->fault = I1_OPEN;
	else if (p[24] != 3)
		s->fault = I1_STATUS;
	else
		s->fault = I1_LOSS;
	s->uncertain = true;
}

static inline bool ims1_session_visible(const struct ims1_session *s,
					 struct a22x_mode_key k, u32 published, u32 now)
{
	return !s->uncertain && s->open_seen && mode_key_valid(k) &&
	       mode_key_equal(k, s->key) && s->opened == s->configs &&
	       s->configs == published && published == s->losses + 1 &&
	       s->act_cs > s->closed_cs && s->config_cs >= s->act_cs &&
	       now >= s->config_cs;
}
#endif
