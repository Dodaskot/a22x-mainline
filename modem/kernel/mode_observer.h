/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_MODE_OBSERVER_H
#define A22X_MODE_OBSERVER_H
/* One passive observer per SIPC port. Does not submit or retry a command.
 * AP publication and the committed RX sink are serialized by the Q1 worker.
 * A response proves a mode only for the card/run observed on both sides. */
#define A22X_MODE_TTL 5000000000ULL
/* An answer may take longer than it stays fresh. On 24.12. the one to a mode
 * change right after calls on EDGE came 5.9 s after the command. */
#define A22X_MODE_WAIT_NS 20000000000ULL
/* No answer comes so late. Until then its number is not given out again. */
#define A22X_MODE_REST_NS 120000000000ULL
enum { A22X_NET_MODE = 0x0a, A22X_NR_CONFIG = 0x3a };

enum a22x_mode_phase {
	MODE_EMPTY, MODE_WAIT, MODE_REPLY, MODE_EXPIRED, MODE_AMBIGUOUS, MODE_UNCONFIRMED
};

struct a22x_mode_key {
	u64 run_ns, card_epoch, card_event;
	u32 owner;
};

struct a22x_mode_record {
	struct a22x_mode_key key;
	u64 id, sent_ns, active_ns, received_ns, faults;
	u16 value;
	u8 seq, type, requested, phase;
};

struct a22x_mode_tracker {
	struct a22x_mode_record last;
	/* The boot second of the last use plus one: a late reply cannot acquire
	 * a fresh meaning. For good, this ran out after 255 commands. */
	u32 used[256];
};

static inline int mode_key_valid(struct a22x_mode_key k)
{
	return k.run_ns && k.run_ns != ~0ULL && k.owner && k.owner != ~0U &&
	       k.card_event && k.card_event != ~0ULL && k.card_epoch && k.card_epoch != ~0ULL;
}

static inline int mode_key_equal(struct a22x_mode_key a, struct a22x_mode_key b)
{
	return a.run_ns == b.run_ns && a.owner == b.owner &&
	       a.card_epoch == b.card_epoch && a.card_event == b.card_event;
}

static inline u8 mode_phase_at(const struct a22x_mode_record *r, struct a22x_mode_key k, u64 now)
{
	if (r->phase == MODE_EMPTY || r->phase == MODE_AMBIGUOUS)
		return r->phase;
	if (!mode_key_valid(k) || !mode_key_equal(k, r->key) ||
	    now < r->sent_ns || now < r->active_ns || now < r->received_ns)
		return MODE_EXPIRED;
	if (r->phase != MODE_REPLY)
		return now - r->sent_ns > A22X_MODE_WAIT_NS ? MODE_EXPIRED : r->phase;
	/* Fresh since the question. A slow answer: since it is there. */
	if (now - (r->received_ns - r->sent_ns > A22X_MODE_TTL ? r->received_ns : r->sent_ns) >
	    A22X_MODE_TTL)
		return MODE_EXPIRED;
	return r->phase;
}

/* Another command has to wait for this one. Never for good: an answer which
 * did not come once kept each later command from the modem until a restart. */
static inline int mode_open(const struct a22x_mode_record *r, u64 now)
{
	u64 limit = r->phase == MODE_AMBIGUOUS ? A22X_MODE_TTL : A22X_MODE_WAIT_NS;

	return r->phase != MODE_EMPTY && r->phase != MODE_REPLY &&
	       (now < r->sent_ns || now - r->sent_ns <= limit);
}

static inline void mode_ambiguous(struct a22x_mode_record *r)
{
	if (r->faults != ~0ULL)
		r->faults++;
	r->phase = MODE_AMBIGUOUS;
	r->value = 0;
	r->received_ns = 0;
}

static inline u32 mode_second(u64 now)
{
	return (u32)(now >> 30) + 1U;	/* 1.07 s, no division */
}

static inline bool mode_spent(const struct a22x_mode_tracker *t, u8 seq, u64 now)
{
	return t->used[seq] &&
	       mode_second(now) - t->used[seq] <= (u32)(A22X_MODE_REST_NS >> 30);
}

static inline int mode_mark(struct a22x_mode_tracker *t, u8 seq, u64 now)
{
	int used = mode_spent(t, seq, now);

	t->used[seq] = mode_second(now);
	return used;
}

