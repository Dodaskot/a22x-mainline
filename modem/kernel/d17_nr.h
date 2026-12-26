/* SPDX-License-Identifier: GPL-2.0-only */
/* Optional secondary-cell-group allocation status for IPC1. This is a
 * transition, not a periodic signal. Keep it across identical LTE reports.
 * The queue scanner has already checked the envelope and the sequence. */
#ifndef A22X_D17_NR_H
#define A22X_D17_NR_H
struct d17_nr {
	unsigned long long observed;
	unsigned char active;
};

static inline int d17_nr_ready(const struct sim2_tracker *s)
{
	return s->seen && s->status == SIM2_READY && s->epoch &&
		s->epoch <= s->boundary && s->boundary <= s->card_event &&
		s->card_event < s->reg_event[1] && s->reg_event[1] <= s->events &&
		s->events != ~0ULL && (s->reg[1] == 3 || s->reg[1] == 7) &&
		s->act[1] == 34;
}

static inline void d17_nr_step(struct d17_nr *nr, const struct sim2_tracker *s,
				unsigned long long gaps, const unsigned char *p, unsigned int n,
				const unsigned char *ring, unsigned int pos)
{
	unsigned char scg;

	if (p[8] != 195 || p[9])
		return;
	if (gaps || !s->seen || s->status != SIM2_READY || !s->card_event ||
	    (p[22] == 3 && ((p[20] == 1 && p[21] == 7) ||
			 (p[20] == 5 && p[21] == 1) ||
			 (p[20] == 8 && p[21] == 5 &&
			  ((!s->reg_event[0] && !s->reg_event[1]) ||
			   (s->reg_event[1] && !d17_nr_ready(s))))))) {
		nr->observed = 0;
		return;
	}
	if (p[20] != 8 || p[21] != 0x36 || p[22] != 3)
		return;
	nr->observed = 0;
	/* As for IPC0, allocation is byte 1 of the 0836/3 body. Read only
	 * that scalar, from the validated private cut. A fresh allocation
	 * can precede PS registration, so gate publication separately. */
	if (n < 25 || p[19] != 255)
		return;
	sim_pin_copy(&scg, ring, Q1_RX, pos + 24, 1);
	if (scg > 1)
		return;
	nr->active = scg;
	nr->observed = ktime_get_boottime_ns();
}
#endif
