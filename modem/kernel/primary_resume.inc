/* SPDX-License-Identifier: GPL-2.0-only */
#include "primary_resume.h"

/* Kept under pdn_apn_lock. The counters never include modem payloads. */
static struct primary_resume d18_resume;
static u32 resume_seen, resume_verified, resume_accepted, resume_used, resume_dropped;
static u32 resume_last_ms;

static void d18_resume_clear(void)
{
	unsigned long flags;

	memset(d18_named_cards, 0, sizeof(d18_named_cards));
	spin_lock_irqsave(&pdn_apn_lock, flags);
	if (d18_resume.phase) {
		resume_dropped++;
		primary_resume_reset(&d18_resume);
	}
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
}

/* No changes to the status handler. Its transition to phase zero is
 * necessary but not sufficient. The committed frame must match below. */
static void pdn_primary_status(u32 value, u32 cursor)
{
	struct home_card prior[2];
	unsigned long flags;
	u32 restarts = pdn_reopen;
	bool candidate = (value & 65535) == 0x301 && pdn_phase == 5 &&
		!pdn_lane && pdn_cid == 1 && pdn_open_seen &&
		!d18_step && !d18_fail && !smp_load_acquire(&d18_want) &&
		primary_pair_valid(d18_named_cards);

	if (candidate)
		memcpy(prior, d18_named_cards, sizeof(prior));
	pdn_status(value);
	if (!candidate || pdn_phase || pdn_reopen != restarts + 1U)
		return;
	spin_lock_irqsave(&pdn_apn_lock, flags);
	if (d18_blank(false) &&
	    primary_resume_start(&d18_resume, prior, cursor, pdn_reopen,
				 d18_switches, ktime_get_boottime_ns()))
		resume_seen++;
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
}

static void d18_resume_commit(u32 cursor, const u8 *p, u32 n, u32 word)
{
	struct dds_event event;
	unsigned long flags;

	if (READ_ONCE(d18_resume.phase) != RESUME_SEEN)
		return;
	event = dds_rx(p, n, word);
	spin_lock_irqsave(&pdn_apn_lock, flags);
	if (primary_resume_commit(&d18_resume, cursor,
				  !event.lane && event.kind == DDS_STATUS && event.value == 3))
		resume_verified++;
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
}

/* All inputs are read again by the serialized owner before consumption.
 * Call under pdn_apn_lock. */
static bool d18_resume_idle(void)
{
	return !READ_ONCE(pdn_phase) && !READ_ONCE(pdn_lane) &&
	       READ_ONCE(pdn_cid) == 1 && !READ_ONCE(d18_step) &&
	       !READ_ONCE(d18_fail) && !smp_load_acquire(&d18_want) &&
	       !READ_ONCE(d18_named_open) && !READ_ONCE(call_want) &&
	       q1_ipc1_available() && d18_blank(false);
}

static bool d18_resume_ready(const struct home_card cards[2])
{
	return d18_resume.phase == RESUME_VERIFIED && d18_resume_idle() &&
	       primary_resume_current(&d18_resume, cards, READ_ONCE(pdn_reopen),
				      READ_ONCE(d18_switches), ktime_get_boottime_ns());
}

/* Do not leave a staged name in memory if packet registration is lost
 * before the next definition. The owner already runs on the PDN tick. */
static void d18_resume_expire(void)
{
	unsigned long flags;
	u64 now;

	if (!READ_ONCE(d18_resume.phase))
		return;
	spin_lock_irqsave(&pdn_apn_lock, flags);
	now = ktime_get_boottime_ns();
	if (d18_resume.phase && (now < d18_resume.seen ||
	    now - d18_resume.seen >= PRIMARY_RESUME_MAX_NS ||
	    (d18_resume.waiting && (now < d18_resume.waiting ||
	     now - d18_resume.waiting >= PRIMARY_RESUME_WAIT_NS)) ||
	    smp_load_acquire(&d18_want) || READ_ONCE(pdn_lane) ||
	    READ_ONCE(call_want) || !d18_blank(false))) {
		resume_dropped++;
		primary_resume_reset(&d18_resume);
	}
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
}

