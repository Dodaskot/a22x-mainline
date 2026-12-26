/* SPDX-License-Identifier: GPL-2.0-only */
#include "ims2_session.h"

static DEFINE_SPINLOCK(ims2_session_lock);
static struct ims2_session ims2_committed;

static void ims2_session_rx(const u8 *p, u32 n, u32 word)
{
	struct a22x_mode_key k;

	if ((word & 65535) != 195 || n < 24 || p[20] != 0x0d ||
	    (p[21] != 9 && p[21] != 0x10) || p[23] != 6)
		return;
	k = n86_key(&d17_live, 1);
	spin_lock(&ims2_session_lock);
	ims2_session_receive(&ims2_committed, p, n, word, k, ktime_get_boottime_ns());
	spin_unlock(&ims2_session_lock);
}

/* The card whose configuration is on record is gone, or the record cannot
 * be continued. Both sides count from zero again: without that the first
 * change of the card left SIM2 without IMS until the next start. */
static bool ims2_card_gone(bool *absent, u64 now)
{
	const struct d17_slot *slot = &d17_live.slot[1];
	struct a22x_mode_key k = n86_key(&d17_live, 1);
	static u64 again;
	bool gone, lost;

	*absent = d17_live.valid && !d17_live.lost && !slot->gaps &&
		  slot->v.seen && slot->v.status == SIM2_ABSENT;
	if (!*absent && !mode_key_valid(k))
		return false;
	spin_lock(&ims2_session_lock);
	lost = ims2_committed.phase == IMS2_UNCERTAIN;
	gone = ims2_committed.configs &&
	       (*absent || !mode_key_equal(k, ims2_committed.key));
	spin_unlock(&ims2_session_lock);
	if (!gone && lost && now >= again) {
		again = now + 30000000000ULL;
		return true;
	}
	return gone;
}

static void ims2_session_forget(void)
{
	spin_lock(&ims2_session_lock);
	ims2_committed = (struct ims2_session) {};
	spin_unlock(&ims2_session_lock);
}
