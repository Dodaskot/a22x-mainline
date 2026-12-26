/* SPDX-License-Identifier: GPL-2.0-only */ /* Latest validated 0805/3 indications, one slot per CS/PS domain on ipc0. */
#ifndef A22X_REG_VOPS_OBSERVER_H
#define A22X_REG_VOPS_OBSERVER_H

struct reg_vops {
	int registration;
	int support;
};

#define REG_VOPS_UNKNOWN { -1, -1 }

/* h is the prefix already acquired by q1_scan (up to 48 bytes). */
static inline void reg_vops_note(struct reg_vops domains[2], const u8 *h, u32 n)
{
	unsigned int domain;
	struct reg_vops sample = REG_VOPS_UNKNOWN;

	/* All 200 verified DZC3 indications are single SIPC frames of 35 bytes
	 * in a CCCI packet of 51 bytes. Other layouts have no proven offsets. */
	if (n != 51 || q1_u32(h + 8) || q1_u32(h + 12) != 51 || q1_u32(h + 20) ||
	    h[24] != 35 || h[25] || (h[32] != 2 && h[32] != 3)) {
		domains[0] = sample;
		domains[1] = sample;
		return;
	}
	domain = h[32] - 2;
	sample.registration = h[33];
	if (h[31] == 33 && (sample.registration == 2 || sample.registration == 6)) {
		/* DZC3 RIL preserves 1 and 2, and normalizes all other values to 0. */
		unsigned int raw = h[44];
		sample.support = raw == 1 || raw == 2 ? raw : 0;
	}
	domains[domain] = sample;
}

static inline int reg_vops_indication(const u8 *h, u32 n)
{
	return n >= 23 && (q1_u32(h + 16) & 0xffff) == 193 &&
	       h[28] == 8 && h[29] == 5 && h[30] == 3;
}
#endif
