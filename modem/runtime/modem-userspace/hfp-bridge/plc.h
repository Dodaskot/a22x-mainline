/* SPDX-License-Identifier: GPL-2.0-or-later */ #pragma once
#include <stdint.h>
/* Packet-loss concealment for 16 kHz mSBC frames of 120 samples: pitch-period waveform
 * continuation with overlap-add at loss entry/exit and progressive attenuation. */
enum { PLC_FRAME=120, PLC_HIST=480, PLC_OLA=16, PLC_MINP=40, PLC_MAXP=320 };
struct plc {
    int16_t hist[PLC_HIST];
    int16_t tail[PLC_OLA];      /* synthetic continuation used to cross-fade into the next good frame */
    unsigned lost, period, pos;
};
void plc_init(struct plc *p);
void plc_good(struct plc *p, int16_t *frame);  /* may modify the first PLC_OLA samples after a loss */
void plc_bad(struct plc *p, int16_t *frame);   /* writes a concealment frame */
