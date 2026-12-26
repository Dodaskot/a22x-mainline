/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_IMS_EQUIPMENT_H
#define A22X_IMS_EQUIPMENT_H

/* Observe only the normal IPC0 equipment identity GET made by the IMS
 * process. Reuse the same TX/RX ownership and five second bounds as 0a2d.
 * Do not put equipment identity in sec, call events, logs or statistics. */
#define ME_USED 6U
#define ME_DIGITS 14U
struct ims_me {
	struct voice_pref_tracker events;
	u8 digits[ME_DIGITS];
};

static inline bool ims_me_query(const u8 *frame, u32 n)
{
	return n == 24 && (q1_u32(frame + 16) & 0xffff) == 194 &&
	       frame[24] == 8 && !frame[25] && !frame[27] &&
	       frame[28] == 10 && frame[29] == 3 && frame[30] == 2 && frame[31] == 1;
}

static inline void ims_me_start(struct ims_me *m, u8 seq, bool empty, u32 epoch, u64 now)
{
	memzero_explicit(m->digits, sizeof(m->digits));
	voice_pref_start(&m->events, seq, empty, epoch, now);
}

/* Samsung's answer in the DZC3 recordings contains ASCII IMEI + two
 * version digits. Validate the check digit locally. Neither it nor the
 * software version belongs in the registration URN (RFC 7254/7255). */
static inline bool ims_me_format(const u8 *payload)
{
	unsigned int i, sum = 0, nonzero = 0;

	if (payload[0] != 1 || payload[1] != 17)
		return false;
	for (i = 0; i < 17; i++) {
		u8 digit = payload[2+i] - '0';
		if (digit > 9)
			return false;
		if (i >= 15)
			continue;
		if (i < 8)
			nonzero |= digit;
		if (i & 1) {
			digit *= 2;
			if (digit > 9)
				digit -= 9;
		}
		sum += digit;
	}
	for (i = 19; i < 34; i++)
		if (payload[i])
			return false;
	return nonzero && !(sum % 10);
}

static inline void ims_me_rx(struct ims_me *m, const u8 *p, u32 n, u32 epoch, u64 now)
{
	struct voice_pref_result *r = &m->events.last;

	if (n < 23 || (q1_u32(p + 8) & 0xffff) != 193 ||
	    p[19] != r->seq || p[20] != 10 || p[21] != 3 || p[22] != 2)
		return;
	if (r->phase == VP_REPLY) {
		memzero_explicit(m->digits, sizeof(m->digits));
		r->phase = VP_AMBIGUOUS;
		return;
	}
	if (r->phase != VP_WAIT)
		return;
	if (voice_pref_phase_at(r, epoch, now) != VP_WAIT) {
		r->phase = VP_EXPIRED;
		return;
	}
	if (n != 57 || p[16] != 41 || p[17] || !ims_me_format(p+23)) {
		r->phase = VP_AMBIGUOUS;
		return;
	}
	memcpy(m->digits, p+25, ME_DIGITS);
	r->received_ns = m->events.resolved[r->seq] = now;
	r->phase = VP_REPLY;
}

static inline void ims_me_expire(struct ims_me *m, u32 epoch, u64 now)
{
	struct voice_pref_result *r = &m->events.last;

	if (voice_pref_phase_at(r, epoch, now) == VP_EXPIRED) {
		memzero_explicit(m->digits, sizeof(m->digits));
		r->phase = VP_EXPIRED;
	}
}

/* Caller holds q1_me_lock. Reading succeeds at most once per reply.
 * The file has no send path and regular status reads contain no digits
 * from the modem. A short userspace buffer is rejected before this call. */
static inline unsigned int ims_me_take(struct ims_me *m, u32 epoch, u64 now, char out[64])
{
	struct voice_pref_result *r = &m->events.last;
	unsigned int size;

	ims_me_expire(m, epoch, now);
	size = scnprintf(out, 64, "v1 %llu %u", r->id, r->phase);
	if (r->phase == VP_REPLY) {
		out[size++] = ' ';
		memcpy(out+size, m->digits, ME_DIGITS);
		size += ME_DIGITS;
		memzero_explicit(m->digits, sizeof(m->digits));
		r->phase = ME_USED;
	}
	out[size++] = '\n';
	return size;
}
#endif
