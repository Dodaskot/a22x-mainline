/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_TRANSFER_WAIT_H
#define A22X_TRANSFER_WAIT_H

/* Each DDS acknowledgement has a five second deadline. Keep servicing
 * the existing 20 ms timer through both, but never poll a stuck TX ring
 * indefinitely. All state belongs to the single Q1 worker. */
#define A22X_DDS_WINDOW_NS 11000000000ULL

struct dds_window {
	u64 since;
	u32 want;
};

static inline bool dds_timed_work(struct dds_window *w, u32 want, u64 now)
{
	if (w->want != want) {
		w->since = now;
		w->want = want;
	}
	return (want == 1 || want == 2) && now >= w->since &&
	       now - w->since < A22X_DDS_WINDOW_NS;
}

#endif
