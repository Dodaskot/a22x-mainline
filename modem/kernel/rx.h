/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCCI_RX_H
#define A22X_CCCI_RX_H
#include "hs1.h"
#define A22X_RX_DIAG_MAX_RING (1024 * 1024U)
#define A22X_RX_DIAG_MAX_PACKET 4096U
struct a22x_rx_result { u32 packet_size, next_read, available, extent; };
/* One complete ring allocation snapshot, including 8-byte guards at both
 * ends. Trusted expected sizes come from D16/D25 layout, never firmware.
 * Snapshot must be immutable CPU memory, with correct device barriers/cache
 * synchronization done by the caller before taking it. Distinct output and
 * result, no aliases. Error changes neither. Does NOT publish next_read. */
int a22x_ring_rx_peek(const void *snapshot, size_t snapshot_size,
 u32 expected_rx, u32 expected_tx, void *out, size_t out_size,
 struct a22x_rx_result *result);
enum a22x_packet_kind {
 A22X_PACKET_OTHER_CHANNEL, A22X_PACKET_OTHER_CONTROL,
 A22X_PACKET_HS1, A22X_PACKET_HS2_CANDIDATE, A22X_PACKET_EXCEPTION,
};
struct a22x_packet_info {
 u32 data0, message, reserved;
 u16 channel, sequence;
 u8 assert_sequence;
 enum a22x_packet_kind kind;
};
/* Classification is not a READY transition. Caller must have sent runtime,
 * be waiting for HS2, and enforce sequence/deadline/exception rules. */
int a22x_classify_packet(const void *packet, size_t size,
 struct a22x_packet_info *info);
#endif
