// SPDX-License-Identifier: GPL-2.0-only
/* MT6297 CCIF ring initial image; all bounds checked before any destination write. */
#include "a22x_ccci_ring_layout.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/module.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif

static void store_le32(unsigned char *p, u32 value)
{
	p[0] = value;
	p[1] = value >> 8;
	p[2] = value >> 16;
	p[3] = value >> 24;
}

int a22x_ccci_build_rings(void *dst, size_t capacity,
			const struct a22x_ccci_ring_size *sizes,
			size_t count, size_t *used)
{
	size_t lengths[A22X_CCCI_RING_COUNT], total = 0, offset = 0;
	size_t i, remaining;
	unsigned char *p = dst;

	if (!dst || !sizes || !used || count != A22X_CCCI_RING_COUNT)
		return -EINVAL;
	/* CCIF addresses and lengths are u32 on this modem. */
	if (capacity > (u32)~0U)
		return -EOVERFLOW;
	for (i = 0; i < count; i++) {
		if ((sizes[i].rx | sizes[i].tx) & 7)
			return -EINVAL;
		remaining = capacity - total;
		if (remaining < 40)
			return -ENOSPC;
		remaining -= 40;
		if (sizes[i].rx > remaining)
			return -ENOSPC;
		remaining -= sizes[i].rx;
		if (sizes[i].tx > remaining)
			return -ENOSPC;
		lengths[i] = 40 + (size_t)sizes[i].rx + sizes[i].tx;
		total += lengths[i];
	}

	/* Match ccci_create_ringbuf: 8-byte magic, six u32 controls,
	 * RX/TX payload, 8-byte footer. Empty queues still occupy 40 bytes.
	 */
	memset(dst, 0, total);
	for (i = 0; i < count; i++) {
		store_le32(p + offset, 0xee0000ee);
		store_le32(p + offset + 4, 0xee0000ee);
		store_le32(p + offset + 16, sizes[i].rx);
		store_le32(p + offset + 28, sizes[i].tx);
		store_le32(p + offset + lengths[i] - 8, 0xff0000ff);
		store_le32(p + offset + lengths[i] - 4, 0xff0000ff);
		offset += lengths[i];
	}
	*used = total;
	return 0;
}

#ifdef __KERNEL__
#endif
