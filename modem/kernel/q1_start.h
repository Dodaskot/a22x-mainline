/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_Q1_START_H
#define A22X_Q1_START_H
/* Where the board-request ring (queue 1) stands when the modem's start is
 * over, and the next sequence number of the answers. The general service
 * sets them from what it has really read and sent (a running counter per
 * channel, as in the Titan 2 driver's mtk_ccci_send_skb): nv_load() puts
 * them to 0 and nv_rpc() moves them with every answer. Nothing of any
 * recorded start is assumed. */
static u32 a22x_hs2_q1_rx,a22x_hs2_q1_tx,a22x_q1_sequence;
#endif
