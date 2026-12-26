/* SPDX-License-Identifier: GPL-2.0-only */
/* D6 on IPC1. A local ModemManager SendPin action names the exact modem
 * run, tray epoch and card indication. Only the normal Q1 owner can submit.
 * No payload in call_raw, file state, logs, status words or retry queues. */
#include <linux/completion.h>

struct d17_job {
	struct completion done;
	u64 run, epoch, event, until;
	u8 data[19];
	bool puk;	/* the unblocking code and a new PIN */
	int result;
};
static DEFINE_MUTEX(d17_writer);
static DEFINE_SPINLOCK(d17_queue_lock);
static struct d17_job *d17_waiting;
static u64 d17_used_run, d17_used_event;

static bool d17_same_pin_request(const struct d17_job *job, const struct d17_pair *v)
{
	const struct sim2_tracker *s = &v->slot[1].v;

	return v->valid && !v->lost && job->run && v->run_ns == job->run &&
	       job->epoch && job->epoch != ~0ULL && job->epoch == s->epoch &&
	       job->event && job->event != ~0ULL && s->card_event == job->event &&
	       job->event >= s->boundary && job->event <= s->events &&
	       s->status == (job->puk ? SIM2_PUK : SIM2_PIN) && s->seen;
}

/* Invoked only by the modem thread. No other Q1 sender can intervene.
 * A pending RX, a new tray event, a timeout or a busy TX drops this
 * request. Even an ambiguous publication is final for this event. */
static void d17_local_tick(void)
{
	struct d17_job *job;
	struct d17_pair view;
	struct q1_ap_step step = { .main = 5, .sub = 1, .type = 3, .ipc1 = 1 };
	u32 sent;
	u64 now;

	if (!READ_ONCE(d17_waiting))
		return;
	spin_lock(&d17_queue_lock);
	job = d17_waiting;
	WRITE_ONCE(d17_waiting, NULL);
	spin_unlock(&d17_queue_lock);
	if (!job)
		return;
	job->result = -ESTALE;
	if (d17_view(&view, 1) || !d17_same_pin_request(job, &view) ||
	    !q1_ipc1_available() || READ_ONCE(call_want) ||
	    sim_pin_live.slot[1].card_status != 3 || sim_pin_live.slot[1].facility != (job->puk ? 2 : 1) ||
	    !sim_pin_live.slot[1].has_card_status || !sim_pin_live.has_cursor ||
	    sim_pin_live.cursor != view.cursor || q1_live.rx != view.cursor ||
	    q1_read(NULL, A22X_RPC_RING, 12) != view.cursor)
		goto finish;
	sent = q1_ipc1_sent;
	step.data = job->data;
	step.data_len = sizeof(job->data);
	now = ktime_get_ns();
	if (now < job->run || ktime_get_boottime_ns() >= job->until)
		goto finish;
	job->result = -EIO;
	if (q1_ap_publish(&step, now) && q1_ipc1_sent == sent + 1U &&
	    q1_ipc1_available())
		job->result = 0;
	memzero_explicit(q1_ap_frame, sizeof(q1_ap_frame));
	memzero_explicit(q1_ap_check, sizeof(q1_ap_check));
finish:
	memzero_explicit(job->data, sizeof(job->data));
	complete(&job->done);
}

/* Version 1 is a single write of three little-endian u64 witness fields
 * followed by 4..8 ASCII digits, the PIN. With 12..16 digits the first eight
 * are the PUK and the others the new PIN, taken only while the card asks for
 * its PUK. The stock RIL sends one frame for both, IpcTxSetPinStatus.
 * The current open file may be used once.
 * An unclaimed job expires even when the owner stops servicing requests. */
static ssize_t d17_local_write(struct file *file, const char __user *p, size_t n, loff_t *off)
{
	struct d17_job job = {};
	struct d17_pair v;
	u8 msg[40] = {};
	bool cancelled;
	ssize_t ret = -EINVAL;
	unsigned int i;

	(void)file;
	if (*off != 0 || n < 28 || (n > 32 && n < 36) || n > sizeof(msg))
		return -EINVAL;
	if (!mutex_trylock(&d17_writer))
		return -EBUSY;
	if (copy_from_user(msg, p, n)) {
		ret = -EFAULT;
		goto out;
	}
	for (i = 24; i < n; i++)
		if (msg[i] < '0' || msg[i] > '9')
			goto out;
	job.run = get_unaligned_le64(msg);
	job.epoch = get_unaligned_le64(msg + 8);
	job.event = get_unaligned_le64(msg + 16);
	job.puk = n > 32;
	ret = -ESTALE;
	if (d17_view(&v, 1) || !d17_same_pin_request(&job, &v) ||
	    !q1_ipc1_available() || READ_ONCE(call_want) ||
	    (d17_used_run == job.run && d17_used_event >= job.event))
		goto out;
	/* The new PIN goes first, then the PUK: see sl_body. */
	job.data[0] = 3;
	job.data[1] = job.puk ? n - 32 : n - 24;
	memcpy(job.data + 3, msg + (job.puk ? 32 : 24), job.data[1]);
	if (job.puk) {
		job.data[2] = 8;
		memcpy(job.data + 11, msg + 24, 8);
	}
	memzero_explicit(msg, sizeof(msg));
	init_completion(&job.done);
	job.until = ktime_get_boottime_ns() + 500000000ULL;
	d17_used_run = job.run;
	d17_used_event = job.event;
	spin_lock(&d17_queue_lock);
	WRITE_ONCE(d17_waiting, &job);
	spin_unlock(&d17_queue_lock);
	md_wake_thread();
	if (!wait_for_completion_timeout(&job.done, msecs_to_jiffies(550))) {
		spin_lock(&d17_queue_lock);
		cancelled = d17_waiting == &job;
		if (cancelled)
			WRITE_ONCE(d17_waiting, NULL);
		spin_unlock(&d17_queue_lock);
		if (cancelled) {
			ret = -ETIMEDOUT;
			goto out;
		}
		/* Already claimed. The owner performs one synchronous operation
		 * with no sleeps. Keep the stack alive through complete(). */
		wait_for_completion(&job.done);
	}
	ret = job.result;
	if (!ret) {
		*off += n;
		ret = n;
	}
out:
	memzero_explicit(msg, sizeof(msg));
	memzero_explicit(job.data, sizeof(job.data));
	mutex_unlock(&d17_writer);
	return ret;
}
static const struct file_operations d17_local_fops = {
	.owner = THIS_MODULE, .write = d17_local_write,
};
