/* SPDX-License-Identifier: GPL-2.0-only */
#include "mode_observer.h"

static DEFINE_SPINLOCK(n86_lock);
static struct a22x_mode_tracker n86_ports[2];
/* Independent from the radio access mode, including sequence history.
 * A configuration reply says nothing about network registration. */
static struct a22x_mode_tracker nr_config_ports[2];

static struct a22x_mode_key n86_key(const struct d17_pair *v, unsigned int lane)
{
	const struct d17_slot *slot = &v->slot[lane];
	const struct sim2_tracker *s = &slot->v;
	struct a22x_mode_key k = {};

	if (!v->valid || v->lost || slot->gaps || !s->seen || s->status != SIM2_READY ||
	    v->run_ns != READ_ONCE(q1_ap_first_ns) || READ_ONCE(q1_live.blocked) ||
	    (lane ? READ_ONCE(q1_live.cap.ipc1_phase) : READ_ONCE(q1_live.cap.phase)) != Q1_CAP_DONE)
		return k;
	k.run_ns = v->run_ns;
	k.card_epoch = s->epoch;
	k.card_event = s->card_event;
	k.owner = READ_ONCE(q1_live.cap.owner_epoch);
	return k;
}

/* These hooks run only on the existing Q1 writer. No new owner or queue. */
static bool n86_number(unsigned int lane, u8 *number)
{
	u8 old = *number;
	bool found;

	if (lane > 1)
		return false;
	spin_lock(&n86_lock);
	found = mode_free_number(&n86_ports[lane], &nr_config_ports[lane],
				 old, ktime_get_boottime_ns(), number);
	spin_unlock(&n86_lock);
	if (!found)
		WRITE_ONCE(mode_exhausted[lane], mode_exhausted[lane] + 1);
	else if (*number != old)
		WRITE_ONCE(mode_reallocated[lane], mode_reallocated[lane] + 1);
	return found;
}

static enum mode_admission n86_admit(unsigned int lane)
{
	if (lane > 1 || READ_ONCE(q1_live.blocked))
		return MODE_DROP;
	return mode_admit(&mode_ticket, n86_key(&d17_live, lane),
			  ktime_get_boottime_ns(), d17_guard.pending,
			  q1_read(NULL, A22X_RPC_RING, 12) == q1_live.rx);
}

static bool n86_begin(const u8 *frame, u32 size, unsigned int lane)
{
	int mode, clean = 0;
	bool allowed = true;
	struct a22x_mode_key k = {};

	if (lane > 1 || size < 23)
		return true;
	mode = mode_command(frame[28], frame[29]);
	if (mode) {
		k = n86_key(&d17_live, lane);
		clean = !d17_guard.pending && q1_read(NULL, A22X_RPC_RING, 12) == q1_live.rx;
	} else if (READ_ONCE(n86_ports[lane].last.seq) != frame[26] &&
		   READ_ONCE(nr_config_ports[lane].last.seq) != frame[26]) {
		return true;
	}
	spin_lock(&n86_lock);
	mode_prepare(&n86_ports[lane], lane, frame, size, k, ktime_get_boottime_ns(), clean);
	mode_prepare_for(&nr_config_ports[lane], lane, frame, size, k, ktime_get_boottime_ns(),
			 clean, A22X_NR_CONFIG);
	if (mode) {
		const struct a22x_mode_tracker *ports =
			frame[29] == A22X_NR_CONFIG ? nr_config_ports : n86_ports;
		allowed = ports[lane].last.phase == MODE_UNCONFIRMED;
	}
	spin_unlock(&n86_lock);
	return allowed;
}

static void n86_done(unsigned int lane, u8 seq, u8 sub)
{
	struct a22x_mode_key k;
	struct a22x_mode_tracker *ports;

	if (lane > 1 || (sub != A22X_NET_MODE && sub != A22X_NR_CONFIG))
		return;
	ports = sub == A22X_NR_CONFIG ? nr_config_ports : n86_ports;
	k = n86_key(&d17_live, lane);
	spin_lock(&n86_lock);
	mode_published(&ports[lane], seq, k, ktime_get_boottime_ns());
	spin_unlock(&n86_lock);
}

static void n86_rx(const u8 *p, u32 n, u32 word)
{
	const unsigned int lane = (word & 65535) == 195;
	struct a22x_mode_key k;
	u8 sub;

	if (n < 23 || word != q1_u32(p + 8))
		return;
	if (p[20] == 8)
		sub = p[21];
	else if (n >= 25 && p[20] == 128 && p[21] == 1 && p[23] == 8)
		sub = p[24];
	else
		return;
	if (sub != A22X_NET_MODE && sub != A22X_NR_CONFIG)
		return;
	k = n86_key(&d17_live, lane);
	spin_lock(&n86_lock);
	if (sub == A22X_NET_MODE)
		mode_received(&n86_ports[lane], lane, p, n, k, ktime_get_boottime_ns());
	else
		mode_received_for(&nr_config_ports[lane], lane, p, n, k, ktime_get_boottime_ns(), sub);
	spin_unlock(&n86_lock);
}
