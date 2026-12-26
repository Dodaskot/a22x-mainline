/* SPDX-License-Identifier: GPL-2.0-only */
/* q1_tick is the only writer. Observe its private, already validated RX copy.
 * The legacy sim_pin scanner, receive cursors, and owner are independent.
 * A timestamp is the observation time of a batch, never an air-interface time. */
#include "d17_channels.h"
#include "d17_signal.h"
#include "d17_nr.h"
#include "d17_radio.h"

struct d17_slot {
	struct sim2_tracker v;
	/* gaps: losses since the last complete state of the card. Zero again as
	 * soon as a report after the loss tells it: all else is newer anyway. */
	unsigned long long gaps, card_ns, reg_ns[2];
	unsigned char stale;	/* lost something, d17_ask.inc asks for it */
	unsigned char known;	/* this port has reported its card before */
};

struct d17_pair {
	unsigned long long run_ns;
	struct d17_slot slot[2];
	unsigned int cursor;
	unsigned char valid, lost;
	struct d17_signal signal2;
	struct d17_nr nr2;
	struct d17_radio radio[2];
};

/* SPDX-License-Identifier: GPL-2.0-only */
/* Aggregate, advisory diagnostics only. A single Q1 writer, no MMIO,
 * allocations or extra queue reads. The counters never govern acceptance.
 * Counts of observed frames include any discarded candidate batches. */
struct d17q_counters {
	unsigned int defer, resume, expired, discard, reader;
	unsigned int range, clock, frame, gap, settled;
	unsigned int bad[2], seq[2], card[2], reg[2];
};
static struct d17q_counters d17q;

static inline void d17q_bump(unsigned int *p)
{
	unsigned int x = READ_ONCE(*p);

	if (x != ~0U)
		WRITE_ONCE(*p, x + 1U);
}

static DEFINE_SEQLOCK(d17_lock);
static struct d17_pair d17_live;

static void d17_publish(const struct d17_pair *next)
{
	write_seqlock(&d17_lock);
	d17_live = *next;
	write_sequnlock(&d17_lock);
}

/* Single writer only. Readers see !valid throughout a deferred cut. */
#define D17Q_TRIES 16U
#define D17Q_NS 20000000ULL
#define D17Q_USED (Q1_RX / 2U)
static struct d17_guard {
	unsigned int epoch, phase, ipc1, pending, rd, cut, end;
	unsigned int virgin, cold, earlier[2 * (D17Q_TRIES - 1)];
	unsigned long long since, last;
} d17_guard;

static void d17_reset(void)
{
	struct d17_pair empty = { 0 };

	d17_guard = (struct d17_guard){ 0 };
	/* Empty local history is available only at the original q1_init floor. */
	d17_guard.rd = q1_live.rx;
	d17_guard.virgin = !READ_ONCE(q1_ap_first_ns) && !q1_live.count &&
		!q1_live.cap.owner_epoch && !q1_live.cap.rx_seen[0] && !q1_live.cap.rx_seen[1] &&
		q1_live.cap.phase == Q1_CAP_IDLE && q1_live.cap.ipc1_phase == Q1_CAP_IDLE;
	d17_publish(&empty);
}

/* Startup is an ownership edge. Follow it only on a current, fully
 * completed queue receipt, before carrying any card or registration
 * evidence across a first primary owner. This runs in the writer, never
 * changes the modem protocol and never clears a gap. */
static struct {
	unsigned int joined[2], unmatched, owner, early;
} d17b;

static int d17_no_subscription(const struct d17_slot *b)
{
	const struct sim2_tracker *s = &b->v;

	return s->status == SIM2_NO_REPORT && !s->card_event && !b->card_ns &&
	       !s->reg_event[0] && !s->reg_event[1] && !s->reg[0] && !s->reg[1] &&
	       !s->act[0] && !s->act[1] && !b->reg_ns[0] && !b->reg_ns[1] && !b->gaps;
}

