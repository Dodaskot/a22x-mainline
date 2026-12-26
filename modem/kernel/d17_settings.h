/* SPDX-License-Identifier: GPL-2.0-only */
/* Optional, controller-owned SIM2 settings. No subscriber information,
 * PINs, packet bytes or modem identifiers live in this record. */
#ifndef A22X_D17_SETTINGS_H
#define A22X_D17_SETTINGS_H
#define S2_INFO_BYTES 56U
#define S2_ISSUE_NS 500000000ULL
#define S2_REPLY_NS 4000000000ULL
#define S2_FRESH_NS 30000000000ULL
enum s2_action {
	S2_IDLE, S2_SIM_PROTECTION, S2_CIRCUIT, S2_PACKET,
	S2_DISABLE_PROMPT, S2_ENABLE_PROMPT
};
enum s2_result {
	S2_NONE, S2_EXPECT, S2_OBSERVED, S2_UNCERTAIN, S2_REFUSED
};
struct s2_owner {
	u64 run, epoch, event;
};
struct s2_request {
	struct s2_owner who;
	u64 issued, based_on;
	unsigned int action;
};
struct s2_answer {
	struct s2_request key;
	unsigned int id, sent, phase;
	u64 observed;
	int enabled, reg, act;
};
struct s2_lock_change {
	struct s2_owner who;
	u64 time;
	unsigned int target, acknowledged;
};
struct s2_settings {
	struct s2_answer last;
	struct s2_lock_change change;
};

static inline int s2_is_setting(unsigned int action)
{
	return action == S2_DISABLE_PROMPT || action == S2_ENABLE_PROMPT;
}
static inline int s2_same(const struct s2_owner *a, const struct s2_owner *b)
{
	return a->run == b->run && a->epoch == b->epoch && a->event == b->event;
}
static inline int s2_valid_id(u64 x)
{
	return x && x != ~0ULL;
}
static inline int s2_decode(const u8 *p, unsigned int n, struct s2_request *k)
{
	u64 op;
	unsigned int i;

	if (!p || !k || n < S2_INFO_BYTES || n > S2_INFO_BYTES + 8 ||
	    get_unaligned_le64(p) != 1)
		return 0;
	op = get_unaligned_le64(p + 40);
	if (!op || op > S2_ENABLE_PROMPT)
		return 0;
	k->action = (unsigned int)op;
	k->who.run = get_unaligned_le64(p + 8);
	k->who.epoch = get_unaligned_le64(p + 16);
	k->who.event = get_unaligned_le64(p + 24);
	k->issued = get_unaligned_le64(p + 32);
	k->based_on = get_unaligned_le64(p + 48);
	if (!s2_valid_id(k->who.run) || !s2_valid_id(k->who.epoch) ||
	    !s2_valid_id(k->who.event) || !s2_valid_id(k->issued))
		return 0;
	if (!s2_is_setting(k->action))
		return n == S2_INFO_BYTES && !k->based_on;
	/* Official SIM PIN entry, separate from a request to unlock a SIM. */
	if (n < S2_INFO_BYTES + 4 || !k->based_on || k->based_on >= k->issued)
		return 0;
	for (i = S2_INFO_BYTES; i < n; i++)
		if (p[i] < '0' || p[i] > '9')
			return 0;
	return 1;
}
static inline int s2_bound(const struct s2_request *k, const struct d17_pair *v)
{
	const struct sim2_tracker *s = &v->slot[1].v;

	return v->valid && !v->lost && k->who.run == v->run_ns &&
	       !v->slot[1].gaps && s->seen && s->status == SIM2_READY &&
	       k->who.epoch == s->epoch && k->who.event == s->card_event &&
	       s->boundary && s->card_event >= s->boundary &&
	       s->card_event <= s->events && s->events != ~0ULL;
}
static inline int s2_admit(const struct s2_settings *v, const struct s2_request *k,
			    u64 now, unsigned int sent)
{
	const struct s2_answer *a = &v->last;
	const struct s2_lock_change *c = &v->change;

	if (now < k->issued || now - k->issued >= S2_ISSUE_NS ||
	    k->issued <= a->key.issued || sent == ~0U ||
	    (a->phase == S2_EXPECT && now >= a->key.issued &&
	     now - a->key.issued < S2_REPLY_NS))
		return 0;
	if (!s2_is_setting(k->action))
		return 1;
	/* An ambiguous mutation stays spent for the current card epoch.
	 * A duplicate READY alone never clears that fence. */
	if (c->time && c->who.run == k->who.run && c->who.epoch == k->who.epoch)
		return 0;
	return a->phase == S2_OBSERVED && a->key.action == S2_SIM_PROTECTION &&
	       a->sent == sent && a->key.issued == k->based_on &&
	       s2_same(&a->key.who, &k->who) && a->observed &&
	       k->issued >= a->observed && now - a->observed < S2_FRESH_NS &&
	       a->enabled == (k->action == S2_DISABLE_PROMPT);
}
static inline void s2_begin(struct s2_settings *v, const struct s2_request *k,
			    unsigned int id, unsigned int sent)
{
	v->last = (struct s2_answer){ .key = *k, .id = id, .sent = sent + 1U,
		.phase = S2_EXPECT, .enabled = -1, .reg = -1, .act = -1 };
	if (s2_is_setting(k->action)) {
		v->change = (struct s2_lock_change){ .who = k->who,
			.time = k->issued, .target = k->action == S2_ENABLE_PROMPT };
	}
}
static inline void s2_lost(struct s2_settings *v)
{
	v->last.phase = S2_UNCERTAIN;
	v->last.enabled = v->last.reg = v->last.act = -1;
	v->last.observed = 0;
	if (s2_is_setting(v->last.key.action))
		v->change.acknowledged = 0;
}
/* Only a validated and already released IPC1 response is eligible. A
 * network GET is a point observation and never changes the dual_v1 NOTIs.
 * Generic success is only an acknowledgement. Verify the setting by GET. */
