/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_RPC_SEND_H
#define A22X_RPC_SEND_H
#include "rpc_tx.h"
#include "gpio_service.h"
enum a22x_rpc_area { A22X_RPC_CCIF, A22X_RPC_RING };
struct a22x_rpc_io {
 void *ctx;
 u32 (*read)(void *, enum a22x_rpc_area, u32);
 void (*write)(void *, enum a22x_rpc_area, u32, u32);
 void (*copy_from)(void *, u32, void *, size_t);
 void (*copy_to)(void *, u32, const void *, size_t);
 void (*order)(void *);
 int (*fault)(void *);
};
struct a22x_rpc_send_result { u32 staged,verified,acked,rx_written,tx_written,triggered,coalesced; };
/* First known queue1 request only: validated RX extent80, initial TX empty.
 * No other channels ACKed; frame/plan CPU staging verified beforehand. */
int a22x_send_first_gpio_rpc(const struct a22x_rpc_io *io,
 const void *frame, const struct a22x_tx_plan *plan,
 struct a22x_rpc_send_result *result);
/* Three bounded exchanges; previous TX must already be consumed.
 * Step0 RX0->80/TX0->56; step1 RX80->152/TX56->112; step2 RX152->224/TX112->168. */
int a22x_send_gpio_rpc_step(const struct a22x_rpc_io *io,
 const void *frame, const struct a22x_tx_plan *plan, unsigned int step,
 struct a22x_rpc_send_result *result);
/* Bounded no-wrap batch; caller supplies its owned RX read pointer and
 * decoded query. Prior TX must be consumed before the next publication. */
int a22x_send_board_rpc_batch(const struct a22x_rpc_io *io,
 const void *frame, const struct a22x_tx_plan *plan, unsigned int ordinal,
 u32 old_rx, const struct a22x_rpc_query *query,
 struct a22x_rpc_send_result *result);
#endif
