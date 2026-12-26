/* SPDX-License-Identifier: GPL-2.0-only */
/* q1_tick is the only writer. Track completed local SEC publications only.
 * No cursor modification, ring reads or protocol decisions. */
struct d17_head_cut {
	unsigned long long run_ns, source;
	unsigned int control, head, cursor, continuous;
};

static struct {
	struct d17_head_cut cut;
	unsigned int busy, count, bound, broken;
} d17_head_writer;
static DEFINE_SEQLOCK(d17_head_lock);
static struct d17_head_cut d17_head_public;

static void d17_head_store(const struct d17_head_cut *cut)
{
	write_seqlock(&d17_head_lock);
	d17_head_public = *cut;
	write_sequnlock(&d17_head_lock);
}

/* Once per q1_prepare, before q1_init. A repeated prepare in this same
 * module cannot vouch for a new empty SEC stream, even after u32 wrap. */
static void d17_head_reset(void)
{
	struct d17_head_cut empty = { 0 };
	unsigned long long source = ktime_get_boottime_ns();

	d17_head_store(&empty);
	if (d17_head_writer.cut.source || d17_head_writer.broken ||
	    !source || source == ~0ULL || sec_seq || READ_ONCE(q1_ap_first_ns)) {
		d17_head_writer.broken = 1;
		return;
	}
	d17_head_writer.cut.source = source;
}

/* Do not hold a lock across the queue worker. Reject partial cuts. */
static void d17_head_begin(void)
{
	struct d17_head_cut empty = { 0 };

	d17_head_store(&empty);
	if (!d17_head_writer.cut.source || d17_head_writer.busy ||
	    d17_head_writer.cut.head != sec_seq)
		d17_head_writer.broken = 1;
	d17_head_writer.busy = 1;
	d17_head_writer.count = 0;
}

/* After the existing publication lock has been released. */
static void d17_head_step(unsigned int index)
{
	struct d17_head_cut *c = &d17_head_writer.cut;

	if (!d17_head_writer.busy || d17_head_writer.count >= SEC_N ||
	    !index || index == ~0U || index != sec_seq || index != c->head + 1U) {
		d17_head_writer.broken = 1;
		return;
	}
	d17_head_writer.count++;
	c->head = index;
}

static int d17_head_domain(const struct d17_pair *v, const struct d17_head_cut *c)
{
	return v->valid && !v->lost && !v->slot[0].gaps && !v->slot[1].gaps &&
	       v->slot[0].v.events != ~0ULL && v->slot[1].v.events != ~0ULL &&
	       c->run_ns && c->run_ns != ~0ULL && c->run_ns == v->run_ns &&
	       c->run_ns == READ_ONCE(q1_ap_first_ns) && c->control && c->control != ~0U &&
	       c->control == READ_ONCE(q1_live.cap.owner_epoch) &&
	       c->control == READ_ONCE(d17_guard.epoch) &&
	       READ_ONCE(q1_live.cap.phase) == Q1_CAP_DONE &&
	       READ_ONCE(q1_live.cap.ipc1_phase) == Q1_CAP_DONE &&
	       READ_ONCE(q1_live.cap.rx_seen[0]) && READ_ONCE(q1_live.cap.rx_seen[1]) &&
	       READ_ONCE(d17_guard.phase) == Q1_CAP_DONE &&
	       READ_ONCE(d17_guard.ipc1) == Q1_CAP_DONE && !READ_ONCE(d17_guard.pending) &&
	       !READ_ONCE(q1_live.blocked) && c->cursor == v->cursor &&
	       c->cursor < Q1_RX && !(c->cursor & 7U) &&
	       c->cursor == READ_ONCE(q1_live.rx) && c->cursor == READ_ONCE(q1_scan_at) &&
	       READ_ONCE(sim_pin_live.has_cursor) && c->cursor == READ_ONCE(sim_pin_live.cursor);
}

static void d17_head_end(int ret)
{
	struct d17_head_cut *c = &d17_head_writer.cut;
	unsigned long long run = READ_ONCE(q1_ap_first_ns);
	unsigned int control = q1_live.cap.owner_epoch;

	/* "No card" in slot 1 is a new primary owner. This says nothing about
	 * the completeness of the local index, which goes on without a gap.
	 * Bind again to the new owner. A cut of the old one cannot match. */
	if (c->control && c->control != control && control > c->control) {
		c->control = 0;
		d17_head_writer.bound = 0;
	}
	if (!d17_head_writer.busy || ret || q1_live.blocked || c->head != sec_seq ||
	    !c->source || run == ~0ULL || control == ~0U ||
	    (c->run_ns && c->run_ns != run) || (c->control && c->control != control) ||
	    (d17_live.run_ns && d17_live.run_ns != run) ||
	    d17_live.slot[0].v.events == ~0ULL || d17_live.slot[1].v.events == ~0ULL ||
	    q1_live.cap.phase == Q1_CAP_RESTARTED || q1_live.cap.ipc1_phase == Q1_CAP_RESTARTED ||
	    d17_guard.phase == Q1_CAP_RESTARTED || d17_guard.ipc1 == Q1_CAP_RESTARTED)
		d17_head_writer.broken = 1;
	d17_head_writer.busy = 0;
	c->run_ns = run;
	c->control = control;
	c->cursor = d17_live.cursor;
	c->continuous = 0;
	/* A lost frame voids what is known of the cards, not this local index.
	 * No cut is given out until they are known again: d17_head_domain(). */
	if (d17_head_writer.bound && !d17_live.lost &&
	    ((!d17_live.valid && !d17_guard.pending) || d17_guard.epoch != control ||
	     d17_live.run_ns != run ||
	     q1_live.cap.phase != Q1_CAP_DONE || q1_live.cap.ipc1_phase != Q1_CAP_DONE ||
	     !q1_live.cap.rx_seen[0] || !q1_live.cap.rx_seen[1] ||
	     d17_guard.phase != Q1_CAP_DONE || d17_guard.ipc1 != Q1_CAP_DONE ||
	     !sim_pin_live.has_cursor || ((q1_live.rx | q1_scan_at | c->cursor) & 7U) ||
	     q1_live.rx >= Q1_RX || q1_scan_at >= Q1_RX || c->cursor >= Q1_RX))
		d17_head_writer.broken = 1;
	if (d17_head_writer.broken) {
		struct d17_head_cut rejected = { .source = c->source };
		d17_head_store(&rejected);
		return;
	}
	if (!d17_head_domain(&d17_live, c))
		return;
	d17_head_writer.bound = 1;
	c->continuous = 1;
	d17_head_store(c);
}
