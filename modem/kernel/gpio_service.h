/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_GPIO_SERVICE_H
#define A22X_GPIO_SERVICE_H
#include "hs1.h"
#define A22X_RPC_BATCH_LIMIT 32U
#define A22X_RPC_QUERY_MAX 100U
struct a22x_rpc_query {
 u32 map_index, value, request_size, rx_extent, operation, attribute, reply0;
};
/* CPU-only. Caller validates ALL recorded GPIO metadata against live DT.
 * Ordered RPC channel during HS2 wait: first unasserted seq0, then asserted
 * seq0,1,...; AP replies seq0,1,2,... . Unknown operation/name fails closed.
 * Separate input/output/query buffers. All outputs unchanged on error. */
int a22x_gpio_number_reply(const void *request, size_t size, unsigned int ordinal,
 void *reply, size_t capacity, struct a22x_rpc_query *query);
#endif
