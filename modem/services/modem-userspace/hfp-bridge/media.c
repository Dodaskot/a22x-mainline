/* SPDX-License-Identifier: GPL-2.0-or-later */ /* A22x SCO voice adapter. The graph thread only moves floats between explicit
 * mono HFP ports and two bounded single-producer/single-consumer queues.
 * The main thread does sample-rate conversion and nonblocking PCM transfers.
 * There is no digital sidetone or path from speaker back to microphone. */
#include "media.h"
#include "pcm.h"
#include "btcvsd.h"
#include <pthread.h>
#include <stdio.h>
#include <syslog.h>
#include <samplerate.h>
#include <math.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdatomic.h>

enum { CAP=16384, BLOCK=960, WIDE=BLOCK*4 };
_Static_assert(ATOMIC_INT_LOCK_FREE==2 && ATOMIC_BOOL_LOCK_FREE==2,"RT requires lock-free atomics");
struct fifo {
    atomic_uint w, r;
    float samples[CAP];
};
struct media {
    struct fifo mic, far, tx;
    atomic_uint graph_rate, quantum, cycles;
    atomic_bool failed, opened, listen;
    /* Each mute edge advances the generation. Odd means talk enabled. */
    atomic_uint gate, rt_gate;
    unsigned accepted_gate;
    bool started;
    unsigned short_reads;
    unsigned long tx_frames, rx_frames;
    unsigned tx_silent, rx_silent;
    struct pcm *hw;
    SRC_STATE *up, *down;
    /* MTK: SCO audio never crosses HCI; the PipeWire legs only hold the eSCO link open.
     * The BTCVSD thread takes the graph thread's role for the mic/far queues. */
    struct btcvsd *bt;
    pthread_t thread;
    bool thread_live;
    atomic_bool stop;
    atomic_uint bt_frames;
    unsigned long reprimes;
    atomic_bool warm;
    atomic_uint good_run;
    /* Main thread only. */
    bool ring;
    unsigned ring_at;
    float ring_level;
};
enum { WARM_STREAK=12 };

