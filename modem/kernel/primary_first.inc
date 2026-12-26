/* SPDX-License-Identifier: GPL-2.0-only */
#include "primary_first.h"

/* The writer only stages metadata. The serialized Q1 worker consumes it
 * immediately before the existing first DEFINE and still rechecks the
 * template and both cards in d18_publish_definition(). */
static struct primary_first d18_first;
static u32 d18_first_taken;

static bool d18_first_unopened(void)
{
	return !READ_ONCE(pdn_phase) && !READ_ONCE(pdn_lane) &&
	       !READ_ONCE(pdn_reopen) && !READ_ONCE(d18_switches) &&
	       !READ_ONCE(d18_step) && !READ_ONCE(d18_fail) &&
	       !smp_load_acquire(&d18_want) && !READ_ONCE(d18_named_open);
}

/* call_want is any request of the service, not only a call. */
static bool d18_first_busy(void)
{
	return READ_ONCE(call_want) || !q1_ipc1_available();
}

static bool d18_first_candidate(void)
{
	return d18_first_unopened() && !d18_first_busy();
}

/* The offer needs both cards. Do not wait for one which has reported that
 * it is absent, locked or faulty. No report yet is not an answer. */
static noinline bool d18_first_possible(void)
{
	struct d17_pair view;

	return d17_view(&view, 1) || !view.slot[1].v.seen ||
	       view.slot[1].v.status <= SIM2_READY;
}

static bool d18_first_wait(u64 now)
{
	unsigned long flags;
	bool alone, wait;

	if (READ_ONCE(d18_first.closed))
		return false;
	alone = !d18_first_possible();
	spin_lock_irqsave(&pdn_apn_lock, flags);
	wait = primary_first_wait(&d18_first, now, READ_ONCE(q1_ap_first_ns),
				  d18_first_unopened() && d18_blank(false),
				  alone, d18_first_busy());
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
	return wait;
}

static int first_internet_show(struct seq_file *m, void *unused)
{
	struct home_card cards[2];
	char token[PRIMARY_PAIR_BYTES];
	unsigned long flags;
	bool available, closed;

	(void)unused;
	available = d18_first_candidate() && d18_cards(cards) &&
		    primary_pair_token(token, cards);
	spin_lock_irqsave(&pdn_apn_lock, flags);
	closed = d18_first.closed || d18_first.accepted;
	available = available && !closed && d18_blank(false);
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
	if (available)
		seq_printf(m, "first %s\n", token);
	else
		seq_puts(m, closed ? "closed\n" : "waiting\n");
	return 0;
}

static int first_internet_open(struct inode *i, struct file *f)
{
	return single_open(f, first_internet_show, NULL);
}

static ssize_t first_internet_write(struct file *file, const char __user *src,
				    size_t count, loff_t *offset)
{
	struct home_card cards[2];
	struct primary_open next = { 0 };
	char command[260], *words[3];
	unsigned long flags;
	ssize_t ret = -EAGAIN;

	if (!count || count >= sizeof(command))
		return -EINVAL;
	if (copy_from_user(command, src, count)) {
		ret = -EFAULT;
		goto out;
	}
	command[count] = 0;
	if (count == 7 && !memcmp(command, "release", 7)) {
		spin_lock_irqsave(&pdn_apn_lock, flags);
		if (primary_first_release(&d18_first))
			ret = count;
		spin_unlock_irqrestore(&pdn_apn_lock, flags);
		goto out;
	}
	if (!d18_first_candidate() || !d18_cards(cards))
		goto out;
	if (!primary_words(command, count, words) ||
	    !primary_prepare(&next, cards, words[0], words[1], words[2]) ||
	    next.type != 6) {
		ret = -EINVAL;
		goto out;
	}
	spin_lock_irqsave(&pdn_apn_lock, flags);
	if (primary_first_accept(&d18_first, &next, ktime_get_boottime_ns(),
				 d18_first_candidate() && d18_blank(false)))
		ret = count;
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
out:
	memzero_explicit(command, sizeof(command));
	memzero_explicit(&next, sizeof(next));
	return ret;
}

static const struct file_operations first_internet_fops = {
	.owner = THIS_MODULE, .open = first_internet_open,
	.read = seq_read, .write = first_internet_write,
	.llseek = seq_lseek, .release = single_release,
};

static void d18_close_first(bool start)
{
	struct home_card cards[2] = {};
	unsigned long flags;
	unsigned int deny = PRIMARY_FIRST_PENDING;

	if (READ_ONCE(d18_first.closed))
		return;
	if (!start)
		deny = PRIMARY_FIRST_SWITCH;
	else if (!d18_first_candidate())
		deny = PRIMARY_FIRST_BUSY;
	else if (!d18_cards(cards))
		deny = PRIMARY_FIRST_NO_PAIR;
	spin_lock_irqsave(&pdn_apn_lock, flags);
	if (!deny && !d18_first_candidate())
		deny = PRIMARY_FIRST_CHANGED;
	if (!deny && !d18_blank(false))
		deny = PRIMARY_FIRST_TEMPLATE;
	if (primary_first_close(&d18_first, cards, ktime_get_boottime_ns(),
				!deny, &d18_active)) {
		WRITE_ONCE(d18_named_open, 1);
		d18_named_accept++;
		d18_first_taken = 1;
	} else if (d18_first.reason == PRIMARY_FIRST_INELIGIBLE) {
		d18_first.reason = deny;
	}
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
}
