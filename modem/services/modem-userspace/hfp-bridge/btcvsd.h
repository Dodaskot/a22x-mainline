/* SPDX-License-Identifier: GPL-2.0-or-later */ #pragma once
#include <stdbool.h>
#include <stdint.h>
/* MTK BTCVSD (ASoC mtk-btcvsd-snd, hw:mt6833mt6359,10): the BT firmware moves eSCO air
 * payloads through shared SRAM. RX units: 30 data bytes + 2-byte validity word; two units
 * form one 60-byte mSBC air packet (H2 sync 01 08/38/C8/F8, 57-byte frame, 1 pad).
 * TX takes whole 60-byte packets. 7.5 ms (120 samples at 16 kHz) per packet. */
enum { BT_RATE=16000, BT_FRAME=120 };
struct btcvsd;
struct btcvsd *btcvsd_open(void);
void btcvsd_close(struct btcvsd *b);
/* Wait up to timeout_ms for RX; on success returns the number of 120-sample frames
 * decoded into pcm (each frame either decoded or concealed with zeros), 0 on timeout,
 * <0 on error. max_frames >= 3. */
int btcvsd_read(struct btcvsd *b, int16_t *pcm, unsigned max_frames, int timeout_ms);
/* Encode and queue exactly one 120-sample frame. */
int btcvsd_write(struct btcvsd *b, const int16_t *pcm);
void btcvsd_stats(const struct btcvsd *b, unsigned long *ok, unsigned long *lost, unsigned long *tx);
void btcvsd_stats2(const struct btcvsd *b, unsigned long *flagged, unsigned long *dropped);
