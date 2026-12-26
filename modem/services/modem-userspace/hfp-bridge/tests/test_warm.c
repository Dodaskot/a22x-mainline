/* SPDX-License-Identifier: GPL-2.0-or-later */ /* Offline test of the BT warm-up and the hand-over, with a stand-in BTCVSD and
 * PCM. No ALSA, no PipeWire, no device: media.c is the real file. */
#include "../media.h"
#include "../btcvsd.h"
#include "../pcm.h"
#include "../grace.h"
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* --- stand-in link: each read yields 3 frames; the script says which are lost --- */
static const char *script;      /* 'o' intact, 'x' lost, cycled after the end */
static unsigned script_len, script_pos;
static atomic_uint opens_bt, opens_pcm, reads, writes_nonzero;
static unsigned long st_ok, st_lost, st_tx;
static bool fail_open;
static atomic_uint pcm_frames;     /* what the modem gives with every read, silence */
static atomic_int peak, jump;      /* towards the headset */
static pthread_mutex_t mu=PTHREAD_MUTEX_INITIALIZER;

struct btcvsd { int dummy; };
struct pcm { int dummy; };

struct btcvsd *btcvsd_open(void) {
    if (fail_open) return NULL;
    atomic_fetch_add(&opens_bt,1);
    return calloc(1,sizeof(struct btcvsd));
}
void btcvsd_close(struct btcvsd *b) { free(b); }
int btcvsd_read(struct btcvsd *b,int16_t *pcm,unsigned max,int timeout_ms) {
    (void)b;(void)max;(void)timeout_ms;
    usleep(1000);
    atomic_fetch_add(&reads,1);
    pthread_mutex_lock(&mu);
    for (int f=0;f<3;++f) {
        char c=script_len ? script[script_pos++%script_len] : 'o';
        if (c=='o') st_ok++; else st_lost++;
        memset(pcm+f*BT_FRAME,0,BT_FRAME*sizeof *pcm);
    }
    pthread_mutex_unlock(&mu);
    return 3;
}
int btcvsd_write(struct btcvsd *b,const int16_t *pcm) {
    (void)b;
    static int last;
    for (unsigned i=0;i<BT_FRAME;++i) {
        if (abs(pcm[i])>atomic_load(&peak)) atomic_store(&peak,abs(pcm[i]));
        if (abs(pcm[i]-last)>atomic_load(&jump)) atomic_store(&jump,abs(pcm[i]-last));
        last=pcm[i];
    }
    for (unsigned i=0;i<BT_FRAME;++i) if (pcm[i]) { atomic_fetch_add(&writes_nonzero,1); break; }
    pthread_mutex_lock(&mu); st_tx++; pthread_mutex_unlock(&mu);
    return 0;
}
void btcvsd_stats(const struct btcvsd *b,unsigned long *ok,unsigned long *lost,unsigned long *tx) {
    (void)b;
    pthread_mutex_lock(&mu); *ok=st_ok; *lost=st_lost; *tx=st_tx; pthread_mutex_unlock(&mu);
}
void btcvsd_stats2(const struct btcvsd *b,unsigned long *f,unsigned long *d) { (void)b; *f=0; *d=0; }

struct pcm *pcm_open_pair(void) { atomic_fetch_add(&opens_pcm,1); return calloc(1,sizeof(struct pcm)); }
int pcm_read(struct pcm *p,int16_t *s,unsigned max) {
    (void)p;
    unsigned n=atomic_load(&pcm_frames);
    if (n>max) n=max;
    memset(s,0,n*2*sizeof *s);
    return n;
}
int pcm_needed(struct pcm *p) { (void)p; return atomic_load(&pcm_frames); }
int pcm_write(struct pcm *p,const int16_t *s,unsigned n) { (void)p;(void)s;(void)n; return 0; }
void pcm_close_pair(struct pcm *p) { free(p); }

static void reset(const char *s) {
    script=s; script_len=s?strlen(s):0; script_pos=0;
    atomic_store(&opens_bt,0); atomic_store(&opens_pcm,0); atomic_store(&reads,0);
    atomic_store(&writes_nonzero,0);
    st_ok=st_lost=st_tx=0; fail_open=false;
}
static bool wait_until(bool (*f)(struct media *),struct media *m,int ms) {
    for (int i=0;i<ms;++i) { if (f(m)) return true; usleep(1000); }
    return false;
}
static bool warm_ready(struct media *m) { return media_warm_ready(m); }

/* The link of the live attempt: 25 lost frames, then intact ones. */
static void test_warm_waits_for_an_intact_link(void) {
    char s[64]; memset(s,'x',25); memset(s+25,'o',30); s[55]=0;
    reset(s);
    struct media *m=media_new();
    assert(m && !media_warm_ready(m));
    assert(media_warm(m)==0);
    assert(atomic_load(&opens_bt)==1);
    usleep(5000);                       /* ~15 frames, all of them lost so far */
    assert(!media_warm_ready(m));
    assert(wait_until(warm_ready,m,2000));
    assert(!media_failed(m));
    /* The local voice path was never touched while warming. */
    assert(atomic_load(&opens_pcm)==0);
    assert(atomic_load(&writes_nonzero)==0);   /* only silence towards the headset */
    media_free(m);
}