/* f includes the eight-byte ring header, n is just the inner CCCI length. */
static inline void mode_prepare_for(struct a22x_mode_tracker *t, unsigned int lane,
				    const u8 *f, u32 n, struct a22x_mode_key k, u64 now,
				    int clean, u8 sub)
{
	struct a22x_mode_record *r = &t->last;
	u64 id = r->id;
	u8 seq, type;
	int shape, reversed, open = mode_open(r, now);

	if (lane > 1 || n < 23 || (q1_u32(f + 16) & 65535) != 194 + 2 * lane)
		return;
	seq = f[26];
	if (f[28] != 8 || f[29] != sub) {
		if (seq == r->seq && open && r->phase != MODE_AMBIGUOUS)
			mode_ambiguous(r);
		return;
	}
	type = f[30];
	shape = ((type == 2 && n == 23) || (sub == A22X_NET_MODE && type == 3 && n == 24)) && f[24] == n - 16 &&
		!f[25] && !f[27] && q1_u32(f + 4) == n && q1_u32(f + 12) == n &&
		!q1_u32(f + 8) && !q1_u32(f + 20);
	reversed = now < r->sent_ns || now < r->active_ns || now < r->received_ns;
	*r = (struct a22x_mode_record){
		.key = k, .id = id == ~0ULL ? id : id + 1,
		.seq = seq, .type = shape ? type : 0, .sent_ns = now,
		.requested = shape && type == 3 ? f[31] : 0, .phase = MODE_UNCONFIRMED
	};
	if (mode_mark(t, seq, now) || !shape || !clean || !mode_key_valid(k) || !now ||
	    seq == 255 || reversed || open || id >= ~0ULL - 1)
		mode_ambiguous(r);
}

static inline void mode_prepare(struct a22x_mode_tracker *t, unsigned int lane,
				const u8 *f, u32 n, struct a22x_mode_key k, u64 now, int clean)
{
	mode_prepare_for(t, lane, f, n, k, now, clean, A22X_NET_MODE);
}

static inline void mode_published(struct a22x_mode_tracker *t, u8 seq,
				  struct a22x_mode_key k, u64 now)
{
	struct a22x_mode_record *r = &t->last;
	if (r->phase != MODE_UNCONFIRMED)
		return;
	if (seq != r->seq || mode_phase_at(r, k, now) != MODE_UNCONFIRMED) {
		mode_ambiguous(r);
		return;
	}
	r->active_ns = now;
	r->phase = MODE_WAIT;
}

/* Only after c26_release() has verified the frame and committed its cursor. */
static inline void mode_received_for(struct a22x_mode_tracker *t, unsigned int lane,
				     const u8 *p, u32 n, struct a22x_mode_key k, u64 now,
				     u8 sub)
{
	struct a22x_mode_record *r = &t->last;
	u8 type, seq;

	if (lane > 1 || n < 23 || (q1_u32(p + 8) & 65535) != 193 + 2 * lane)
		return;
	if (!(p[20] == 8 && p[21] == sub) &&
	    !(n >= 25 && p[20] == 128 && p[21] == 1 && p[23] == 8 && p[24] == sub))
		return;
	seq = p[19];
	/* Late, for a command before this one. It says nothing about this one. */
	if (mode_mark(t, seq, now) && seq != r->seq)
		return;
	type = n == 24 && p[20] == 8 ? 2 :
	       n == 28 && p[20] == 128 && p[25] == 3 ? 3 : 0;
	if (!type || (sub == A22X_NR_CONFIG && (type != 2 || p[23] > 2)) ||
	    r->phase != MODE_WAIT || r->type != type || seq != r->seq ||
	    p[22] != 2 || p[16] != n - 16 || p[17] || q1_u32(p) || q1_u32(p + 4) != n ||
	    q1_u32(p + 12) || !mode_key_valid(k) || !mode_key_equal(k, r->key) ||
	    now < r->sent_ns || !r->active_ns || now <= r->active_ns) {
		mode_ambiguous(r);
		return;
	}
	r->value = type == 2 ? p[23] : p[26] | (u16)p[27] << 8;
	r->received_ns = now;
	r->phase = MODE_REPLY;
}

static inline void mode_received(struct a22x_mode_tracker *t, unsigned int lane,
				 const u8 *p, u32 n, struct a22x_mode_key k, u64 now)
{
	mode_received_for(t, lane, p, n, k, now, A22X_NET_MODE);
}
#endif
