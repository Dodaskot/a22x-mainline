/* SPDX-License-Identifier: GPL-2.0-or-later */ #include "plc.h"
#include <string.h>

void plc_init(struct plc *p) { memset(p,0,sizeof *p); }

static void push(struct plc *p, const int16_t *f) {
    memmove(p->hist,p->hist+PLC_FRAME,(PLC_HIST-PLC_FRAME)*sizeof *p->hist);
    memcpy(p->hist+PLC_HIST-PLC_FRAME,f,PLC_FRAME*sizeof *f);
}
static int16_t sat(int32_t v) { return v>32767?32767:v<-32768?-32768:(int16_t)v; }

/* Pitch period of the history end by normalized autocorrelation over the last 2 frames. */
static unsigned pitch(const struct plc *p) {
    const int16_t *x=p->hist+PLC_HIST-2*PLC_FRAME;
    const unsigned n=2*PLC_FRAME;
    int64_t best=-1; unsigned bp=PLC_FRAME;
    for (unsigned t=PLC_MINP;t<=PLC_MAXP && t<PLC_HIST-n;++t) {
        int64_t c=0,e=1;
        for (unsigned i=0;i<n;++i) { int32_t y=x[(int)i-(int)t]; c+=(int64_t)x[i]*y; e+=(int64_t)y*y; }
        if (c<=0) continue;
        /* compare c^2/e without overflow: scale down */
        int64_t s=(c>>16)*(c>>16)/((e>>16)+1);
        if (s>best) { best=s; bp=t; }
    }
    return bp;
}
/* Next continuation sample: repeat the last pitch period of the history. */
static int16_t next(struct plc *p) {
    int16_t v=p->hist[PLC_HIST-p->period+(p->pos%p->period)];
    p->pos++;
    return v;
}
void plc_bad(struct plc *p, int16_t *frame) {
    if (!p->lost) { p->period=pitch(p); p->pos=0; }
    p->lost++;
    /* gain: 1.0 for the first lost frame, then -3 dB per frame, silence after 8 frames */
    int32_t g0=p->lost>8?0:(int32_t)(32768>>((p->lost-1)/2)), g1=p->lost>=8?0:(int32_t)(32768>>(p->lost/2));
    int16_t syn[PLC_FRAME];
    for (unsigned i=0;i<PLC_FRAME;++i) {
        int32_t g=g0+(g1-g0)*(int32_t)i/PLC_FRAME;
        syn[i]=sat(((int32_t)next(p)*g)>>15);
    }
    for (unsigned i=0;i<PLC_OLA;++i) p->tail[i]=sat(((int32_t)next(p)*g1)>>15);
    p->pos-=PLC_OLA;
    memcpy(frame,syn,sizeof syn);
}
void plc_good(struct plc *p, int16_t *frame) {
    if (p->lost) {
        for (unsigned i=0;i<PLC_OLA;++i) {
            int32_t w=(int32_t)((i+1)*32768/(PLC_OLA+1));
            frame[i]=sat(((int32_t)frame[i]*w+(int32_t)p->tail[i]*(32768-w))>>15);
        }
        p->lost=0;
    }
    push(p,frame);
}