/* A link that never delivers is never reported ready; nothing was detached. */
static void test_dead_link_is_never_ready(void) {
    reset("x");
    struct media *m=media_new();
    assert(media_warm(m)==0);
    usleep(150000);
    assert(!media_warm_ready(m));
    assert(atomic_load(&opens_pcm)==0);
    media_free(m);
}

/* One lost frame in a while does not reset a link that is generally good, but a
 * burst does: readiness needs an unbroken run. */
static void test_run_must_be_unbroken(void) {
    reset("ooooxooooxooooxooooxoooox");  /* a loss in every second read */
    struct media *m=media_new();
    assert(media_warm(m)==0);
    usleep(120000);
    assert(!media_warm_ready(m));
    media_free(m);
}

/* Hand-over: the warmed link is reused (opened once), PCM 2 opens only now. */
static void test_hand_over_keeps_the_link(void) {
    reset("o");
    struct media *m=media_new();
    float mic[960], ear[960];
    memset(mic,0,sizeof mic);
    assert(media_warm(m)==0);
    assert(wait_until(warm_ready,m,2000));
    assert(atomic_load(&opens_pcm)==0);
    media_rt(m,mic,ear,480,0); media_rt(m,mic,ear,480,0);   /* graph has cycled */
    assert(media_start(m)==0);
    assert(atomic_load(&opens_bt)==1 && atomic_load(&opens_pcm)==1);
    unsigned before=media_progress(m);
    usleep(30000);
    assert(media_progress(m)>before);   /* frames keep moving after hand-over */
    assert(!media_failed(m));
    media_free(m);
}

/* Old way still works: no warm-up, 'o' directly. */
static void test_without_warm_up(void) {
    reset("o");
    struct media *m=media_new();
    float mic[960], ear[960];
    memset(mic,0,sizeof mic);
    media_rt(m,mic,ear,480,0); media_rt(m,mic,ear,480,0);
    assert(media_start(m)==0);
    assert(atomic_load(&opens_bt)==1 && atomic_load(&opens_pcm)==1);
    media_free(m);
}

static void test_open_failure_is_reported(void) {
    reset("o");
    fail_open=true;
    struct media *m=media_new();
    assert(media_warm(m)<0);
    assert(!media_warm_ready(m));
    media_free(m);
}

static void test_no_second_warm_or_warm_after_open(void) {
    reset("o");
    struct media *m=media_new();
    assert(media_warm(m)==0);
    assert(media_warm(m)<0);
    media_free(m);
}

/* The stand-in link takes 3 frames of 7.5 ms with every read, and nothing keeps
 * the time here: feed the modem's side as fast as the headset empties it. */
static void run_ring(struct media *m,unsigned frames) {
    static unsigned fed, start;
    if (!frames) { fed=0; start=atomic_load(&reads); return; }
    for (unsigned end=fed+frames;fed<end;) {
        unsigned taken=(atomic_load(&reads)-start)*3*BT_FRAME*(PCM_RATE/BT_RATE);
        if (fed<taken+3*PCM_CHUNK) { assert(media_tick(m)==0); fed+=PCM_CHUNK; }
        else usleep(100);
    }
}
/* The tone of a ringing peer reaches the headset only, without a click, and
 * ends at once with the answer, in the middle of its second. */
static void test_ring(void) {
    reset("o");
    atomic_store(&pcm_frames,PCM_CHUNK);
    struct media *m=media_new();
    float mic[960], ear[960];
    memset(mic,0,sizeof mic);
    media_rt(m,mic,ear,480,0); media_rt(m,mic,ear,480,0);
    assert(media_start(m)==0);
    media_voice(m,false);
    run_ring(m,0);
    run_ring(m,PCM_RATE/4);
    assert(atomic_load(&peak)==0);
    media_ring(m,true);
    run_ring(m,PCM_RATE/2);
    int loud=atomic_load(&peak);
    assert(loud>3500 && loud<4400);              /* .12 of full scale */
    media_ring(m,false);
    run_ring(m,PCM_RATE/4);
    assert(atomic_load(&jump)<900);              /* 425 Hz at 16 kHz moves by 650 */
    atomic_store(&peak,0);
    run_ring(m,PCM_RATE/4);
    assert(atomic_load(&peak)<=1);
    /* A new tone begins with its second of sound. */
    media_ring(m,true);
    run_ring(m,PCM_RATE/2);
    assert(atomic_load(&peak)>3500);
    assert(!media_failed(m));
    media_free(m);
    atomic_store(&pcm_frames,0);
}

static void test_link_grace(void) {
    assert(!link_down_too_long(0,100000));              /* never down */
    assert(!link_down_too_long(1000,1000+LINK_GRACE_MS)); /* exactly at the limit */
    assert(link_down_too_long(1000,1001+LINK_GRACE_MS));
    assert(!link_down_too_long(5000,4000));             /* clock never goes back */
}

int main(void) {
    test_link_grace();
    test_warm_waits_for_an_intact_link();
    test_dead_link_is_never_ready();
    test_run_must_be_unbroken();
    test_hand_over_keeps_the_link();
    test_without_warm_up();
    test_open_failure_is_reported();
    test_no_second_warm_or_warm_after_open();
    test_ring();
    puts("PASS 9 tests");
    return 0;
}
