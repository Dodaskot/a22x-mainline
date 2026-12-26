/* SPDX-License-Identifier: GPL-2.0-only */
/* The PIN of a card, the same for both slots: what the card says about it,
 * and the one command which is under way. Frames and answers are those of the
 * phone's own libsec-ril (IpcProtocol41Sim), which builds them alike for each
 * SIM. No code is ever kept here. Plain C, so that a PC test can take it. */
#ifndef A22X_SIM_LOCK_H
#define A22X_SIM_LOCK_H
#include "card_word.h"
#define SL_VERSION 1U
#define SL_REQUEST 36U
#define SL_BODY 81U
#define SL_REPLY_NS 30000000000ULL
#define SL_DONE 0x8000U		/* the generic answer "done" */
#define SL_UNKNOWN (-1)
enum sl_op { SL_NONE, SL_GET_LOCK, SL_GET_COUNTS, SL_PIN, SL_PUK, SL_OFF, SL_ON, SL_CHANGE, SL_OPS };
enum sl_phase { SL_IDLE, SL_SENT, SL_ANSWERED, SL_LOST };
enum sl_state { SL_NO_REPORT, SL_ABSENT, SL_READY, SL_ASKS_PIN, SL_ASKS_PUK, SL_BLOCKED, SL_OTHER };
struct sl_slot {
	unsigned int card;	/* another number for every card and every start of the modem */
	unsigned int serial;	/* of the commands */
	enum sl_state state;
	enum sl_op op;
	enum sl_phase phase;
	unsigned int code;	/* the modem's answer, as it came */
	unsigned long long sent;
	unsigned char id;
	int enabled, pin, puk;	/* SL_UNKNOWN: nobody has said it yet */
};
struct sl_request {
	unsigned int slot, card;
	enum sl_op op;
	unsigned char size[2], digits[2][8];
};
static inline unsigned int sl_le32(const unsigned char *p)
{
	return p[0] | (unsigned int)p[1] << 8 | (unsigned int)p[2] << 16 | (unsigned int)p[3] << 24;
}
static inline int sl_writes(enum sl_op op)
{
	return op >= SL_PIN && op < SL_OPS;
}
static inline void sl_forget(struct sl_slot *s)
{
	s->enabled = s->pin = s->puk = SL_UNKNOWN;
}
static inline void sl_new_card(struct sl_slot *s, enum sl_state state)
{
	s->card++;
	s->state = state;
	if (s->phase == SL_SENT)
		s->phase = SL_LOST;
	sl_forget(s);
}
/* version, slot 0 or 1, card, operation, two lengths, two zero bytes, two fields of eight digits */
static inline int sl_decode(const unsigned char *p, unsigned int n, struct sl_request *r)
{
	unsigned int i, k, first, second;

	if (n != SL_REQUEST || sl_le32(p) != SL_VERSION || sl_le32(p + 4) > 1 ||
	    !sl_le32(p + 12) || sl_le32(p + 12) >= SL_OPS || p[18] || p[19])
		return 0;
	r->slot = sl_le32(p + 4);
	r->card = sl_le32(p + 8);
	r->op = (enum sl_op)sl_le32(p + 12);
	first = p[16];
	second = p[17];
	if (!sl_writes(r->op)) {
		if (first || second)
			return 0;
	} else {
		if (first < 4 || first > 8 || (r->op == SL_PUK && first != 8))
			return 0;
		if (r->op == SL_PUK || r->op == SL_CHANGE ? second < 4 || second > 8 : second != 0)
			return 0;
	}
	for (k = 0; k < 2; k++) {
		r->size[k] = p[16 + k];
		for (i = 0; i < 8; i++) {
			unsigned char c = p[20 + 8 * k + i];

			if (i < r->size[k] ? c < '0' || c > '9' : c != 0)
				return 0;
			r->digits[k][i] = c;
		}
	}
	return 1;
}
/* The data of the one frame, and its sub-command. Main command 05. */
static inline unsigned int sl_body(const struct sl_request *r, unsigned char *b, unsigned char *sub, unsigned char *type)
{
	/* A PUK comes with the new PIN, and the new PIN goes first. Seen in the
	 * frame which the stock code itself makes; until n140 it was the other
	 * way round, and the card took the new PIN for a wrong PUK. */
	const unsigned int one = r->op == SL_PUK, two = !one;
	unsigned int i, at = 0, second = 0, n = 0;

	for (i = 0; i < SL_BODY; i++)
		b[i] = 0;
	*type = sl_writes(r->op) ? 3 : 2;
	switch (r->op) {
	case SL_GET_LOCK:
		*sub = 2;
		b[0] = 3;		/* the PIN of the card, "SC" */
		return 1;
	case SL_GET_COUNTS:
		*sub = 0x0f;
		return 0;
	case SL_PIN: case SL_PUK:	/* IpcTxSetPinStatus */
		*sub = 1;
		b[0] = 3; b[1] = r->size[one]; b[2] = r->size[two];
		at = 3; second = 11; n = 19;
		break;
	case SL_OFF: case SL_ON:	/* IpcTxSetPhoneLock */
		*sub = 2;
		b[0] = 3; b[1] = r->op == SL_ON; b[2] = r->size[0];
		at = 3; second = 0; n = 42;
		break;
	case SL_CHANGE:			/* IpcTxSetChangeLockPwd */
		*sub = 3;
		b[0] = 3; b[1] = r->size[0]; b[2] = r->size[1];
		at = 3; second = 42; n = 81;
		break;
	default:
		return 0;
	}
	for (i = 0; i < r->size[one]; i++)
		b[at + i] = r->digits[one][i];
	for (i = 0; second && i < r->size[two]; i++)
		b[second + i] = r->digits[two][i];
	return n;
}
enum sl_verdict { SL_MAY, SL_WAIT, SL_GONE, SL_UNFIT };
/* A code goes only to the very card it was typed for, and only while the card can use it. */
static inline enum sl_verdict sl_admit(const struct sl_slot *s, const struct sl_request *r, unsigned long long now)
{
	if (!s->card || s->card != r->card)
		return SL_GONE;
	switch (r->op) {
	case SL_PIN:
		if (s->state != SL_ASKS_PIN)
			return SL_UNFIT;
		break;
	case SL_PUK:
		if (s->state != SL_ASKS_PUK)
			return SL_UNFIT;
		break;
	case SL_GET_COUNTS:
		if (s->state != SL_READY && s->state != SL_ASKS_PIN && s->state != SL_ASKS_PUK && s->state != SL_BLOCKED)
			return SL_UNFIT;
		break;
	default:
		if (s->state != SL_READY)
			return SL_UNFIT;
	}
	return s->phase == SL_SENT && now - s->sent < SL_REPLY_NS ? SL_WAIT : SL_MAY;
}
static inline void sl_begin(struct sl_slot *s, enum sl_op op, unsigned char id, unsigned long long now)
{
	s->serial++;
	s->op = op;
	s->id = id;
	s->code = 0;
	s->sent = now;
	s->phase = SL_SENT;
	/* What was read before a code says nothing about the time after it. */
	if (op == SL_OFF || op == SL_ON || op == SL_CHANGE)
		s->enabled = SL_UNKNOWN;
	if (sl_writes(op))
		s->pin = s->puk = SL_UNKNOWN;
}
static inline void sl_uncertain(struct sl_slot *s)
{
	if (s->phase == SL_SENT)
		s->phase = SL_LOST;
}
static inline void sl_card(struct sl_slot *s, unsigned int word, unsigned int part)
{
	enum sl_state state;

	switch (card_status_word(word)) {
	case CARD_READY: state = SL_READY; break;
	case CARD_ABSENT: state = SL_ABSENT; break;
	case CARD_USED:
		if (s->state != SL_NO_REPORT)
			return;
		state = SL_READY;
		break;
	case CARD_LOCK:
		state = word != 3 ? SL_OTHER : part == 1 ? SL_ASKS_PIN : part == 2 ? SL_ASKS_PUK :
			part == 5 ? SL_BLOCKED : SL_OTHER;
		break;
	case CARD_ERROR: case CARD_OTHER: state = SL_OTHER; break;
	default: return;
	}
	if (state == SL_ABSENT ? s->state != SL_ABSENT : s->state == SL_ABSENT || !s->card)
		sl_new_card(s, state);
	s->state = state;
	/* Only a card whose PIN is on asks for it, and one with no tries left asks for its PUK. */
	if (state == SL_ASKS_PIN || state == SL_ASKS_PUK || state == SL_BLOCKED)
		s->enabled = 1;
	if (state == SL_ASKS_PUK || state == SL_BLOCKED)
		s->pin = 0;
	if (state == SL_BLOCKED)
		s->puk = 0;
}
/* One complete frame of the modem, from its SIPC header on: length, two numbers, command, type, data. */
static inline void sl_receive(struct sl_slot *s, const unsigned char *p, unsigned int n)
{
	unsigned int i, apps;
	int mine;

	if (n < 7 || (p[0] | (unsigned int)p[1] << 8) != n)
		return;
	if (p[4] == 1 && p[5] == 1 && p[6] == 3 && n == 7) {
		sl_new_card(s, SL_NO_REPORT);
		return;
	}
	mine = p[6] == 2 && s->phase == SL_SENT && p[3] == s->id;
	if (p[4] == 0x80 && p[5] == 1 && n >= 12) {
		unsigned char sub = s->op == SL_GET_COUNTS ? 0x0f : s->op == SL_CHANGE ? 3 :
			s->op == SL_PIN || s->op == SL_PUK ? 1 : 2;

		if (mine && p[7] == 5 && p[8] == sub && p[9] == (sl_writes(s->op) ? 3 : 2)) {
			s->code = p[10] | (unsigned int)p[11] << 8;
			s->phase = SL_ANSWERED;
		}
		return;
	}
	if (p[4] != 5)
		return;
	if (p[5] == 1 && n >= 9 && (p[6] == 3 || p[6] == 2)) {
		sl_card(s, p[7], p[8]);
	} else if (p[5] == 7 && n == 8 && p[6] == 3) {
		if (card_type_word(p[7]) == CARD_ABSENT)
			sl_card(s, 0x80, 0);
	} else if (p[5] == 2 && p[6] == 2 && n == 9 && p[7] == 3 && p[8] <= 1) {
		s->enabled = p[8];
		if (mine && s->op == SL_GET_LOCK) {
			s->code = SL_DONE;
			s->phase = SL_ANSWERED;
		}
	} else if (p[5] == 0x0f && p[6] != 1 && n >= 8) {
		/* IpcRxSecSimAppInfo: a number, then 24 bytes for each application. Its state is byte 18,
		 * and bytes 20 to 23 are the tries left for PIN1, PIN2, PUK1 and PUK2. */
		apps = p[7];
		for (i = 0; i < apps && 8 + 24 * (i + 1) <= n; i++) {
			const unsigned char *a = p + 8 + 24 * i;

			if ((a[0] != 0 && a[0] != 3) || a[20] > 15 || a[22] > 15)
				continue;	/* neither USIM nor SIM */
			s->pin = a[20];
			s->puk = a[22];
			break;
		}
		if (mine && s->op == SL_GET_COUNTS) {
			s->code = SL_DONE;
			s->phase = SL_ANSWERED;
		}
	}
}
#endif
