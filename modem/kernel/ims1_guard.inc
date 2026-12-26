/* SPDX-License-Identifier: GPL-2.0-only */
/* Aggregate only the results of actual session reads. Reading the
 * diagnostics does not itself sample the session or update its counters. */
enum ims1_outcome {
	IG_NONE, IG_OK, IG_PAIR, IG_LINK, IG_CHANNEL, IG_PHASE, IG_PACKET,
	IG_CALL, IG_PENDING, IG_SWITCH, IG_UNCERTAIN, IG_OPEN, IG_OWNER,
	IG_COUNT, IG_CLOCK, IG_TORN, IG_SIZE
};

static struct ims1_totals {
	u32 last;
	u32 n[IG_SIZE];
} ims1_reads;
static DEFINE_SPINLOCK(ims1_reads_lock);

static int ims1_result(unsigned int why)
{
	spin_lock(&ims1_reads_lock);
	ims1_reads.last = why;
	if (ims1_reads.n[why] != ~0U)
		ims1_reads.n[why]++;
	spin_unlock(&ims1_reads_lock);
	return why == IG_OK ? 0 : -EAGAIN;
}

static int ims1_guard_v1_show(struct seq_file *m, void *unused)
{
	struct ims1_totals t;
	unsigned int fault;

	(void)unused;
	spin_lock(&ims1_session_lock);
	fault = ims1_committed.fault;
	spin_unlock(&ims1_session_lock);
	spin_lock(&ims1_reads_lock);
	t = ims1_reads;
	spin_unlock(&ims1_reads_lock);
	seq_printf(m, "version=1 last=%u fault=%u ok=%u pair=%u link=%u channel=%u "
		   "phase=%u packet=%u call=%u pending=%u switching=%u uncertain=%u "
		   "no_open=%u owner_changed=%u count_mismatch=%u clock=%u torn=%u\n",
		   t.last, fault, t.n[IG_OK], t.n[IG_PAIR], t.n[IG_LINK],
		   t.n[IG_CHANNEL], t.n[IG_PHASE], t.n[IG_PACKET], t.n[IG_CALL],
		   t.n[IG_PENDING], t.n[IG_SWITCH], t.n[IG_UNCERTAIN],
		   t.n[IG_OPEN], t.n[IG_OWNER], t.n[IG_COUNT], t.n[IG_CLOCK], t.n[IG_TORN]);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(ims1_guard_v1);
