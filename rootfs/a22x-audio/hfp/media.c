/* A22x SCO voice adapter. The graph thread only moves floats between explicit
 * mono HFP ports and two bounded single-producer/single-consumer queues.
 * The main thread does sample-rate conversion and nonblocking PCM transfers.
 * There is no digital sidetone or path from speaker back to microphone. */
#include "media.h"
#include "pcm.h"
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
};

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
    return m;
}
void media_free(struct media *m) {
    if (!m) return;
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
    if (!speaker || !microphone || !n) {
        if (speaker) memset(speaker,0,n*sizeof *speaker);
        if (atomic_load(&m->opened)) media_fault(m);
        return;
    }
    if ((rate!=16000 && rate!=32000 && rate!=44100 && rate!=48000) ||
        n>rate*64/1000 || (atomic_load(&m->opened) && rate!=atomic_load(&m->graph_rate))) {
        memset(speaker,0,n*sizeof *speaker);
        media_fault(m);
        return;
    }
    atomic_store(&m->graph_rate,rate);
    atomic_store(&m->quantum,n);
    atomic_fetch_add(&m->cycles,1);
    if (media_failed(m) || !atomic_load(&m->opened)) {
        memset(speaker,0,n*sizeof *speaker);
        return;
    }
    unsigned gate=atomic_load(&m->gate);
    /* One RT writer. This release follows every write from the previous
     * callback, even when it ran across two very fast mute changes. */
    atomic_store(&m->rt_gate,gate);
    if (!push(&m->mic,(gate&1)?microphone:NULL,n)) media_fault(m);
    if (!m->started && amount(&m->far)>=n+rate/50) m->started=true;
    unsigned got=m->started ? pull(&m->far,speaker,n) : 0;
    if (got<n) {
        if (m->started) {
            /* Reprime on an isolated underrun. A stalled graph is terminal. */
            m->started=false;
            if (++m->short_reads>3) media_fault(m);
        }
        memset(speaker+got,0,(n-got)*sizeof *speaker);
    } else {
        m->short_reads=0;
    }
    if (!atomic_load(&m->listen) || media_failed(m))
        memset(speaker,0,n*sizeof *speaker);
}

bool media_graph_started(const struct media *m) {
    return atomic_load(&m->cycles)>=2;
}
uint32_t media_cycles(const struct media *m) {
    return atomic_load(&m->cycles);
}
int media_start(struct media *m) {
    if (!media_graph_started(m) || media_failed(m) || m->hw) return -1;
    unsigned rate=atomic_load(&m->graph_rate), n=atomic_load(&m->quantum);
    /* Prime the uplink with silence. Do not copy microphone audio before
     * the voice owner has muted the old path and committed this one. */
    unsigned pad=n*PCM_RATE/rate+PCM_RATE/50;
    if (!push(&m->tx,NULL,pad)) return -1;
    m->hw=pcm_open_pair();
    if (!m->hw) return -1;
    atomic_store(&m->opened,true);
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
    if (available>CAP/2) return -1;
    while (available) {
        unsigned count=pull(&m->mic,mono,available>BLOCK?BLOCK:available);
        if (!count) return -1;
        for (unsigned i=0;i<count;++i)
            if (!isfinite(mono[i])) mono[i]=0;
        if (convert(m->up,mono,count,&m->tx,(double)PCM_RATE/rate,
                    n*PCM_RATE/rate/2+PCM_RATE/50)<0) return -1;
        available-=count;
    }
    int got=pcm_read(m->hw,stereo,PCM_CHUNK);
    if (got<0 || got>PCM_CHUNK) return -1;
    if (got) {
        m->rx_silent=0;
        m->rx_frames+=got;
        for (int i=0;i<got;++i) mono[i]=stereo[2*i]/32768.f;
        if (convert(m->down,mono,got,&m->far,(double)rate/PCM_RATE,n/2+rate/50)<0)
            return -1;
    } else if (++m->rx_silent>=30) return -1;
    int needed=pcm_needed(m->hw);
    if (needed<0 || needed>PCM_CHUNK*4) return -1;
    if (!needed && ++m->tx_silent>=30) return -1;
    while (needed>0) {
        unsigned count=needed>PCM_CHUNK ? PCM_CHUNK : (unsigned)needed;
        unsigned got_tx=pull(&m->tx,mono,count);
        bool mic=(gate&1) && m->accepted_gate==gate && !media_failed(m);
        for (unsigned i=0;i<count;++i)
            stereo[2*i]=stereo[2*i+1]=mic && i<got_tx ? pcm16(mono[i]) : 0;
        if (pcm_write(m->hw,stereo,count)<0) return -1;
        if (got_tx<count && !push(&m->tx,NULL,PCM_RATE/50)) return -1;
        m->tx_frames+=count;
        m->tx_silent=0;
        needed-=(int)count;
    }
    if (amount(&m->tx)>CAP/2 || amount(&m->far)>CAP/2) return -1;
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
