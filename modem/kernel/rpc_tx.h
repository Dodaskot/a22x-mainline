/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_RPC_TX_H
#define A22X_RPC_TX_H
#include "hs1.h"
#define A22X_GPIO_RPC_REPLY_SIZE 40
#define A22X_TX_MAX_PACKET 4096U
struct a22x_tx_plan {
 u32 frame_size, next_write, tx_data_offset, write_offset, first_size, second_size;
};
/* Exact first observed query only; trusted MD-view GPIO must be171 from
 * fresh board DT/provider validation. CPU staging, buffers distinct.
 * Error preserves output. No GPIO operation or live response publication. */
int a22x_gpio_rpc_reply(const void *request, size_t request_size, u32 md_gpio,
 void *out, size_t out_size);
/* Step0: captured RF171; step1: captured SIM1_77; step2: SIM2_78. Exact packets only.
 * Step also determines per-channel AP TX sequence. No GPIO I/O. */
int a22x_gpio_rpc_reply_step(const void *request, size_t request_size, u32 md_gpio,
 unsigned int step, void *out, size_t out_size);
/* Immutable full allocation snapshot, trusted configured RX/TX lengths.
 * Output frame and plan are distinct from snapshot/packet. Error atomic.
 * Caller publishes frame pieces, barrier, write pointer, then doorbell.
 * This codec performs NO live writes. Padding explicitly zeroed. */
int a22x_ring_tx_stage(const void *snapshot, size_t snapshot_size, u32 rx, u32 tx,
 const void *packet, size_t packet_size, void *frame, size_t frame_capacity,
 struct a22x_tx_plan *plan);
#endif
