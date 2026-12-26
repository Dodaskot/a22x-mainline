/* SPDX-License-Identifier: GPL-2.0-only */
/* Optional fixed, single-use operation from the existing controller.
 * Only metadata crosses this file. No read API and no arbitrary command.
 * The file lifetime bounds admission. Release cancels an unclaimed request.
 * No pending slot survives a dispatch opportunity, even when TX is busy. */
#include "d17_lookup.h"
static DEFINE_SPINLOCK(d17_selection_lock);
static struct file *d17_selection_owner;
static struct d17_selection d17_next;
static u64 d17_last_issued, d17_held_issued;
static bool d17_selection_spent, d17_selection_pending;

static int d17_lookup_open(struct inode *inode, struct file *file)
{
	int ret;

	if (!(file->f_mode & FMODE_WRITE) || (file->f_mode & FMODE_READ))
		return -EACCES;
	ret = nonseekable_open(inode, file);
	if (ret)
		return ret;
	spin_lock(&d17_selection_lock);
	if (d17_selection_owner)
		ret = -EBUSY;
	else {
		d17_selection_owner = file;
		d17_held_issued = 0;
		d17_selection_spent = false;
	}
	spin_unlock(&d17_selection_lock);
	return ret;
}

static int d17_lookup_release(struct inode *inode, struct file *file)
{
	(void)inode;
	spin_lock(&d17_selection_lock);
	if (d17_selection_owner == file) {
		d17_selection_owner = NULL;
		d17_held_issued = 0;
		d17_selection_spent = true;
		WRITE_ONCE(d17_selection_pending, false);
		d17_next = (struct d17_selection){ 0 };
	}
	spin_unlock(&d17_selection_lock);
	return 0;
}

static ssize_t d17_lookup_write(struct file *file, const char __user *p,
				size_t n, loff_t *off)
{
	unsigned char bytes[D17_LOOKUP_SIZE];
	struct d17_selection req;
	int ret = 0;

	spin_lock(&d17_selection_lock);
	if (file != d17_selection_owner || d17_selection_spent)
		ret = -EALREADY;
	else
		d17_selection_spent = true;
	spin_unlock(&d17_selection_lock);
	if (ret)
		return ret;
	if (!off || *off || n != sizeof(bytes))
		return -EINVAL;
	if (copy_from_user(bytes, p, sizeof(bytes)))
		return -EFAULT;
	if (!d17_lookup_decode(bytes, sizeof(bytes), &req))
		return -EINVAL;
	if (d17_running() || READ_ONCE(call_want) || READ_ONCE(d17_waiting))
		return -EBUSY;
	spin_lock(&d17_selection_lock);
	if (file != d17_selection_owner || d17_selection_pending ||
	    req.issued <= d17_last_issued || !d17_lookup_fresh(&req, ktime_get_boottime_ns())) {
		ret = -ESTALE;
	} else {
		d17_last_issued = d17_held_issued = req.issued;
		d17_next = req;
		WRITE_ONCE(d17_selection_pending, true);
	}
	spin_unlock(&d17_selection_lock);
	if (ret)
		return ret;
	*off += sizeof(bytes);
	md_wake_thread();
	return sizeof(bytes);
}

static const struct file_operations d17_lookup_fops = {
	.owner = THIS_MODULE, .open = d17_lookup_open, .write = d17_lookup_write,
	.release = d17_lookup_release,
};

static bool d17_lookup_peer(void)
{
	return READ_ONCE(d17_waiting) != NULL;
}

static bool d17_lookup_pending(void)
{
	return READ_ONCE(d17_selection_pending);
}

/* This runs on the existing serialized writer at the end of its work.
 * Nothing is written to call_want. All regular consumers keep priority. */
static void d17_lookup_tick(bool busy)
{
	const struct d17_head_cut *cut = &d17_head_writer.cut;
	struct d17_selection req;
	struct q1_ap_step step = { .main = 10, .sub = 2, .type = 2 };
	unsigned int i;
	bool commit;

	if (!d17_lookup_pending())
		return;
	spin_lock(&d17_selection_lock);
	if (!d17_selection_pending) {
		spin_unlock(&d17_selection_lock);
		return;
	}
	req = d17_next;
	WRITE_ONCE(d17_selection_pending, false);
	d17_next = (struct d17_selection){ 0 };
	spin_unlock(&d17_selection_lock);

	if (busy || d17_running() || READ_ONCE(aud_on) || READ_ONCE(aud_routed) ||
	    READ_ONCE(call_want) || READ_ONCE(d17_waiting) || READ_ONCE(md_screen) >= 0 ||
	    READ_ONCE(pdn_apn_pending) || READ_ONCE(pdn_apn_reopen) ||
	    sms_waits() ||
	    q1_ap_next < ARRAY_SIZE(q1_ap_steps) || d17_head_writer.busy ||
	    d17_head_writer.broken || !d17_head_writer.bound || cut->head != sec_seq ||
	    !d17_head_domain(&d17_live, cut) ||
	    !d17_lookup_match(&req, &d17_live, cut, d17_home, ktime_get_boottime_ns()))
		return;
	spin_lock(&sms_box_lock);
	for (i = 0; i < SMS_BOX; ++i)
		if (sms_box[i].state)
			break;
	spin_unlock(&sms_box_lock);
	if (i != SMS_BOX || (req.lane && (!q1_ipc1_available() ||
	    (q1_ipc1_master_next & 255U) == 255U)) ||
	    q1_read(NULL, A22X_RPC_RING, 12) != q1_live.rx)
		return;
	step.ipc1 = (u8)req.lane;
	/* Linearization point against close and a later open. No lock is
	 * held across publication. The existing receipt must still match. */
	spin_lock(&d17_selection_lock);
	commit = d17_selection_owner && d17_held_issued == req.issued &&
		 d17_selection_spent && !d17_selection_pending &&
		 d17_lookup_fresh(&req, ktime_get_boottime_ns());
	spin_unlock(&d17_selection_lock);
	if (!commit || d17_running() || READ_ONCE(call_want) || READ_ONCE(d17_waiting))
		return;
	(void)q1_ap_publish(&step, ktime_get_ns());
}
