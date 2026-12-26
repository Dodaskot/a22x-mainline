/* SPDX-License-Identifier: GPL-2.0-only */
#include <linux/jiffies.h>
#include "ims1_session.h"

static DEFINE_SPINLOCK(ims1_session_lock);
static struct ims1_session ims1_committed;

/* Exactly cstamp_delta() from net/ipv6/addrconf.c. Do not mix the
 * per-run PDN millisecond counter or BOOTTIME with IFA_CACHEINFO. */
static u32 ims1_clock(void)
{
	return (jiffies - INITIAL_JIFFIES) * 100UL / HZ;
}

/* The card whose session 3 is open or being opened. */
static struct a22x_mode_key ims1_card;

static u32 ims1_session_act(u32 published, bool sent)
{
	struct a22x_mode_key k = n86_key(&d17_live, 0);
	u32 opened;

	ims1_card = k;
	spin_lock(&ims1_session_lock);
	opened = ims1_session_activate(&ims1_committed, k, published,
				       ims1_clock(), sent);
	spin_unlock(&ims1_session_lock);
	return opened;
}

/* The session belongs to a card which is not there any more. An unreadable
 * moment is no change: the next turn decides. */
static bool ims1_card_gone(bool *absent)
{
	const struct d17_slot *slot = &d17_live.slot[0];
	struct a22x_mode_key k = n86_key(&d17_live, 0);

	*absent = d17_live.valid && !d17_live.lost && !slot->gaps &&
		  slot->v.seen && slot->v.status == SIM2_ABSENT;
	if (*absent)
		return true;
	if (!mode_key_valid(k))
		return false;
	if (!mode_key_valid(ims1_card))
		ims1_card = k;
	return !mode_key_equal(k, ims1_card);
}

static void ims1_session_rx(const u8 *p, u32 n, u32 word)
{
	struct a22x_mode_key k;

	if ((word & 65535) != 193 || n < 24 || p[20] != 0x0d ||
	    (p[21] != 9 && p[21] != 0x10) || p[23] != 3)
		return;
	k = n86_key(&d17_live, 0);
	spin_lock(&ims1_session_lock);
	ims1_session_receive(&ims1_committed, p, n, word, k, ims1_clock());
	spin_unlock(&ims1_session_lock);
}