static int d17_start_commit(unsigned int rd)
{
	const struct q1_cap_state *cap = &q1_live.cap;
	const unsigned char *r;
	const struct sim2_tracker *s;
	unsigned int kind, second, n = q1_live.count;
	static const unsigned char power[] = {7, 0, 255, 255, 1, 1, 3};

	if (!n || n > Q1_MAX || q1_live.blocked || !sim_pin_live.has_cursor ||
	    sim_pin_live.cursor != d17_live.cursor || !d17_live.run_ns ||
	    d17_live.run_ns == ~0ULL || cap->phase == Q1_CAP_RESTARTED ||
	    cap->ipc1_phase == Q1_CAP_RESTARTED)
		return 0;
	r = q1_live.wire + 64 + (n - 1) * Q1_RECORD;
	kind = q1_u32(r + 24);
	if (kind != Q1_CAP_GET && kind != Q1_IPC1_CAP_GET)
		return 0;
	second = kind == Q1_IPC1_CAP_GET;
	if (q1_u32(r) != rd || q1_u32(r + 4) != q1_live.rx ||
	    q1_live.rx != (rd + 40U) % Q1_RX || q1_u32(r + 16) != 23U ||
	    q1_u32(r + 20) != Q1_CAP_REQUEST_SIZE || q1_u32(r + 28) != 2U ||
	    q1_u32(r + 64) || q1_u32(r + 68) != 23U || q1_u32(r + 76) ||
	    (q1_u32(r + 72) & 65535U) != (second ? 195U : 193U) ||
	    memcmp(r + 80, power, sizeof(power)) || !cap->rx_seen[second])
		return 0;
	s = &d17_live.slot[second].v;
	if (!s->seen || !s->epoch || s->epoch == ~0ULL || !s->boundary ||
	    s->boundary > s->events || s->events == ~0ULL ||
	    !d17_no_subscription(&d17_live.slot[second]))
		return 0;
	if (second) {
		if (d17_guard.epoch != cap->owner_epoch || d17_guard.phase != cap->phase ||
		    d17_guard.ipc1 != Q1_CAP_IDLE || cap->ipc1_phase != Q1_CAP_WAIT)
			return 0;
		d17_guard.ipc1 = Q1_CAP_WAIT;
	} else {
		if (d17_guard.epoch || cap->owner_epoch != 1U ||
		    d17_guard.ipc1 != cap->ipc1_phase || d17_guard.phase != Q1_CAP_IDLE ||
		    cap->phase != Q1_CAP_WAIT || !d17_no_subscription(&d17_live.slot[1]))
			return 0;
		d17_guard.epoch = cap->owner_epoch;
		d17_guard.phase = Q1_CAP_WAIT;
	}
	d17q_bump(&d17b.joined[second]);
	return 1;
}

/* Only the verified primary q1_commit path can complete a pending CAP.
 * The frame must belong to our current cut. Never bridge a new owner. */
static void d17_cap_commit(void)
{
	unsigned int rd = q1_u32(q1_snapshot + 8);

	if (!d17_live.valid || d17_live.lost || d17_guard.pending ||
	    d17_live.run_ns != READ_ONCE(q1_ap_first_ns) ||
	    d17_live.cursor != q1_u32(q1_snapshot + 12) ||
	    rd >= Q1_RX || q1_live.rx >= Q1_RX || ((rd | q1_live.rx) & 7U) ||
	    rd == q1_live.rx || sim_pin_dist(rd, q1_live.rx, Q1_RX) >
	    sim_pin_dist(rd, d17_live.cursor, Q1_RX))
		return;
	if ((d17_guard.phase == Q1_CAP_IDLE && q1_live.cap.phase == Q1_CAP_WAIT) ||
	    (d17_guard.ipc1 == Q1_CAP_IDLE && q1_live.cap.ipc1_phase == Q1_CAP_WAIT)) {
		if (!d17_start_commit(rd))
			d17q_bump(&d17b.unmatched);
		return;
	}
	if (d17_guard.epoch != q1_live.cap.owner_epoch)
		return;
	if (d17_guard.phase == Q1_CAP_WAIT && q1_live.cap.phase == Q1_CAP_DONE)
		d17_guard.phase = Q1_CAP_DONE;
	if (d17_guard.ipc1 == Q1_CAP_WAIT && q1_live.cap.ipc1_phase == Q1_CAP_DONE)
		d17_guard.ipc1 = Q1_CAP_DONE;
}

static void d17_stamp(struct d17_slot *slot, unsigned long long now)
{
	struct sim2_tracker *s = &slot->v;
	unsigned int i;

	if (!s->card_event)
		slot->card_ns = 0;
	else if (s->card_event == s->events)
		slot->card_ns = now;
	for (i = 0; i < 2; i++) {
		if (!s->reg_event[i])
			slot->reg_ns[i] = 0;
		else if (s->reg_event[i] == s->events)
			slot->reg_ns[i] = now;
	}
}

