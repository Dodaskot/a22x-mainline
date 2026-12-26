/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_IMS_MEDIA_OBSERVER_H
#define A22X_IMS_MEDIA_OBSERVER_H

/* Passive observation on the serialized Q1 writer and committed RX sink.
 * The ordinary reader and all its matching rules remain authoritative.
 * No frame, sequence number or parameter is exported. A sequence equality
 * across ports does not establish ownership. */
struct ims_media_observer {
	unsigned char seen, port, seq, reused, seen_rx;
};

struct ims_media_observation {
	unsigned int outbound, equal, reused, repeated, positive;
};

/* The observation outlives a userspace restart. No state transition, ring
 * mutation, address, payload value or sequence is exposed by this path. */
enum ims_media_event {
	IMS_EV_NONE,
	IMS_EV_FIRST,
	IMS_EV_OTHER_SESSION,
	IMS_EV_OTHER_RTCP,
	IMS_EV_BEARER,
};

static inline enum ims_media_event
ims_media_event_rx(const unsigned char *p, unsigned int n, unsigned int port)
{
	if (!p || (port != 193 && port != 195) || n < 24 || n > 4096 ||
	    p[8] != port || p[9] || (p[16] | (unsigned int)p[17] << 8) != n - 16 ||
	    p[20] != 0x16 || p[22] != 3)
		return IMS_EV_NONE;
	if (p[21] == 0x0b)
		return IMS_EV_BEARER;
	if (p[21] != 5)
		return IMS_EV_NONE;
	if (n != 25 || p[23] != 6)
		return IMS_EV_OTHER_RTCP;
	return p[24] == (port == 193 ? 0 : 8) ? IMS_EV_FIRST : IMS_EV_OTHER_SESSION;
}

static inline int ims_media_tx(struct ims_media_observer *m,
				unsigned int port, unsigned char seq,
				unsigned int main, unsigned int sub,
				unsigned int type)
{
	if (port > 1)
		return 0;
	if (main == 0x16 && sub == 3 && type == 3) {
		m->seen = 1;
		m->port = port;
		m->seq = seq;
		m->reused = 0;
		m->seen_rx = 0;
		return 1;
	}
	if (m->seen && m->port == port && m->seq == seq)
		m->reused = 1;
	return 0;
}

static inline int ims_media_rx(struct ims_media_observer *m,
				const unsigned char *p, unsigned int n,
				unsigned int channel,
				struct ims_media_observation *out)
{
	if (!p || (channel != 193 && channel != 195) || n < 28 || n > 4096 ||
	    p[8] != channel || p[9] || (p[16] | (unsigned int)p[17] << 8) != n - 16 ||
	    p[20] != 0x80 || p[21] != 1 || p[22] != 2 ||
	    p[23] != 0x16 || p[24] != 3 || p[25] != 3)
		return 0;
	out->outbound = m->seen ? m->port + 1U : 0U;
	out->equal = m->seen && p[19] == m->seq;
	out->reused = m->reused;
	out->repeated = m->seen_rx;
	out->positive = !p[26] && p[27] == 0x80;
	m->seen_rx = 1;
	return 1;
}

#endif
