/* SPDX-License-Identifier: GPL-2.0-only */
/* Relative, per-card radio evidence from already validated queue cuts.
 * Never used for activation, network selection or access control. */
#ifndef A22X_D17_RADIO_H
#define A22X_D17_RADIO_H

struct d17_radio {
	unsigned long long scg_ns, signal_ns;
	unsigned short act, reg;
	short dbm;
	unsigned char scg;
};

static inline int d17_radio_attached(const struct sim2_tracker *s)
{
	return s->seen && s->status == SIM2_READY && s->epoch &&
		s->epoch <= s->boundary && s->boundary <= s->card_event &&
		s->card_event < s->reg_event[1] && s->reg_event[1] <= s->events &&
		s->events != ~0ULL && (s->reg[1] == 3 || s->reg[1] == 7) &&
		(s->act[1] == 34 || s->act[1] == 37);
}

/* The caller supplies the channel's own tracker after d17_channel_packet.
 * No 0836 is interpreted as SA. NR in SA is reported by the PS domain.
 * Repeated 0805 with the same registration leaves the allocation intact.
 * An allocation made before PS registration is deliberately not credited. */
static inline void d17_radio_step(struct d17_radio *r, const struct sim2_tracker *s,
				  unsigned long long gaps, const unsigned char *p,
				  unsigned int n, const unsigned char *ring, unsigned int pos)
{
	unsigned char v[4];
	unsigned int raw;

	if (gaps || !d17_radio_attached(s) ||
	    (p[22] == 3 && ((p[20] == 1 && p[21] == 7) ||
			      (p[20] == 5 && p[21] == 1)))) {
		*r = (struct d17_radio){0};
		return;
	}
	if (r->act != s->act[1] || r->reg != s->reg[1]) {
		*r = (struct d17_radio){0};
		/* Do not revive the last PS after a mode boundary. */
		if (p[20] != 8 || p[21] != 5 || p[22] != 3 ||
		    s->reg_event[1] != s->events)
			return;
		r->act = s->act[1];
		r->reg = s->reg[1];
	}
	if (p[22] != 3)
		return;
	if (p[20] == 8 && p[21] == 0x36 && r->act == 34) {
		r->scg_ns = 0;
		r->signal_ns = 0;
		/* The state is byte 1 of the 0836 notification, like IPC1. */
		if (p[19] != 255 || n < 25)
			return;
		sim_pin_copy(v, ring, Q1_RX, pos + 24, 1);
		if (v[0] > 1)
			return;
		r->scg = v[0];
		r->scg_ns = ktime_get_boottime_ns();
	}
	if (p[20] != 7 || p[21] != 6)
		return;
	r->signal_ns = 0;
	if (p[19] != 255 || n != 70)
		return;
	/* Signed little-endian NR RSRP at body offset 23. Only consume
	 * this scalar. 0x7fffffff and malformed values are unavailable. */
	sim_pin_copy(v, ring, Q1_RX, pos + 46, 4);
	raw = (unsigned int)v[0] | ((unsigned int)v[1] << 8) |
		((unsigned int)v[2] << 16) | ((unsigned int)v[3] << 24);
	if (raw < 0U - 160U)
		return;
	r->dbm = -(int)(0U - raw);
	r->signal_ns = ktime_get_boottime_ns();
}
#endif
