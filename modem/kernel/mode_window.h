/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_MODE_WINDOW_H
#define A22X_MODE_WINDOW_H

#include "mode_observer.h"

/* Bound the time an accepted command can stay behind unrelated RX, well
 * inside the five second reply window. Never queue another transmission. */
#define A22X_MODE_QUEUE_NS 200000000ULL
struct a22x_mode_ticket {
	struct a22x_mode_key key;
	u64 accepted_ns;
};

enum mode_admission { MODE_SEND, MODE_DRAIN, MODE_DROP };

static inline bool mode_command(u8 group, u8 sub)
{
	return group == 8 && (sub == A22X_NET_MODE || sub == A22X_NR_CONFIG);
}

/* The SIPC transaction number correlates a reply on this port. Other
 * operations can take the AP counter through a full turn between mode
 * queries. A number rests after its use, see A22X_MODE_REST_NS. No extra
 * frames, no change to the CCCI packet sequence and no retry on failure. */
static inline bool mode_free_number(const struct a22x_mode_tracker *net,
				    const struct a22x_mode_tracker *nr,
				    u8 start, u64 now, u8 *selected)
{
	unsigned int i;

	if (mode_open(&net->last, now) || mode_open(&nr->last, now))
		return false;
	for (i = 0; i < 256; i++) {
		u8 candidate = (u8)(start + i);

		if (candidate != 255 && !mode_spent(net, candidate, now) &&
		    !mode_spent(nr, candidate, now)) {
			*selected = candidate;
			return true;
		}
	}
	return false;
}

static inline enum mode_admission
mode_admit(const struct a22x_mode_ticket *ticket, struct a22x_mode_key live,
	   u64 now, bool pending, bool empty)
{
	if (!ticket->accepted_ns || now < ticket->accepted_ns ||
	    now - ticket->accepted_ns >= A22X_MODE_QUEUE_NS ||
	    !mode_key_valid(ticket->key))
		return MODE_DROP;
	/* A deferred snapshot deliberately invalidates its intermediate key. */
	if (pending)
		return MODE_DRAIN;
	if (!mode_key_equal(ticket->key, live))
		return MODE_DROP;
	return empty ? MODE_SEND : MODE_DRAIN;
}

#endif
