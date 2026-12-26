/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_VOICE_PREF_OBSERVER_H
#define A22X_VOICE_PREF_OBSERVER_H

/* The IPC0 owner serializes TX and RX. Readers take a copy under the same lock.
 * No pending query can be proven after a reset or a long sleep. */
#define VOICE_PREF_NS 5000000000ULL
enum voice_pref_phase {
	VP_NONE, VP_WAIT, VP_REPLY, VP_EXPIRED, VP_AMBIGUOUS, VP_UNCONFIRMED
};

struct voice_pref_result {
	u64 id, sent_ns, received_ns;
	u32 epoch;
	u8 seq, phase, eutran, utran;
};

struct voice_pref_tracker {
	struct voice_pref_result last;
	/* 0 unused, ~0 unresolved. Keep even a timed-out sequence unavailable.
	 * A successfully matched number can be recycled after the quiet period. */
	u64 resolved[256];
};

static inline unsigned int voice_pref_phase_at(const struct voice_pref_result *r,
					       u32 epoch, u64 now)
{
	if ((r->phase == VP_WAIT || r->phase == VP_REPLY) &&
	    (epoch != r->epoch || now < r->sent_ns || now < r->received_ns ||
	     now - r->sent_ns > VOICE_PREF_NS))
		return VP_EXPIRED;
	return r->phase;
}

/* One IPC0 SIPC GET, no data. Frame comes from q1_ap_publish's verified copy.
 * The 15-bit CCCI sequence and the SIPC master sequence are independent. */
static inline int voice_pref_get(const u8 *frame, u32 n)
{
	return n == 23 && (q1_u32(frame + 16) & 0xffff) == 194 &&
	       frame[24] == 7 && !frame[25] && !frame[27] &&
	       frame[28] == 0x0a && frame[29] == 0x2d && frame[30] == 2;
}

/* Just before the write cursor can move. A failed cursor check or CCIF
 * publication leaves this receipt unconfirmed. No retry or control action. */
static inline void voice_pref_start(struct voice_pref_tracker *t, u8 seq,
				    int empty, u32 epoch, u64 now)
{
	u64 old = t->resolved[seq];
	struct voice_pref_result *r = &t->last;

	t->resolved[seq] = ~0ULL;
	*r = (struct voice_pref_result) {
		.id = r->id + 1, .sent_ns = now, .epoch = epoch, .seq = seq,
		.phase = VP_UNCONFIRMED
	};
	if (!empty || !now || (old && (old >= now || now - old <= VOICE_PREF_NS)))
		r->phase = VP_AMBIGUOUS;
}

static inline void voice_pref_published(struct voice_pref_result *r, u8 seq, int get)
{
	if (r->seq != seq)
		return;
	if (get && r->phase == VP_UNCONFIRMED)
		r->phase = VP_WAIT;
	else if (r->phase == VP_WAIT)
		r->phase = VP_AMBIGUOUS;
}

/* Only after the existing sink has validated, reread and committed this
 * single-message frame. Match its ACK sequence before using the two bytes. */
static inline void voice_pref_received(struct voice_pref_tracker *t, const u8 *p,
				       u32 n, u32 epoch, u64 now)
{
	struct voice_pref_result *r = &t->last;

	if (n != 25 || (q1_u32(p + 8) & 0xffff) != 193 ||
	    p[16] != 9 || p[17] || p[19] != r->seq ||
	    p[20] != 0x0a || p[21] != 0x2d || p[22] != 2 || r->phase != VP_WAIT)
		return;
	if (voice_pref_phase_at(r, epoch, now) != VP_WAIT) {
		r->phase = VP_EXPIRED;
		return;
	}
	r->eutran = p[23];
	r->utran = p[24];
	r->received_ns = t->resolved[r->seq] = now;
	r->phase = VP_REPLY;
}
#endif
