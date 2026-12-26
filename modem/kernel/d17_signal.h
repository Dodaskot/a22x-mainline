/* SPDX-License-Identifier: GPL-2.0-only */
/* Optional RX-only IPC1 signal observer. Published inside the immutable D17 cut.
 * No raw magnitude, payload, network identifier or channel-193 fallback. */
#ifndef A22X_D17_SIGNAL_H
#define A22X_D17_SIGNAL_H
#define D17_SIGNAL_AGE_NS 15000000000ULL
enum d17_metric { D17_NO_METRIC, D17_GSM_ASU, D17_LTE_RSRP };

struct d17_signal {
	unsigned long long floor, boot_ns, events;
	unsigned int quality;
};

/* A domain may be absent. All reported domains must have fresh, compatible
 * registration after this card, in a known family, without a gap. */
static unsigned int d17_metric_for(const struct sim2_tracker *s,
				   const struct d17_signal *rx)
{
	unsigned int i, metric = D17_NO_METRIC, state = 0;

	if (!s->seen || s->status != SIM2_READY || !s->epoch || s->epoch > s->boundary ||
	    s->boundary > s->card_event || s->card_event <= rx->floor ||
	    s->card_event >= s->events || s->events == ~0ULL ||
	    s->reg_event[0] == s->reg_event[1] ||
	    (s->events != s->reg_event[0] && s->events != s->reg_event[1]))
		return D17_NO_METRIC;
	for (i = 0; i < 2; i++) {
		unsigned int act, kind, reg;

		if (!s->reg_event[i] && !s->reg[i] && !s->act[i])
			continue;
		act = s->act[i] - 1U;
		reg = s->reg[i] - 1U;
		if (s->reg_event[i] <= s->card_event || s->reg_event[i] > s->events ||
		    (reg != 2 && reg != 6) || (act != 33 && (act < 1 || act > 3)))
			return D17_NO_METRIC;
		kind = act == 33 ? D17_LTE_RSRP : D17_GSM_ASU;
		if (metric && (kind != metric || reg != state))
			return D17_NO_METRIC;
		state = reg;
		metric = kind;
	}
	return metric;
}

/* DZC3 DISP_RSSI_INFO. Reject the JSON marker before any binary interpretation.
 * For GSM the dBm magnitude (including 99) is distinct from the two 99 markers.
 * The additional magnitude limits and 0xff exclusions are conservative. */
static int d17_percent(unsigned int metric, const unsigned char *v)
{
	unsigned int m = v[0], asu;

	if (m == '{')
		return -1;
	if (metric == D17_GSM_ASU) {
		if (!m || m >= 127 || v[1] == 99 || v[1] == 255 ||
		    v[2] == 99 || v[2] == 255)
			return -1;
		asu = m > 112 ? 0 : m < 52 ? 31 : (113 - m) / 2;
		return asu * 100 / 31;
	}
	if (metric == D17_LTE_RSRP) {
		m = v[4];
		if (m < 44 || m > 140)
			return -1;
		return m >= 120 ? 0 : m <= 80 ? 100 : (120 - m) * 100 / 40;
	}
	return -1;
}

/* Called after d17_channel_packet has validated the envelope. Read three
 * scalars at most, from the same private cut. No extra hardware reads. */
static void d17_signal_step(struct d17_signal *rx, const struct sim2_tracker *s,
			    unsigned long long gaps, const unsigned char *p, unsigned int n,
			    const unsigned char *ring, unsigned int pos)
{
	unsigned char v[5] = { 0 };
	unsigned int kind;
	int quality;

	if (!s->seen || gaps || s->events != rx->events)
		rx->boot_ns = 0;
	if (p[22] == 3 && ((p[20] == 1 && p[21] == 7) ||
	    (p[20] == 5 && p[21] == 1 && s->card_event != s->events))) {
		/* A mode or reinitialization edge requires a new READY and a later domain report. */
		rx->floor = s->events;
		rx->boot_ns = 0;
	}
	if (p[20] != 7 || p[21] != 6)
		return;
	rx->boot_ns = 0;
	if (gaps || n != 70 || p[19] != 255 || p[22] != 3)
		return;
	kind = d17_metric_for(s, rx);
	if (!kind)
		return;
	sim_pin_copy(v, ring, Q1_RX, pos + 23, kind == D17_GSM_ASU ? 3 : 1);
	if (kind == D17_LTE_RSRP)
		sim_pin_copy(v + 4, ring, Q1_RX, pos + 27, 1);
	quality = d17_percent(kind, v);
	if (quality < 0)
		return;
	rx->quality = quality;
	rx->events = s->events;
	rx->boot_ns = ktime_get_boottime_ns();
}
#endif