static unsigned amount(struct fifo *q) {
    unsigned w=atomic_load_explicit(&q->w,memory_order_acquire);
    unsigned r=atomic_load_explicit(&q->r,memory_order_acquire);
    return w-r;
}
static bool push(struct fifo *q, const float *from, unsigned n) {
    unsigned w=atomic_load_explicit(&q->w,memory_order_relaxed);
    unsigned r=atomic_load_explicit(&q->r,memory_order_acquire);
    if (n>CAP || w-r>CAP-n) return false;
    for (unsigned i=0;i<n;++i)
        q->samples[(w+i)&(CAP-1)]=from ? from[i] : 0.f;
    atomic_store_explicit(&q->w,w+n,memory_order_release);
    return true;
}
static unsigned pull(struct fifo *q,float *into,unsigned n) {
    unsigned w=atomic_load_explicit(&q->w,memory_order_acquire);
    unsigned r=atomic_load_explicit(&q->r,memory_order_relaxed);
    if (n>w-r) n=w-r;
    for (unsigned i=0;i<n;++i)
        into[i]=q->samples[(r+i)&(CAP-1)];
    atomic_store_explicit(&q->r,r+n,memory_order_release);
    return n;
}
struct media *media_new(void) {
    int err;
    struct media *m=calloc(1,sizeof *m);
    if (!m) return NULL;
    m->up=src_new(SRC_SINC_FASTEST,1,&err);
    m->down=src_new(SRC_SINC_FASTEST,1,&err);
    if (!m->up || !m->down) {
        media_free(m);
        return NULL;
    }
    atomic_store(&m->graph_rate,BT_RATE);
    atomic_store(&m->quantum,BT_FRAME);
    return m;
}
void media_free(struct media *m) {
    if (!m) return;
    atomic_store(&m->stop,true);
    if (m->thread_live) pthread_join(m->thread,NULL);
    if (m->bt) {
        unsigned long ok,lost,tx,flagged,dropped;
        btcvsd_stats(m->bt,&ok,&lost,&tx);
        btcvsd_stats2(m->bt,&flagged,&dropped);
        syslog(LOG_INFO,"a22x-hfp btcvsd rx_ok=%lu rx_lost=%lu flagged_ok=%lu tx=%lu tx_drop=%lu far_reprime=%lu pcm_tx=%lu pcm_rx=%lu",
               ok,lost,flagged,tx,dropped,m->reprimes,m->tx_frames,m->rx_frames);
    }
    btcvsd_close(m->bt);
    if (m->up) src_delete(m->up);
    if (m->down) src_delete(m->down);
    pcm_close_pair(m->hw);
    free(m);
}
void media_fault(struct media *m) {
    atomic_store(&m->failed,true);
}
bool media_failed(struct media *m) {
    return atomic_load(&m->failed);
}
void media_rt(struct media *m, float *microphone, float *speaker, uint32_t n,
              uint32_t rate) {
    (void)microphone; (void)rate;
    if (speaker) memset(speaker,0,n*sizeof *speaker);
    atomic_fetch_add(&m->cycles,1);
}
static void bt_frame(struct media *m, const int16_t *in, int16_t *out) {
    const unsigned n=BT_FRAME, rate=BT_RATE;
    float mic[BT_FRAME], ear[BT_FRAME];
    for (unsigned i=0;i<n;++i) mic[i]=in[i]/32768.f;
    unsigned gate=atomic_load(&m->gate);
    atomic_store(&m->rt_gate,gate);
    if (!push(&m->mic,(gate&1)?mic:NULL,n)) { syslog(LOG_WARNING,"a22x-hfp: uplink queue full"); media_fault(m); }
    if (!m->started && amount(&m->far)>=n+rate/50) m->started=true;
    unsigned got=m->started ? pull(&m->far,ear,n) : 0;
    if (got<n) {
        if (m->started) {
            m->started=false;
            m->reprimes++;
            if (++m->short_reads>40) { syslog(LOG_WARNING,"a22x-hfp: downlink starved"); media_fault(m); }
        }
        memset(ear+got,0,(n-got)*sizeof *ear);
    } else {
        m->short_reads=0;
    }
    bool hear=atomic_load(&m->listen) && !media_failed(m);
    for (unsigned i=0;i<n;++i) {
        float v=hear && isfinite(ear[i]) ? ear[i] : 0.f;
        out[i]=(int16_t)lrintf(fminf(32767.f,fmaxf(-32768.f,32768.f*v)));
    }
}
static void *bt_main(void *data) {
    struct media *m=data;
    int16_t pcm[BT_FRAME*4], out[BT_FRAME];
    unsigned idle=0;
    while (!atomic_load(&m->stop) && !media_failed(m)) {
        unsigned long ok0=0,lost0=0,tx0=0;
        btcvsd_stats(m->bt,&ok0,&lost0,&tx0);
        int got=btcvsd_read(m->bt,pcm,4,50);
        if (got<0) { syslog(LOG_WARNING,"a22x-hfp: btcvsd read error"); media_fault(m); break; }
        /* eSCO may still be coming up after a fresh link: allow 3 s for the first frame, then 600 ms. */
        if (!got) {
            /* Before the first BTCVSD frame this thread (the only far-queue consumer) keeps just the
             * newest downlink audio so the queue cannot overflow while eSCO comes up. */
            if (!atomic_load(&m->bt_frames)) {
                float scratch[BLOCK];
                while (amount(&m->far)>CAP/8) {
                    unsigned drop=amount(&m->far)-CAP/8;
                    if (!pull(&m->far,scratch,drop>BLOCK?BLOCK:drop)) break;
                }
            }
            if (++idle>=(atomic_load(&m->bt_frames) ? 12u : 60u)) {
                syslog(LOG_WARNING,"a22x-hfp: btcvsd idle"); media_fault(m); break;
            }
            continue;
        }
        idle=0;
        if (atomic_load(&m->warm)) {
            /* Warm-up: only watch the link and keep it fed with encoded silence.
             * No audio moves between the call and the headset yet. */
            unsigned long ok1,lost1;
            btcvsd_stats(m->bt,&ok1,&lost1,&tx0);
            if (lost1==lost0) atomic_fetch_add(&m->good_run,(unsigned)got);
            else atomic_store(&m->good_run,0);
            memset(out,0,sizeof out);
            for (int f=0;f<got;++f) {
                if (btcvsd_write(m->bt,out)<0) { syslog(LOG_WARNING,"a22x-hfp: btcvsd write error"); media_fault(m); break; }
                atomic_fetch_add(&m->bt_frames,1);
            }
            continue;
        }
        for (int f=0;f<got;++f) {
            bt_frame(m,pcm+f*BT_FRAME,out);
            if (btcvsd_write(m->bt,out)<0) { syslog(LOG_WARNING,"a22x-hfp: btcvsd write error"); media_fault(m); break; }
            atomic_fetch_add(&m->bt_frames,1);
        }
    }
    return NULL;
}

