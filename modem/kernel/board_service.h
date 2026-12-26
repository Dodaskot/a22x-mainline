/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_BOARD_SERVICE_H
#define A22X_BOARD_SERVICE_H
#include "gpio_service.h"
#define A22X_EINT_NAMES 4U
#define A22X_EINT_TYPES 7U
/* Metadata only. SIM2 exists but all attributes are absent; vendor replies
 * ERR_SIM_HOT_PLUG_QUERY_STRING (-11), not cached QUERY_TYPE (-12). */
static const char * const a22x_eint_names[A22X_EINT_NAMES] = {
 "MD1_SIM1_HOT_PLUG_EINT", "MD1_SIM2_HOT_PLUG_EINT",
 "MD1_SIM3_HOT_PLUG_EINT", "MD1_SIM4_HOT_PLUG_EINT"
};
/* Number, debounce (ms), polarity, sensitivity, socket type, dedicated,
 * source pin of the SIM1 hot-plug interrupt. Filled at load time from the
 * device tree node /md1_sim1_hot_plug_eint (guard_eint_metadata). */
extern u32 a22x_sim1_values[A22X_EINT_TYPES];
int a22x_board_query_valid(const struct a22x_rpc_query *query);
int a22x_board_rpc_reply(const void *request, size_t size, unsigned int ordinal,
 void *reply, size_t capacity, struct a22x_rpc_query *query);
#endif
