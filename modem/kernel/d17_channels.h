/* SPDX-License-Identifier: GPL-2.0-only */
/* Independent passive copies of the v2 tracker for IPC0 and IPC1. */
#ifndef A22X_SIM2_OBSERVER_H
#define A22X_SIM2_OBSERVER_H
#include "card_word.h"

enum sim2_status {
	SIM2_NO_REPORT, SIM2_UNKNOWN, SIM2_READY, SIM2_ABSENT, SIM2_ERROR,
	SIM2_PIN, SIM2_PUK, SIM2_BLOCKED, SIM2_LOCKED
};

struct sim2_tracker {
	unsigned long long epoch, events;
	unsigned short prev;
	unsigned char seen, status;
	/* Zero stores "no report". The offset preserves every u8 value. */
	unsigned short reg[2], act[2];
	unsigned char unnumbered;
	unsigned char type;	/* kind of the card, zero while unknown */
	/* Event numbers committed with this same private snapshot. */
	unsigned long long boundary, card_event, reg_event[2];
};

static inline const char *sim2_label(unsigned int status)
{
	static const char *const labels[] = {
		"NO_REPORT", "UNKNOWN", "READY", "CARD_NOT_PRESENT", "CARD_ERROR",
		"PIN_REQUIRED", "PUK_REQUIRED", "CARD_BLOCKED", "LOCKED"
	};

	return status < sizeof(labels) / sizeof(labels[0]) ? labels[status] : "UNKNOWN";
}

static inline void sim2_clear_domains(struct sim2_tracker *s)
{
	s->reg[0] = 0;
	s->reg[1] = 0;
	s->act[0] = 0;
	s->act[1] = 0;
	s->reg_event[0] = 0;
	s->reg_event[1] = 0;
}

static inline void sim2_count(struct sim2_tracker *s, int boundary)
{
	if (s->events != ~0ULL)
		s->events++;
	if ((boundary || !s->epoch) && s->epoch != ~0ULL) {
		s->epoch++;
		s->boundary = s->events;
		s->card_event = 0;
	}
}

static inline void sim2_invalidate(struct sim2_tracker *s, unsigned int status)
{
	sim2_count(s, 1);
	sim2_clear_domains(s);
	s->status = status;
}

/* The newest report is the state. A card which stays ready keeps its epoch. */
static inline void sim2_card(struct sim2_tracker *s, unsigned int status)
{
	if (status == SIM2_READY && s->status == SIM2_READY)
		sim2_count(s, 0);
	else
		sim2_invalidate(s, status);
	if (status != SIM2_UNKNOWN)
		s->card_event = s->events;
	if (status == SIM2_ABSENT)
		s->type = 0;
}

static inline void sim2_discontinuity(struct sim2_tracker *s)
{
	sim2_invalidate(s, SIM2_UNKNOWN);
	s->seen = 0;
}

static inline unsigned int sim2_lock_label(unsigned int code, unsigned int facility)
{
	if (code != 3)
		return SIM2_LOCKED;
	return facility == 1 ? SIM2_PIN : facility == 2 ? SIM2_PUK :
	       facility == 5 ? SIM2_BLOCKED : SIM2_UNKNOWN;
}

/* Only the all-zero CCCI sequence word has no counter. In that mode
 * evidence relies on the validated queue cut, not sequence continuity.
 * After a change of mode or a numbered gap only newer reports count. */
static inline int d17_seq_gap(const struct sim2_tracker *s, unsigned int word)
{
	if (!s->seen)
		return 0;
	if (s->unnumbered != (word == 0))
		return 1;
	return word && ((word - s->prev) & 32767U) != 1;
}

/* Caller supplies a bounded header and the 0501 or 0805 fields only. */
static inline void d17_channel_packet(struct sim2_tracker *s, const unsigned char *p,
			       unsigned int n, unsigned int channel)
{
	unsigned int word, seq, cmd, domain;

	if (n < 16 || (channel != 193 && channel != 195) || p[8] != channel || p[9])
		return;
	word = p[10] | ((unsigned int)p[11] << 8);
	seq = word & 32767U;
	if (n < 23 || (word && !(word & 32768U)) || p[0] || p[1] || p[2] || p[3] ||
	    p[12] || p[13] || p[14] || p[15] ||
	    (unsigned int)(p[4] | (p[5] << 8)) != n || p[6] || p[7] ||
	    (unsigned int)(p[16] | (p[17] << 8)) != n - 16) {
		sim2_discontinuity(s);
		return;
	}
	if (d17_seq_gap(s, word)) {
		/* What came in between is lost. This report is not. */
		sim2_invalidate(s, SIM2_UNKNOWN);
	}
	s->prev = seq;
	s->unnumbered = !word;
	s->seen = 1;
	if (p[22] != 3)
		return;
	cmd = ((unsigned int)p[20] << 8) | p[21];
	if (cmd == 0x0101) {
		sim2_invalidate(s, SIM2_NO_REPORT);
		s->type = 0;
		return;
	}
	if (cmd == 0x0507 && n >= 24) {
		if (card_type_word(p[23]) == CARD_ABSENT) {
			sim2_card(s, SIM2_ABSENT);
			return;
		}
		/* Another kind of card, and nobody said that the first left. */
		if (s->status == SIM2_READY && s->type && s->type != p[23]) {
			sim2_invalidate(s, SIM2_READY);
			s->card_event = s->events;
		} else {
			sim2_count(s, 0);
		}
		s->type = p[23];
		return;
	}
	if (cmd == 0x0501 && n >= 24) {
		enum card_word said = card_status_word(p[23]);

		if (said == CARD_USED && (s->status == SIM2_NO_REPORT ||
					  s->status == SIM2_UNKNOWN))
			said = CARD_READY;
		switch (said) {
		case CARD_READY:
			sim2_card(s, SIM2_READY);
			break;
		case CARD_ABSENT:
			sim2_card(s, SIM2_ABSENT);
			break;
		case CARD_ERROR:
			sim2_card(s, SIM2_ERROR);
			break;
		case CARD_LOCK:
			sim2_card(s, sim2_lock_label(p[23], n > 24 ? p[24] : 0));
			break;
		case CARD_OTHER:
			sim2_card(s, SIM2_UNKNOWN);
			break;
		case CARD_USED:
		case CARD_SAME:
			sim2_count(s, 0);
			break;
		}
		return;
	}
	if (cmd != 0x0805)
		return;
	sim2_count(s, 0);
	if (s->status != SIM2_READY)
		return;
	if (n != 51 || p[18] != 255 || p[19] != 255 ||
	    (p[24] != 2 && p[24] != 3)) {
		sim2_clear_domains(s);
		return;
	}
	domain = p[24] - 2;
	s->reg[domain] = (unsigned short)p[25] + 1U;
	s->act[domain] = (unsigned short)p[23] + 1U;
	s->reg_event[domain] = s->events;
}

#endif