bool media_graph_started(const struct media *m) {
    return atomic_load(&m->cycles)>=2;
}
uint32_t media_cycles(const struct media *m) {
    return atomic_load(&m->cycles);
}
int media_warm(struct media *m) {
    if (media_failed(m) || m->hw || m->bt || m->thread_live) return -1;
    m->bt=btcvsd_open();
    if (!m->bt) return -1;
    atomic_store(&m->good_run,0);
    atomic_store(&m->warm,true);
    if (pthread_create(&m->thread,NULL,bt_main,m)) return -1;
    m->thread_live=true;
    return 0;
}
bool media_warm_ready(const struct media *m) {
    return atomic_load(&m->warm) && !atomic_load(&m->failed) &&
           atomic_load(&m->good_run)>=WARM_STREAK;
}
/* Anything that proves the link or the graph still moves. */
unsigned media_progress(const struct media *m) {
    return atomic_load(&m->cycles)+atomic_load(&m->bt_frames);
}
int media_start(struct media *m) {
    if (!media_graph_started(m) || media_failed(m) || m->hw) return -1;
    if (atomic_load(&m->warm)) {
        /* Hand the warmed link over: the warm thread ends, the real one starts. */
        atomic_store(&m->stop,true);
        if (m->thread_live) pthread_join(m->thread,NULL);
        m->thread_live=false;
        atomic_store(&m->stop,false);
        atomic_store(&m->warm,false);
        if (media_failed(m) || !m->bt) return -1;
    }
    unsigned rate=atomic_load(&m->graph_rate), n=atomic_load(&m->quantum);
    /* Prime the uplink with silence. Do not copy microphone audio before
     * the voice owner has muted the old path and committed this one. */
    unsigned pad=n*PCM_RATE/rate+PCM_RATE/50;
    if (!push(&m->tx,NULL,pad)) return -1;
    m->hw=pcm_open_pair();
    if (!m->hw) return -1;
    if (!m->bt) m->bt=btcvsd_open();
    if (!m->bt) return -1;
    atomic_store(&m->opened,true);
    if (pthread_create(&m->thread,NULL,bt_main,m)) return -1;
    m->thread_live=true;
    return 0;
}
static int convert(SRC_STATE *state, const float *in, unsigned n,
                   struct fifo *dest, double rate, unsigned goal) {
    /* At most 0.3% steering between the local PCM clock and the SCO graph.
     * Positive correction replenishes a low queue without periodic drops. */
    float out[WIDE];
    double drift=(double)((int)goal-(int)amount(dest))/1000000.0;
    drift=fmin(.003,fmax(-.003,drift));
    SRC_DATA d={.data_in=in,.input_frames=n,.data_out=out,.output_frames=WIDE,
                .src_ratio=rate*(1.+drift)};
    if (src_process(state,&d) || d.input_frames_used!=n ||
        !push(dest,out,d.output_frames_gen)) return -1;
    return 0;
}
static int16_t pcm16(float sample) {
    if (!isfinite(sample)) return 0;
    return (int16_t)lrintf(fminf(32767.f,fmaxf(-32768.f,32768.f*sample)));
}
void media_ring(struct media *m,bool on) {
    if (on && !m->ring) m->ring_at=0;
    m->ring=on;
}
/* The level moves in 5 ms from nothing to full, so nothing clicks, also when
 * the peer answers in the middle of the tone. */
