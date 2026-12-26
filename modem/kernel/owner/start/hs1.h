/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCCI_HS1_H
#define A22X_CCCI_HS1_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stddef.h>
#include <stdint.h>
typedef uint32_t u32;
typedef uint16_t u16;
typedef uint8_t u8;
#endif

#define A22X_HS1_SIZE 240
#define A22X_FEATURE_COUNT 64
struct a22x_hs1 {
	u32 data0;
	u16 sequence;
	u8 assert_sequence;
	u8 support[A22X_FEATURE_COUNT];
	u8 version[A22X_FEATURE_COUNT];
};

/* CPU snapshot only; caller owns immutable packet and distinct output.
 * Rejects old16-byte HS1, HS2, malformed header/patterns/support codes.
 * Error leaves output unchanged. Success is structural validity only:
 * feature negotiation, AP services, HS2 and READY remain separate.
 */
int a22x_ccci_parse_hs1(const void *packet, size_t size, struct a22x_hs1 *out);
#endif
