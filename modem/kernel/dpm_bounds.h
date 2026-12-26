/* SPDX-License-Identifier: GPL-2.0-only */
/* Bounds of one payload record of the DPMAIF receive ring (n100, W11 item 1).
 * A record names a place `at` and a 16-bit length `len` inside a buffer of
 * `total` bytes. Both come from the modem: a record which does not lie wholly
 * inside the buffer is dropped and counted, never copied. The same source
 * builds in the kernel module and in the host test. */
#ifndef A22X_DPM_BOUNDS_H
#define A22X_DPM_BOUNDS_H
static inline bool dpm_pit_inside(u32 at, u32 len, u32 total)
{
	return at < total && len <= total - at;
}
#endif
