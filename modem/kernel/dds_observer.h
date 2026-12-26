/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_DDS_OBSERVER_H
#define A22X_DDS_OBSERVER_H

/* The sole Q1 writer reports completed AP publications and committed
 * modem notifications. None of these observations drive the data path. */
#include "mode_observer.h"

#define DDS_EVENTS 32
#define DDS_OBSERVE_NS 20000000000ULL

enum dds_event_type {
	DDS_GET = 1, DDS_GET_REPLY, DDS_SET, DDS_SET_REPLY,
	DDS_OFF, DDS_DEFINE, DDS_ON, DDS_DEFINE_REPLY,
	DDS_ACTION_REPLY, DDS_STATUS, DDS_CONFIG
};

struct dds_event {
	u64 at;
	u8 lane, kind, value, cause;
};

struct dds_keys {
	struct a22x_mode_key slot[2];
};

struct dds_trace {
	struct dds_keys keys;
	struct dds_event events[DDS_EVENTS];
	u64 serial;
	u32 count;
	bool incomplete;
};

static inline bool dds_valid(struct dds_keys k)
{
	return mode_key_valid(k.slot[0]) && mode_key_valid(k.slot[1]) &&
	       k.slot[0].run_ns == k.slot[1].run_ns && k.slot[0].owner == k.slot[1].owner;
}

static inline bool dds_current(const struct dds_trace *t, struct dds_keys k)
{
	return t->serial && dds_valid(k) &&
	       mode_key_equal(t->keys.slot[0], k.slot[0]) &&
	       mode_key_equal(t->keys.slot[1], k.slot[1]);
}

static inline struct dds_event dds_tx(u32 lane, u8 main, u8 sub, u8 op,
				      const u8 *data, u32 len)
{
	struct dds_event e = {};

	if (lane > 1)
		return e;
	e.lane = lane;
	if (main == 8 && sub == 0x16) {
		if (op == 2 && !len)
			e.kind = DDS_GET;
		else if (op == 3 && len == 2 && data && data[0] == lane && !data[1])
			e.kind = DDS_SET;
	} else if (main == 0x0d && op == 3 && len >= 2 && data &&
		   data[1] == (lane ? 5 : 1)) {
		if (sub == 1 && data[0] == 1)
			e.kind = DDS_DEFINE;
		else if (sub == 4 && data[0] <= 1)
			e.kind = data[0] ? DDS_ON : DDS_OFF;
	}
	return e;
}

/* p is the committed CCCI frame, without the ring prefix. Never copy a
 * packet or an address. The generic replies cannot name a context. */
static inline struct dds_event dds_rx(const u8 *p, u32 n, u32 word)
{
	struct dds_event e = {};
	u32 port = word & 65535;

	if ((port != 193 && port != 195) || n < 24 || n > 4096 ||
	    q1_u32(p) || q1_u32(p + 4) != n || q1_u32(p + 8) != word ||
	    q1_u32(p + 12) || ((u32)p[16] | (u32)p[17] << 8) != n - 16)
		return e;
	e.lane = port == 195;
	if (p[20] == 8 && p[21] == 0x16 && p[22] == 2 && p[23] <= 1) {
		e.kind = DDS_GET_REPLY;
		e.value = p[23];
	} else if (p[20] == 0x80 && p[21] == 1 && p[22] == 2 && n >= 28) {
		if (p[23] == 8 && p[24] == 0x16)
			e.kind = DDS_SET_REPLY;
		else if (p[23] == 0x0d && p[24] == 1)
			e.kind = DDS_DEFINE_REPLY;
		else if (p[23] == 0x0d && p[24] == 4)
			e.kind = DDS_ACTION_REPLY;
		if (e.kind)
			e.value = p[27];
	} else if (p[20] == 0x0d && p[22] == 3 && p[23] == (e.lane ? 5 : 1)) {
		if (p[21] == 0x10 && n >= 26 && p[24] >= 1 && p[24] <= 3) {
			e.kind = DDS_STATUS;
			e.value = p[24];
			e.cause = p[25];
		} else if (p[21] == 9 && n >= 280) {
			e.kind = DDS_CONFIG;
		}
	}
	return e;
}

static inline void dds_record(struct dds_trace *t, struct dds_keys k, struct dds_event e)
{
	if (e.lane > 1 || !e.kind)
		return;
	if (e.kind == DDS_GET) {
		u64 serial = t->serial;

		t->count = 0;
		t->incomplete = true;
		if (!dds_valid(k) || serial == ~0ULL || e.at < k.slot[0].run_ns)
			return;
		t->keys = k;
		t->serial++;
		t->incomplete = false;
	} else if (!t->count || t->incomplete) {
		return;
	} else if (!dds_current(t, k) || e.at < t->events[t->count - 1].at) {
		t->incomplete = true;
		return;
	} else if (e.at - t->events[0].at > DDS_OBSERVE_NS) {
		return;
	}
	if (t->count >= DDS_EVENTS) {
		t->incomplete = true;
		return;
	}
	t->events[t->count++] = e;
}

#endif
