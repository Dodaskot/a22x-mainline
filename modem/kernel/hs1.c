// SPDX-License-Identifier: GPL-2.0-only
#include "hs1.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#else
#include <errno.h>
#endif

static u32 load_le32(const u8 *p)
{
	return (u32)p[0] | ((u32)p[1] << 8) | ((u32)p[2] << 16) | ((u32)p[3] << 24);
}

int a22x_ccci_parse_hs1(const void *packet, size_t size, struct a22x_hs1 *out)
{
	const u8 *p = packet;
	struct a22x_hs1 parsed = { 0 };
	u32 channel_sequence;
	unsigned int i;

	if (!packet || !out)
		return -EINVAL;
	if (size != A22X_HS1_SIZE)
		return -EMSGSIZE;
	channel_sequence = load_le32(p + 8);
	/* data[1] is a message ID, NOT a received byte count. */
	if (load_le32(p + 4) != 0 || (channel_sequence & 0xffff) != 0 ||
	    load_le32(p + 12) != 0x5555ffff ||
	    load_le32(p + 16) != 0x49434343 ||
	    load_le32(p + 84) != 0x49434343)
		return -EPROTO;
	parsed.data0 = load_le32(p);
	parsed.sequence = (channel_sequence >> 16) & 0x7fff;
	parsed.assert_sequence = channel_sequence >> 31;
	for (i = 0; i < A22X_FEATURE_COUNT; i++) {
		parsed.support[i] = p[20 + i] & 0xf;
		parsed.version[i] = p[20 + i] >> 4;
		if (parsed.support[i] > 4)
			return -EPROTO;
	}
	/* Reserved bytes are opaque, not required to be zero by the vendor. */
	*out = parsed;
	return 0;
}