static float ring_sample(struct media *m) {
    const float full=.12f, step=full/(PCM_RATE/200);
    bool sounds=m->ring && m->ring_at<PCM_RATE;
    if (!m->ring && m->ring_level<=0.f) return 0.f;
    m->ring_level=sounds ? fminf(full,m->ring_level+step) : fmaxf(0.f,m->ring_level-step);
    float v=m->ring_level*sinf(2.f*(float)M_PI*425.f/PCM_RATE*(float)(m->ring_at%PCM_RATE));
    m->ring_at=(m->ring_at+1)%(5*PCM_RATE);
    return v;
}
static int tick_fail(int where) { syslog(LOG_WARNING,"a22x-hfp: pcm tick fail %d",where); return -1; }
int media_tick(struct media *m) {
    if (!m->hw || media_failed(m)) return -1;
    unsigned rate=atomic_load(&m->graph_rate), n=atomic_load(&m->quantum);
    int16_t stereo[PCM_CHUNK*2];
    float mono[BLOCK];
    /* Drain mic data. Only the graph thread writes this queue. */
    unsigned gate=atomic_load(&m->gate);
    if (m->accepted_gate!=gate) {
        unsigned seen=atomic_load(&m->rt_gate);
        atomic_store(&m->mic.r,atomic_load(&m->mic.w));
        if (seen==gate) m->accepted_gate=gate;
    }
    unsigned available=m->accepted_gate==gate ? amount(&m->mic) : 0;
    if (available>CAP/2) return tick_fail(1);
    while (available) {
        unsigned count=pull(&m->mic,mono,available>BLOCK?BLOCK:available);
        if (!count) return tick_fail(2);
        for (unsigned i=0;i<count;++i)
            if (!isfinite(mono[i])) mono[i]=0;
        if (convert(m->up,mono,count,&m->tx,(double)PCM_RATE/rate,
                    n*PCM_RATE/rate/2+PCM_RATE/50)<0) return tick_fail(3);
        available-=count;
    }
    int got=pcm_read(m->hw,stereo,PCM_CHUNK);
    if (got<0 || got>PCM_CHUNK) return tick_fail(4);
    if (got) {
        m->rx_silent=0;
        m->rx_frames+=got;
        for (int i=0;i<got;++i) mono[i]=stereo[2*i]/32768.f+ring_sample(m);
        if (convert(m->down,mono,got,&m->far,(double)rate/PCM_RATE,n/2+rate/50)<0)
            return tick_fail(5);
    } else if (++m->rx_silent>=30) return tick_fail(6);
    int needed=pcm_needed(m->hw);
    if (needed<0 || needed>PCM_CHUNK*4) return tick_fail(7);
    if (!needed && ++m->tx_silent>=30) return tick_fail(8);
    while (needed>0) {
        unsigned count=needed>PCM_CHUNK ? PCM_CHUNK : (unsigned)needed;
        unsigned got_tx=pull(&m->tx,mono,count);
        bool mic=(gate&1) && m->accepted_gate==gate && !media_failed(m);
        for (unsigned i=0;i<count;++i)
            stereo[2*i]=stereo[2*i+1]=mic && i<got_tx ? pcm16(mono[i]) : 0;
        if (pcm_write(m->hw,stereo,count)<0) return tick_fail(9);
        if (got_tx<count && !push(&m->tx,NULL,PCM_RATE/50)) return tick_fail(10);
        m->tx_frames+=count;
        m->tx_silent=0;
        needed-=(int)count;
    }
    if (amount(&m->tx)>CAP/2 || amount(&m->far)>CAP/2) return tick_fail(11);
    return 0;
}
bool media_ready(const struct media *m) {
    return m->hw && m->tx_frames>=PCM_RATE/12 && m->rx_frames>=PCM_RATE/12 &&
           !atomic_load(&m->failed);
}
void media_voice(struct media *m,bool muted) {
    if (muted!=!(atomic_load(&m->gate)&1)) {
        /* Do not release speech that predates a rapid mute/unmute sequence. */
        atomic_fetch_add(&m->gate,1);
        atomic_store(&m->mic.r,atomic_load(&m->mic.w));
        atomic_store(&m->tx.r,atomic_load(&m->tx.w));
        if (src_reset(m->up)) media_fault(m);
        unsigned n=atomic_load(&m->quantum),rate=atomic_load(&m->graph_rate);
        if (!push(&m->tx,NULL,n*PCM_RATE/rate+PCM_RATE/50)) media_fault(m);
    }
    atomic_store(&m->listen,true);
}
