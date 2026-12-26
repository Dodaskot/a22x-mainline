/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_IMS2_SESSION_H
#define A22X_IMS2_SESSION_H

/* Observe only committed Q1 notifications. An old netdev, alias and route
 * survive loss of a PDN. A configuration is evidence for one CID only,
 * never a registration or an instruction to reopen it. */
#include "mode_observer.h"
#include "ims_v4.h"

enum ims2_phase {
	IMS2_EMPTY, IMS2_CONFIGURED, IMS2_CLOSED, IMS2_UNCERTAIN
};

struct ims2_session {
	struct a22x_mode_key key;
	u64 config_ns, closed_ns;
	u32 configs, losses;
	u8 phase;
};

static inline void ims2_session_receive(struct ims2_session *s, const u8 *p,
				       u32 n, u32 word, struct a22x_mode_key k, u64 now)
{
	if ((word & 65535) != 195 || n < 24 || n > 4096 ||
	    p[20] != 0x0d || (p[21] != 9 && p[21] != 0x10) || p[23] != 6)
		return;
	if (q1_u32(p + 8) != word || q1_u32(p) || q1_u32(p + 4) != n ||
	    q1_u32(p + 12) || ((u32)p[16] | (u32)p[17] << 8) != n - 16 ||
	    p[22] != 3 || !mode_key_valid(k) || !now ||
	    now < s->config_ns || now < s->closed_ns)
		goto uncertain;
	if (p[21] == 9) {
		/* Same complete IP configuration shape as ims2_config. Neither
		 * the address nor any other part of the payload is copied. */
		if (n < 280 || (!(p[24] & 0x80) && !ims_v4_session(p + 24)) ||
		    s->configs >= ~0U - 1 ||
		    now <= s->config_ns || now <= s->closed_ns)
			goto uncertain;
		s->configs++;
		s->key = k;
		s->config_ns = now;
		s->closed_ns = 0;
		s->phase = IMS2_CONFIGURED;
		return;
	}
	if (n < 26)
		goto uncertain;
	/* A notification before any configuration cannot prove a loss. */
	if (!s->configs)
		return;
	if (!mode_key_equal(k, s->key))
		goto uncertain;
	if (p[24] == 1) {
		/* An unsolicited OPEN without a new configuration cannot
		 * revive an old alias or authorize a competing definition. */
		if (s->phase == IMS2_CLOSED)
			goto uncertain;
		return;
	}
	if (p[24] != 3 || s->phase == IMS2_CLOSED)
		return;
	if (s->phase != IMS2_CONFIGURED || now <= s->config_ns ||
	    s->losses >= ~0U - 1 || s->losses >= s->configs)
		goto uncertain;
	s->closed_ns = now;
	s->losses++;
	s->phase = IMS2_CLOSED;
	return;
uncertain:
	s->phase = IMS2_UNCERTAIN;
}

/* A rejected or not-yet-consumed 0d09 cannot confirm the exported alias.
 * The application independently compares the card and the run. */
static inline int ims2_session_visible(const struct ims2_session *s,
				       struct a22x_mode_key k, u32 published, u64 now)
{
	if (!mode_key_valid(k) || s->configs != published || s->phase == IMS2_UNCERTAIN ||
	    s->config_ns > now || s->closed_ns > now)
		return 0;
	if (!s->configs)
		return s->phase == IMS2_EMPTY;
	return mode_key_equal(k, s->key) &&
	       (s->phase == IMS2_CONFIGURED || s->phase == IMS2_CLOSED);
}

#endif
