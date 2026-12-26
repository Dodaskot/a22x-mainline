/* SPDX-License-Identifier: GPL-2.0-or-later */ #include "btcvsd.h"
#include "plc.h"
#include <alsa/asoundlib.h>
#include <dlfcn.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

/* libsbc ABI (sbc.h, libsbc.so.1); headers are not part of the target sysroot. */
struct sbc { unsigned long flags; uint8_t frequency, blocks, subbands, mode, allocation, bitpool, endian;
             void *priv, *priv_alloc_base; };
typedef int (*sbc_init_fn)(struct sbc *, unsigned long);
typedef ssize_t (*sbc_decode_fn)(struct sbc *, const void *, size_t, void *, size_t, size_t *);
typedef ssize_t (*sbc_encode_fn)(struct sbc *, const void *, size_t, void *, size_t, ssize_t *);
typedef void (*sbc_finish_fn)(struct sbc *);

enum { UNIT=32, DATA=30, PKT=60, MSBC=57, RX_PERIOD=96, TX_PERIOD=90 };
static const uint8_t h2[4]={0x08,0x38,0xc8,0xf8};

struct btcvsd {
    snd_pcm_t *rx, *tx;
    void *lib;
    struct sbc dec, enc;
    sbc_init_fn init; sbc_decode_fn decode; sbc_encode_fn encode; sbc_finish_fn finish;
    bool dec_ok, enc_ok;
    uint8_t txbuf[3*PKT];
    unsigned txn, seq;
    unsigned long ok, lost, sent, flagged, dropped;
    struct plc plc;
};

