/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_RUNTIME_H
#define A22X_RUNTIME_H
#include "hs1.h"
#include "a22x_ccci_mpu.h"
#include "lk_layout.h"
#define A22X_RUNTIME_AP_SIZE 2048
#define A22X_RUNTIME_REPLY_SIZE 172
#define A22X_RUNTIME_SRAM_OFFSET 240
#define A22X_RUNTIME_PAYLOAD_MAX 64
/* Capability data are owned by the caller, not claims manufactured from
 * the modem query. Payload must already use wire little endian format.
 * No live profile is implied by this codec. */
struct a22x_runtime_cap {
 u8 support, version;
 u16 size;
 u8 payload[A22X_RUNTIME_PAYLOAD_MAX];
};
struct a22x_runtime_layout {
 struct a22x_ccci_nc_mpu nc;
 u32 ap_runtime_md_address;
 u32 cached_md_address, cached_size;
};
/* Pure CPU staging only. Buffers/inputs/used must be distinct, exclusively
 * owned by caller. Error leaves output and used unchanged. Success zeroes
 * all2048 AP runtime bytes (never the following MD half). */
int a22x_runtime_build(const struct a22x_hs1 *md,
 const struct a22x_runtime_cap caps[64], void *out, size_t capacity, size_t *used);
/* v2.1 SRAM packet only; caller places it at SRAM+240, preserving first240
 * bytes and debug trailer at500. Requires negotiated MULTI_MD_MPU. */
int a22x_runtime_reply(const struct a22x_runtime_layout *layout,
 void *out, size_t capacity);
#endif