static void d17_gap(struct d17_pair *next)
{
	unsigned int i;

	if (next->lost)
		return;
	if (!next->slot[0].v.card_event && !next->slot[1].v.card_event)
		d17q_bump(&d17b.early);
	d17q_bump(&d17q.gap);
	for (i = 0; i < 2; i++) {
		struct d17_slot *s = &next->slot[i];

		sim2_discontinuity(&s->v);
		if (s->gaps != ~0ULL)
			s->gaps++;
		s->stale = 1;
		d17_stamp(s, 0);
	}
	next->lost = 1;
	next->valid = 0;
}

/* After a loss: the card is known again, and the domains of a usable one. */
static void d17_heal(struct d17_slot *slot)
{
	const struct sim2_tracker *s = &slot->v;

	if (!s->seen || !s->card_event || s->status == SIM2_UNKNOWN || s->status == SIM2_NO_REPORT)
		return;
	slot->known = 1;
	slot->gaps = 0;
	if (s->status != SIM2_READY || (s->reg_event[0] && s->reg_event[1]))
		slot->stale = 0;
}

/* Probe only card, domain and signal scalars. Never copy a subscriber identity,
 * payload, network identity, or an entire IPC frame into the observer. */
static void d17_at(struct d17_pair *next, const unsigned char *ring,
		   unsigned int pos, unsigned int n, unsigned long long now)
{
	unsigned char p[26] = { 0 };
	struct d17_slot *slot;
	unsigned int ch, word, gap;
	unsigned long long before;

	sim_pin_copy(p, ring, Q1_RX, pos, n < 23 ? n : 23);
	ch = p[8] | ((unsigned int)p[9] << 8);
	if (ch != 193 && ch != 195)
		return;
	slot = &next->slot[ch == 195];
	/* The stock RIL reads an answer like a report. Here only the one to a
	 * question of d17_ask.inc, so nothing changes as long as nothing is lost. */
	if (slot->stale && p[22] == 2 &&
	    ((p[20] == 5 && p[21] == 1 && n >= 24) || (p[20] == 8 && p[21] == 5 && n == 51))) {
		p[22] = 3;
		p[18] = p[19] = 255;
	}
	/* The state and the kind of the card, two small numbers. */
	if (p[22] == 3 && p[20] == 5 && (p[21] == 1 || p[21] == 7) && n >= 24)
		sim_pin_copy(p + 23, ring, Q1_RX, pos + 23, n > 24 ? 2 : 1);
	if (p[22] == 3 && p[19] == 255) {
		if (p[20] == 8 && p[21] == 5 && n == 51)
			sim_pin_copy(p + 23, ring, Q1_RX, pos + 23, 3);
	}
	word = p[10] | ((unsigned int)p[11] << 8);
	gap = d17_seq_gap(&slot->v, word);
	before = slot->v.events;
	d17_channel_packet(&slot->v, p, n, ch);
	if (!slot->v.seen)
		d17q_bump(&d17q.bad[ch == 195]);
	else if (gap)
		d17q_bump(&d17q.seq[ch == 195]);
	else if (slot->v.events != before) {
		if (slot->v.card_event == slot->v.events)
			d17q_bump(&d17q.card[ch == 195]);
		if (slot->v.reg_event[0] == slot->v.events ||
		    slot->v.reg_event[1] == slot->v.events)
			d17q_bump(&d17q.reg[ch == 195]);
	}
	if (!slot->v.seen || gap) {
		if (slot->gaps != ~0ULL)
			slot->gaps++;
		slot->stale = 1;
	}
	d17_heal(slot);
	if (slot->v.events != before)
		d17_stamp(slot, now);
	if (ch == 195)
		d17_signal_step(&next->signal2, &slot->v, slot->gaps, p, n, ring, pos);
	if (ch == 195)
		d17_nr_step(&next->nr2, &slot->v, slot->gaps, p, n, ring, pos);
	d17_radio_step(&next->radio[ch == 195], &slot->v, slot->gaps, p, n, ring, pos);
}

/* The production scanner already checked this framing before publishing its
 * cursor. Bound this separate walk even if the private copy is malformed. */
static int d17_scan(struct d17_pair *next, const unsigned char *ring,
		    unsigned int at, unsigned int wr, unsigned long long now)
{
	unsigned int left = sim_pin_dist(at, wr, Q1_RX);
	unsigned char h[8];

	while (left) {
		unsigned int n, extent;

		if (left < 32)
			return -1;
		sim_pin_copy(h, ring, Q1_RX, at, 8);
		n = sim_pin_le32(h + 4);
		if (sim_pin_le32(h) != 0xaabbaabbU || n < 16 || n > Q1_RX - 16)
			return -1;
		extent = (n + 23U) & ~7U;
		if (extent > left)
			return -1;
		sim_pin_copy(h, ring, Q1_RX, at + extent - 8, 8);
		if (sim_pin_le32(h) != 0xccddeeffU || sim_pin_le32(h + 4) != 0xccddeeffU)
			return -1;
		d17_at(next, ring, at + 8, n, now);
		at = (at + extent) % Q1_RX;
		left -= extent;
	}
	return 0;
}