static int band_wb(void) {
    snd_ctl_t *c; snd_ctl_elem_value_t *v; int r=-1;
    if (snd_ctl_open(&c,"hw:mt6833mt6359",0)<0) return -1;
    snd_ctl_elem_value_alloca(&v);
    snd_ctl_elem_value_set_interface(v,SND_CTL_ELEM_IFACE_MIXER);
    snd_ctl_elem_value_set_name(v,"BTCVSD Band");
    snd_ctl_elem_value_set_enumerated(v,0,1);
    if (snd_ctl_elem_write(c,v)>=0 && snd_ctl_elem_read(c,v)>=0 &&
        snd_ctl_elem_value_get_enumerated(v,0)==1) r=0;
    snd_ctl_elem_value_set_name(v,"BTCVSD Loopback Switch");
    snd_ctl_elem_value_set_boolean(v,0,0);
    if (r==0 && (snd_ctl_elem_write(c,v)<0 || snd_ctl_elem_read(c,v)<0 ||
                 snd_ctl_elem_value_get_boolean(v,0))) r=-1;
    snd_ctl_close(c);
    return r;
}
static int setup(snd_pcm_t **s, snd_pcm_stream_t dir, snd_pcm_uframes_t period, snd_pcm_uframes_t buffer) {
    snd_pcm_hw_params_t *hw; snd_pcm_sw_params_t *sw;
    snd_pcm_hw_params_alloca(&hw); snd_pcm_sw_params_alloca(&sw);
    if (snd_pcm_open(s,"hw:mt6833mt6359,10",dir,SND_PCM_NONBLOCK)<0) return -1;
    snd_pcm_uframes_t p=period, b=buffer;
    if (snd_pcm_hw_params_any(*s,hw)<0 ||
        snd_pcm_hw_params_set_access(*s,hw,SND_PCM_ACCESS_RW_INTERLEAVED)<0 ||
        snd_pcm_hw_params_set_format(*s,hw,SND_PCM_FORMAT_S16_LE)<0 ||
        snd_pcm_hw_params_set_channels(*s,hw,1)<0 ||
        snd_pcm_hw_params_set_rate(*s,hw,BT_RATE,0)<0 ||
        snd_pcm_hw_params_set_period_size(*s,hw,p,0)<0 ||
        snd_pcm_hw_params_set_buffer_size(*s,hw,b)<0 ||
        snd_pcm_hw_params(*s,hw)<0) return -1;
    if (dir==SND_PCM_STREAM_PLAYBACK &&
        (snd_pcm_sw_params_current(*s,sw)<0 ||
         snd_pcm_sw_params_set_start_threshold(*s,sw,2*TX_PERIOD)<0 ||
         snd_pcm_sw_params(*s,sw)<0)) return -1;
    return snd_pcm_prepare(*s);
}
void btcvsd_close(struct btcvsd *b) {
    if (!b) return;
    if (b->tx) { snd_pcm_drop(b->tx); snd_pcm_close(b->tx); }
    if (b->rx) { snd_pcm_drop(b->rx); snd_pcm_close(b->rx); }
    if (b->dec_ok) b->finish(&b->dec);
    if (b->enc_ok) b->finish(&b->enc);
    if (b->lib) dlclose(b->lib);
    free(b);
}
struct btcvsd *btcvsd_open(void) {
    struct btcvsd *b=calloc(1,sizeof *b);
    if (!b) return NULL;
    b->lib=dlopen("libsbc.so.1",RTLD_NOW|RTLD_LOCAL);
    if (!b->lib) goto fail;
    b->init=(sbc_init_fn)dlsym(b->lib,"sbc_init_msbc");
    b->decode=(sbc_decode_fn)dlsym(b->lib,"sbc_decode");
    b->encode=(sbc_encode_fn)dlsym(b->lib,"sbc_encode");
    b->finish=(sbc_finish_fn)dlsym(b->lib,"sbc_finish");
    if (!b->init || !b->decode || !b->encode || !b->finish) goto fail;
    if (b->init(&b->dec,0)) goto fail;
    b->dec_ok=true;
    if (b->init(&b->enc,0)) goto fail;
    b->enc_ok=true;
    b->dec.endian=b->enc.endian=0; /* SBC_LE */
    if (band_wb()<0 ||
        setup(&b->rx,SND_PCM_STREAM_CAPTURE,RX_PERIOD,RX_PERIOD*8)<0 ||
        setup(&b->tx,SND_PCM_STREAM_PLAYBACK,TX_PERIOD,TX_PERIOD*6)<0 ||
        snd_pcm_start(b->rx)<0) goto fail;
    /* Prime two IRQ periods of encoded silence so the first TX IRQ finds data. */
    int16_t zero[BT_FRAME]={0};
    for (unsigned i=0;i<6;++i) if (btcvsd_write(b,zero)<0) goto fail;
    return b;
fail:
    btcvsd_close(b);
    return NULL;
}
int btcvsd_read(struct btcvsd *b, int16_t *pcm, unsigned max_frames, int timeout_ms) {
    uint8_t raw[RX_PERIOD*2];
    if (max_frames<3) return -1;
    snd_pcm_sframes_t n=snd_pcm_readi(b->rx,raw,RX_PERIOD);
    if (n==-EAGAIN) {
        int w=snd_pcm_wait(b->rx,timeout_ms);
        if (w==0) return 0;
        if (w<0) return -1;
        n=snd_pcm_readi(b->rx,raw,RX_PERIOD);
        if (n==-EAGAIN) return 0;
    }
    if (n==-EPIPE) { if (snd_pcm_prepare(b->rx)<0 || snd_pcm_start(b->rx)<0) return -1; return 0; }
    if (n!=RX_PERIOD) return n<0 ? -1 : 0;
    int frames=0;
    for (unsigned i=0;i<RX_PERIOD*2/(2*UNIT);++i) {
        const uint8_t *u0=raw+2*i*UNIT, *u1=u0+UNIT;
        uint8_t pkt[PKT];
        memcpy(pkt,u0,DATA); memcpy(pkt+DATA,u1,DATA);
        size_t w=0;
        /* The firmware validity word misses some intact packets; an H2-framed mSBC frame that
         * decodes is used. Real losses are concealed by a fading repeat of the last frame. */
        bool framed=pkt[0]==0x01 && (pkt[1]==0x08 || pkt[1]==0x38 || pkt[1]==0xc8 || pkt[1]==0xf8) &&
                    pkt[2]==0xad;
        int16_t *dst=pcm+frames*BT_FRAME;
        if (framed && b->decode(&b->dec,pkt+2,MSBC,dst,BT_FRAME*2,&w)>0 && w==BT_FRAME*2) {
            b->ok++;
            if (u0[DATA]!=1 || u1[DATA]!=1) b->flagged++;
            plc_good(&b->plc,dst);
        } else {
            b->lost++;
            plc_bad(&b->plc,dst);
        }
        frames++;
    }
    return frames;
}
int btcvsd_write(struct btcvsd *b, const int16_t *pcm) {
    uint8_t *pkt=b->txbuf+b->txn*PKT;
    ssize_t w=0;
    pkt[0]=0x01; pkt[1]=h2[b->seq++&3];
    if (b->encode(&b->enc,pcm,BT_FRAME*2,pkt+2,MSBC,&w)!=BT_FRAME*2 || w!=MSBC) return -1;
    pkt[PKT-1]=0;
    if (++b->txn<3) return 0;
    b->txn=0;
    snd_pcm_sframes_t n=snd_pcm_writei(b->tx,b->txbuf,TX_PERIOD);
    if (n==-EPIPE) {
        if (snd_pcm_prepare(b->tx)<0) return -1;
        n=snd_pcm_writei(b->tx,b->txbuf,TX_PERIOD);
    }
    if (n==-EAGAIN) { b->dropped+=3; return 0; } /* full: drop one period rather than block */
    if (n!=TX_PERIOD) return -1;
    b->sent+=3;
    return 0;
}
void btcvsd_stats(const struct btcvsd *b, unsigned long *ok, unsigned long *lost, unsigned long *tx) {
    *ok=b->ok; *lost=b->lost; *tx=b->sent;
}
void btcvsd_stats2(const struct btcvsd *b, unsigned long *flagged, unsigned long *dropped) {
    *flagged=b->flagged; *dropped=b->dropped;
}
