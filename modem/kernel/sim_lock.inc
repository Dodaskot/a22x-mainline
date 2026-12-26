/* SPDX-License-Identifier: GPL-2.0-only */
/* a22x_sms/sim_lock_v1: the PIN of either card. One write is one frame at the
 * most: it is sent once, or refused before anything was sent. Whoever wrote it
 * then reads here what the modem has said. Nothing is repeated in here. */
#include "sim_lock.h"
static int d17_running(void);
#define SL_WINDOW_NS 500000000ULL
struct sl_job {
	struct completion done;
	struct sl_request ask;
	u8 body[SL_BODY];
	u64 until;
	int rc;
};
static struct sl_slot sl_slots[2] = {
	{ .enabled = SL_UNKNOWN, .pin = SL_UNKNOWN, .puk = SL_UNKNOWN },
	{ .enabled = SL_UNKNOWN, .pin = SL_UNKNOWN, .puk = SL_UNKNOWN },
};
static DEFINE_SPINLOCK(sl_lock);
static DEFINE_MUTEX(sl_writer);
static struct sl_job *sl_waiting;
static const u8 sl_zero[SL_BODY];
/* Where the code lies in the ring until the modem has read it. */
static u32 sl_left_at;
static u32 sl_left_n;

static bool sl_pending(void)
{
	return READ_ONCE(sl_waiting) != NULL;
}

static u32 sl_after(u32 from, u32 to)
{
	return to >= from ? to - from : Q1_TX - from + to;
}

static void sl_blank(void)
{
	u32 first = min_t(u32, sl_left_n, Q1_TX - sl_left_at);

	q1_ring(&q1_io, 1, 32 + Q1_RX, Q1_TX, sl_left_at, (u8 *)sl_zero, sl_left_n);
	memzero_explicit(q1_snapshot + 32 + Q1_RX + sl_left_at, first);
	memzero_explicit(q1_snapshot + 32 + Q1_RX, sl_left_n - first);
	sl_left_n = 0;
}

/* The ring is ours again as far as the modem has read. */
static void sl_wipe(void)
{
	u32 rd, read;

	if (!sl_left_n)
		return;
	rd = q1_read(NULL, A22X_RPC_RING, 20);
	if (rd >= Q1_TX)
		return;
	read = sl_after(sl_left_at, rd);
	if (read >= sl_left_n && read <= sl_after(sl_left_at, q1_live.tx))
		sl_blank();
}

/* From the one scan of everything the modem sends. */
static void sl_note(u32 at, u32 n, const u8 *h, bool second)
{
	u8 d[8 + 3 * 24];
	u32 len;

	if (n < 23 || (h[28] != 5 && h[28] != 0x80 && !(h[28] == 1 && h[29] == 1)))
		return;
	len = min_t(u32, n - 16, sizeof(d));
	q1_rx_copy(at + 24, d, len);
	/* A list of more than three applications is cut, and never read past its end. */
	if (d[4] == 5 && d[5] == 0x0f && len < n - 16 && (d[0] | (u32)d[1] << 8) == n - 16) {
		d[0] = (u8)len;
		d[1] = 0;
	}
	spin_lock(&sl_lock);
	sl_receive(&sl_slots[second], d, len);
	spin_unlock(&sl_lock);
}