/* Time spent suspended also exhausts the budget. The observable event
 * timestamps remain on CLOCK_MONOTONIC, independent of this deadline. */
static int d17q_in_time(void)
{
	unsigned long long t = ktime_get_boottime_ns();

	if (!t || t < d17_guard.last || t < d17_guard.since) {
		d17q_bump(&d17q.clock);
		return 0;
	}
	if (t - d17_guard.since >= D17Q_NS) {
		d17q_bump(&d17q.expired);
		return 0;
	}
	d17_guard.last = t;
	return 1;
}

/* Every snapshot and readback boundary is re-established on the fresh
 * stable ring. Empty intervals occur when adjacent boundaries coincide. */
static int d17q_replay(struct d17_pair *next, unsigned int prior, unsigned int wr,
		       unsigned int depth, unsigned long long now)
{
	unsigned int i, stop;
	const unsigned char *ring = q1_snapshot + 32;

	for (i = 0; i < 2 * (depth - 1); i++) {
		stop = d17_guard.earlier[i];
		if (d17_scan(next, ring, prior, stop, now))
			return -1;
		prior = stop;
	}
	return d17_scan(next, ring, prior, d17_guard.cut, now) ||
	       d17_scan(next, ring, d17_guard.cut, d17_guard.end, now) ||
	       d17_scan(next, ring, d17_guard.end, wr, now);
}