static inline void s2_reply(struct s2_settings *v, const u8 *p, unsigned int n,
			    unsigned int sent, u64 now)
{
	struct s2_answer *a = &v->last;
	struct s2_lock_change *c = &v->change;
	unsigned int op = a->key.action;

	if (!op || !p || n < 23 || p[8] != 195 || p[9] ||
	    p[22] != 2 || p[19] != a->id)
		return;
	if (a->phase != S2_EXPECT || p[18] || now < a->key.issued ||
	    now - a->key.issued >= S2_REPLY_NS || sent != a->sent)
		goto uncertain;
	if (op == S2_SIM_PROTECTION) {
		if (n != 25 || p[20] != 5 || p[21] != 2 || p[23] != 3 || p[24] > 1)
			goto uncertain;
		a->enabled = p[24];
		if (c->time && c->acknowledged && c->time < a->key.issued &&
		    s2_same(&c->who, &a->key.who) && c->target == p[24])
			*c = (struct s2_lock_change){ 0 };
	} else if (op == S2_CIRCUIT || op == S2_PACKET) {
		if (n != 51 || p[20] != 8 || p[21] != 5 || p[24] != op)
			goto uncertain;
		a->act = p[23];
		a->reg = p[25];
	} else if (s2_is_setting(op)) {
		if (n != 28 || p[20] != 128 || p[21] != 1 ||
		    p[23] != 5 || p[24] != 2 || p[25] != 3)
			goto uncertain;
		if (p[26] != 0 || p[27] != 128) {
			a->phase = S2_REFUSED;
			return;
		}
		c->acknowledged = 1;
	} else {
		goto uncertain;
	}
	a->phase = S2_OBSERVED;
	a->observed = now;
	return;
uncertain:
	s2_lost(v);
}
#endif