static void sl_tick(u64 now, bool busy)
{
	struct q1_ap_step step = { .main = 5 };
	enum sl_verdict verdict;
	struct sl_job *job;
	struct sl_slot *s;
	u64 boot;
	u32 tx;
	u8 id;

	sl_wipe();
	if (!sl_pending())
		return;
	boot = ktime_get_boottime_ns();
	spin_lock(&sl_lock);
	job = sl_waiting;
	if (!job) {
		spin_unlock(&sl_lock);
		return;
	}
	s = &sl_slots[job->ask.slot];
	verdict = sl_admit(s, &job->ask, boot);
	/* Something of the modem is still unread: it could be about this very card. */
	if (verdict == SL_MAY && (busy || sl_left_n || READ_ONCE(call_want) || d17_running() ||
	    q1_scan_at != q1_read(NULL, A22X_RPC_RING, 12) || q1_live.cap.phase != Q1_CAP_DONE ||
	    q1_read(NULL, A22X_RPC_RING, 20) != q1_live.tx ||
	    READ_ONCE(q1_live.blocked) || (job->ask.slot && !q1_ipc1_available()) ||
	    q1_ap_next < ARRAY_SIZE(q1_ap_steps)))
		verdict = SL_WAIT;
	if (verdict == SL_WAIT && boot < job->until) {
		spin_unlock(&sl_lock);
		return;
	}
	WRITE_ONCE(sl_waiting, NULL);
	job->rc = verdict == SL_GONE ? -ESTALE : verdict == SL_UNFIT ? -EPERM : -EBUSY;
	if (verdict != SL_MAY) {
		spin_unlock(&sl_lock);
		goto out;
	}
	step.data_len = sl_body(&job->ask, job->body, &step.sub, &step.type);
	step.data = job->body;
	step.ipc1 = job->ask.slot;
	id = (u8)(step.ipc1 ? q1_ipc1_master_next : q1_live.cap.master_next);
	tx = q1_live.tx;
	sl_begin(s, job->ask.op, id, boot);
	spin_unlock(&sl_lock);
	if (sl_writes(job->ask.op)) {
		sl_left_at = (tx + 8 + 16 + 7) % Q1_TX;
		sl_left_n = step.data_len;
	}
	if (q1_ap_publish(&step, now) && q1_live.tx != tx) {
		job->rc = 0;
	} else {
		/* With the cursor where it was the modem cannot have seen the frame. */
		bool unseen = q1_read(NULL, A22X_RPC_RING, 24) == tx;

		job->rc = unseen ? -EAGAIN : -EIO;
		spin_lock(&sl_lock);
		sl_uncertain(s);
		if (unseen)
			s->phase = SL_IDLE;
		spin_unlock(&sl_lock);
		if (unseen && sl_left_n)
			sl_blank();
	}
	if (sl_writes(job->ask.op)) {
		memzero_explicit(q1_ap_frame, sizeof(q1_ap_frame));
		memzero_explicit(q1_ap_check, sizeof(q1_ap_check));
	}
out:
	memzero_explicit(&job->ask, sizeof(job->ask));
	memzero_explicit(job->body, sizeof(job->body));
	complete(&job->done);
}

static ssize_t sim_lock_write(struct file *file, const char __user *p, size_t n, loff_t *off)
{
	struct sl_job job = {};
	u8 raw[SL_REQUEST];
	bool withdrawn = false;
	ssize_t ret = -EINVAL;

	(void)file;
	if (*off || n != sizeof(raw))
		return -EINVAL;
	if (!mutex_trylock(&sl_writer))
		return -EBUSY;
	if (copy_from_user(raw, p, n))
		ret = -EFAULT;
	else if (sl_decode(raw, n, &job.ask))
		ret = 0;
	memzero_explicit(raw, sizeof(raw));
	if (ret)
		goto out;
	init_completion(&job.done);
	job.until = ktime_get_boottime_ns() + SL_WINDOW_NS;
	spin_lock(&sl_lock);
	WRITE_ONCE(sl_waiting, &job);
	spin_unlock(&sl_lock);
	md_wake_thread();
	if (!wait_for_completion_timeout(&job.done, msecs_to_jiffies(700))) {
		spin_lock(&sl_lock);
		withdrawn = sl_waiting == &job;
		if (withdrawn)
			WRITE_ONCE(sl_waiting, NULL);
		spin_unlock(&sl_lock);
		/* Already taken: it ends without a sleep. */
		if (!withdrawn)
			wait_for_completion(&job.done);
	}
	ret = withdrawn ? -ETIMEDOUT : job.rc;
	if (!ret) {
		*off += n;
		ret = n;
	}
out:
	memzero_explicit(&job, sizeof(job));
	mutex_unlock(&sl_writer);
	return ret;
}

static int sim_lock_show(struct seq_file *m, void *unused)
{
	struct sl_slot v[2];
	u64 now = ktime_get_boottime_ns();
	unsigned int i;

	(void)unused;
	spin_lock(&sl_lock);
	memcpy(v, sl_slots, sizeof(v));
	spin_unlock(&sl_lock);
	for (i = 0; i < 2; i++) {
		if (v[i].phase == SL_SENT && now - v[i].sent >= SL_REPLY_NS)
			v[i].phase = SL_LOST;
		seq_printf(m, "version=%u slot=%u card=%u state=%u enabled=%d pin=%d puk=%d serial=%u op=%u phase=%u code=%u\n",
			   SL_VERSION, i, v[i].card, v[i].state, v[i].enabled, v[i].pin, v[i].puk,
			   v[i].serial, v[i].op, v[i].phase, v[i].code);
	}
	return 0;
}
static int sim_lock_open(struct inode *inode, struct file *f)
{
	return single_open(f, sim_lock_show, NULL);
}
static const struct file_operations sim_lock_fops = {
	.owner = THIS_MODULE, .open = sim_lock_open, .read = seq_read, .llseek = seq_lseek,
	.release = single_release, .write = sim_lock_write,
};
