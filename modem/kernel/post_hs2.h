/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_POST_HS2_H
#define A22X_POST_HS2_H
#include "q1_start.h"
#ifndef A22X_HS2_ACK_RESULT_DEFINED
#define A22X_HS2_ACK_RESULT_DEFINED
struct a22x_hs2_ack_result { u32 attempted, acked, rx_written, verified; };
#endif
#endif