/* Return one to defer RX consumption for this tick only. */
static int d17_capture(void)
{
	unsigned int had = sim_pin_live.has_cursor, prior = sim_pin_live.cursor;
	unsigned int rd, wr, after, retry = d17_guard.pending;
	unsigned int cold = retry ? d17_guard.cold : d17_guard.virgin && !had;
	unsigned long long run = READ_ONCE(q1_ap_first_ns), now;
	struct d17_pair next;

	/* Exactly one original call at the original point in q1_tick. A new
	 * sim_pin_live.cursor proves both real cursor readbacks succeeded. */
	after = sim_pin_observe();
	d17_guard.pending = 0;
	d17_guard.virgin = 0;
	rd = q1_u32(q1_snapshot + 8);
	wr = q1_u32(q1_snapshot + 12);
	next = d17_live;
	if (!run || run != READ_ONCE(q1_ap_first_ns) || ((rd | wr) & 7U) || rd >= Q1_RX || wr >= Q1_RX ||
	    q1_u32(q1_snapshot) != 0xee0000eeU ||
	    q1_u32(q1_snapshot + 4) != 0xee0000eeU ||
	    q1_u32(q1_snapshot + A22X_RING_TAIL_AT(A22X_RPC_RING_NO)) != 0xff0000ffU ||
	    q1_u32(q1_snapshot + A22X_RING_TAIL_AT(A22X_RPC_RING_NO) + 4) != 0xff0000ffU ||
	    q1_u32(q1_snapshot + 16) != Q1_RX || q1_u32(q1_snapshot + 28) != Q1_TX)
		goto failed;
	if (retry || after < Q1_RX) {
		unsigned int used = sim_pin_dist(rd, wr, Q1_RX);

		if (q1_live.cap.owner_epoch != d17_guard.epoch ||
		    q1_live.cap.phase != d17_guard.phase || q1_live.cap.ipc1_phase != d17_guard.ipc1)
			d17q_bump(&d17b.owner);
		if (retry > D17Q_TRIES || !run || run == ~0ULL ||
		    next.lost || q1_live.rx != rd || q1_live.blocked ||
		    q1_live.cap.owner_epoch != d17_guard.epoch ||
		    q1_live.cap.phase != d17_guard.phase || q1_live.cap.ipc1_phase != d17_guard.ipc1 ||
		    d17_guard.phase == Q1_CAP_RESTARTED || d17_guard.ipc1 == Q1_CAP_RESTARTED)
			goto failed;
		if (cold) {
			/* No fabricated scanner cursor. A complete legacy scan must
			 * start at the verified unconsumed reset position on every pass. */
			if (had || prior || next.valid || rd != d17_guard.rd ||
			    q1_live.count || q1_live.cap.owner_epoch ||
			    q1_live.cap.rx_seen[0] || q1_live.cap.rx_seen[1] ||
			    q1_live.cap.phase != Q1_CAP_IDLE || q1_live.cap.ipc1_phase != Q1_CAP_IDLE ||
			    (retry ? next.run_ns != run || next.cursor != rd : next.run_ns || next.cursor))
				goto failed;
			prior = rd;
			next.run_ns = run;
			next.cursor = rd;
		} else if (!had || next.valid == !!retry || next.cursor != prior ||
			   next.run_ns != run || prior >= Q1_RX || (prior & 7U) ||
			   sim_pin_dist(rd, prior, Q1_RX) >= used ||
			   (!retry && sim_pin_dist(d17_guard.rd, rd, Q1_RX) >
			    sim_pin_dist(d17_guard.rd, prior, Q1_RX))) {
			goto failed;
		}
		if (retry && (rd != d17_guard.rd ||
		    used < sim_pin_dist(rd, d17_guard.end, Q1_RX) || !d17q_in_time()))
			goto failed;
		if (used > D17Q_USED || (after < Q1_RX &&
		    (retry >= D17Q_TRIES || sim_pin_dist(rd, after, Q1_RX) > D17Q_USED))) {
			d17q_bump(retry ? &d17q.expired : &d17q.range);
			goto failed;
		}
		if (after < Q1_RX) {
			if ((after & 7U) || sim_pin_dist(rd, after, Q1_RX) < used + 32U)
				goto failed;
			if (!retry) {
				d17_guard.since = d17_guard.last = ktime_get_boottime_ns();
				if (!d17_guard.since || ktime_get_ns() < run) {
					d17q_bump(&d17q.clock);
					goto failed;
				}
				d17q_bump(&d17q.defer);
				d17_guard.rd = rd;
				d17_guard.cold = cold;
			} else {
				d17_guard.earlier[2 * retry - 2] = d17_guard.cut;
				d17_guard.earlier[2 * retry - 1] = d17_guard.end;
			}
			d17_guard.pending = retry + 1;
			d17_guard.cut = wr;
			d17_guard.end = after;
			next.valid = 0;
			d17_publish(&next);
			return 1;
		}
	}
	if (!sim_pin_live.has_cursor || sim_pin_live.cursor != wr) {
		d17q_bump(&d17q.reader);
		goto failed;
	}
	if (next.run_ns && next.run_ns != run) {
		next = (struct d17_pair){ 0 };
		d17_gap(&next);
	}
	if (had && prior == wr) {
		if (!next.valid || next.cursor != prior)
			goto failed;
		return 0;
	}
	if ((next.valid && (!had || next.cursor != prior)) ||
	    (had && (prior >= Q1_RX || (prior & 7U) ||
		     sim_pin_dist(rd, prior, Q1_RX) > sim_pin_dist(rd, wr, Q1_RX)))) {
		d17q_bump(&d17q.range);
		d17_gap(&next);
	}
	now = ktime_get_ns();
	if (now < run) {
		d17q_bump(&d17q.clock);
		goto failed;
	}
	/* On an outer discontinuity take the first good scan only as a floor.
	 * On first-ever attachment the first stable batch is historical data.
	 * The reader must demand later evidence for a new handover. */
	if (retry) {
		if (d17q_replay(&next, prior, wr, retry, now)) {
			d17q_bump(&d17q.frame);
			goto failed;
		}
	} else if (!next.lost && d17_scan(&next, q1_snapshot + 32, had ? prior : rd, wr, now)) {
		d17q_bump(&d17q.frame);
		goto failed;
	}
	if (run != READ_ONCE(q1_ap_first_ns) || (retry && !d17q_in_time()))
		goto failed;
	if (retry)
		d17q_bump(&d17q.resume);
	d17q_bump(&d17q.settled);
	if (!had) {
		next.signal2.boot_ns = 0; /* Never timestamp a historical first cut as fresh. */
		next.radio[0].scg_ns = next.radio[0].signal_ns = 0;
		next.radio[1].scg_ns = next.radio[1].signal_ns = 0;
	}
	next.run_ns = run;
	next.cursor = wr;
	next.valid = 1;
	next.lost = 0;
	d17_guard.rd = rd;
	d17_guard.epoch = q1_live.cap.owner_epoch;
	d17_guard.phase = q1_live.cap.phase;
	d17_guard.ipc1 = q1_live.cap.ipc1_phase;
	d17_publish(&next);
	return 0;

failed:
	d17q_bump(&d17q.discard);
	/* Never publish a partial batch or an old success after an unstable copy. */
	next = d17_live;
	if (!next.lost) {
		d17_gap(&next);
		d17_publish(&next);
	}
	return 0;
}
