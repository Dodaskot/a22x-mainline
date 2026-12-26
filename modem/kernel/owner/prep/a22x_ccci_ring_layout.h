/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCCI_RING_LAYOUT_H
#define A22X_CCCI_RING_LAYOUT_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stddef.h>
#include <stdint.h>
typedef uint32_t u32;
#endif

#define A22X_CCCI_RING_COUNT 16
struct a22x_ccci_ring_size {
	u32 rx;
	u32 tx;
};

/* Builds in ordinary CPU-owned staging RAM, never MMIO/shared modem RAM.
 * Error leaves dst and *used unchanged. Success touches exactly *used bytes;
 * the caller retains the allocation/advertised-size distinction and tail.
 * Caller exclusively owns dst, sizes and used for the duration of the call.
 * sizes/used must not alias dst. No hardware publication or barriers here.
 */
int a22x_ccci_build_rings(void *dst, size_t capacity,
			const struct a22x_ccci_ring_size *sizes,
			size_t count, size_t *used);
#endif