static int resume_internet_show(struct seq_file *m, void *unused)
{
	struct home_card cards[2];
	char token[PRIMARY_PAIR_BYTES];
	unsigned long flags;
	u32 id = 0, switches = 0;

	(void)unused;
	if (d18_cards(cards) && primary_pair_token(token, cards)) {
		spin_lock_irqsave(&pdn_apn_lock, flags);
		if (d18_resume_ready(cards)) {
			id = d18_resume.generation;
			switches = d18_resume.switches;
		}
		spin_unlock_irqrestore(&pdn_apn_lock, flags);
	}
	if (id)
		seq_printf(m, "resume %s@%u/%u\n", token, id, switches);
	else
		seq_puts(m, "waiting\n");
	return 0;
}

static int resume_internet_open(struct inode *i, struct file *f)
{
	(void)i;
	return single_open(f, resume_internet_show, NULL);
}

static ssize_t resume_internet_write(struct file *file, const char __user *src,
				     size_t count, loff_t *offset)
{
	struct home_card cards[2];
	struct primary_open next = { 0 };
	char command[280], *words[3], *suffix, *pair, expected[24];
	unsigned long flags;
	ssize_t ret = -EAGAIN;
	(void)file;
	(void)offset;

	if (!count || count >= sizeof(command))
		return -EINVAL;
	if (copy_from_user(command, src, count)) {
		ret = -EFAULT;
		goto out;
	}
	command[count] = 0;
	if (!d18_cards(cards))
		goto out;
	if (!primary_words(command, count, words)) {
		ret = -EINVAL;
		goto out;
	}
	suffix = words[2];
	pair = strsep(&suffix, "@");
	if (!suffix || !primary_prepare(&next, cards, words[0], words[1], pair) ||
	    next.type != 6) {
		ret = -EINVAL;
		goto out;
	}
	spin_lock_irqsave(&pdn_apn_lock, flags);
	if (d18_resume_ready(cards)) {
		snprintf(expected, sizeof(expected), "%u/%u",
			 d18_resume.generation, d18_resume.switches);
		if (!strcmp(suffix, expected) &&
		    primary_resume_offer(&d18_resume, &next, READ_ONCE(pdn_reopen),
					 READ_ONCE(d18_switches), ktime_get_boottime_ns())) {
			resume_accepted++;
			ret = count;
		}
	}
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
out:
	memzero_explicit(command, sizeof(command));
	memzero_explicit(&next, sizeof(next));
	return ret;
}

static const struct file_operations resume_internet_fops = {
	.owner = THIS_MODULE, .open = resume_internet_open,
	.read = seq_read, .write = resume_internet_write,
	.llseek = seq_lseek, .release = single_release,
};

static bool d18_resume_wait(void)
{
	struct home_card cards[2] = {};
	unsigned long flags;
	enum primary_resume_result result;
	u64 now, seen;
	bool valid;

	if (!READ_ONCE(d18_resume.phase))
		return false;
	valid = d18_cards(cards);
	spin_lock_irqsave(&pdn_apn_lock, flags);
	now = ktime_get_boottime_ns();
	seen = d18_resume.seen;
	result = primary_resume_take(&d18_resume, &d18_active, cards, pdn_reopen,
				     d18_switches, now, valid && d18_resume_idle());
	if (result == RESUME_USED) {
		WRITE_ONCE(d18_named_open, 1);
		d18_named_accept++;
		resume_used++;
		resume_last_ms = div_u64(now - seen, 1000000);
	} else if (result == RESUME_DROPPED) {
		resume_dropped++;
	}
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
	return result == RESUME_WAIT;
}

static int resume_status_show(struct seq_file *m, void *unused)
{
	u32 seen, verified, accepted, used, dropped, last_ms, phase;
	unsigned long flags;

	(void)unused;
	spin_lock_irqsave(&pdn_apn_lock, flags);
	seen = resume_seen;
	verified = resume_verified;
	accepted = resume_accepted;
	used = resume_used;
	dropped = resume_dropped;
	last_ms = resume_last_ms;
	phase = d18_resume.phase;
	spin_unlock_irqrestore(&pdn_apn_lock, flags);
	seq_printf(m, "version=1 phase=%u seen=%u verified=%u staged=%u used=%u dropped=%u last_ms=%u\n",
		   phase, seen, verified, accepted, used, dropped, last_ms);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(resume_status);
