/* SPDX-License-Identifier: GPL-2.0-or-later */ #include "sound.h"
#include "pcm.h"
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <samplerate.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

/* In frames of 48 kHz. A gap of the network becomes silence before the bridge
 * takes the link for dead; what comes too early is dropped. */
enum { LATE=PCM_RATE*60/1000, EARLY=PCM_RATE*200/1000, AHEAD=PCM_RATE*20/1000 };

struct sound {
    int fd;
    unsigned rate;
    SRC_STATE *in, *out;
    uint64_t start, given, taken;
    bool odd;
    uint8_t half;                        /* a stream may split a sample */
    uint8_t left[PCM_CHUNK*2];
    unsigned kept;
};

#ifdef SOUND_TEST
uint64_t sound_clock;
static uint64_t frames_now(void) { return sound_clock; }
#else
static uint64_t frames_now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC,&t);
    return (uint64_t)t.tv_sec*PCM_RATE+(uint64_t)t.tv_nsec*PCM_RATE/1000000000u;
}
#endif

struct sound *sound_open(const char *text) {
    char *end=NULL;
    errno=0;
    long fd=strtol(text,&end,10);
    if (errno || end==text || *end!=':' || fd<3 || fd>65535) return NULL;
    const char *tail=end+1;
    long rate=strtol(tail,&end,10);
    if (errno || end==tail || *end || (rate!=8000 && rate!=16000)) return NULL;
    int type=0, err;
    socklen_t size=sizeof type;
    if (getsockopt((int)fd,SOL_SOCKET,SO_TYPE,&type,&size)<0 || type!=SOCK_STREAM) return NULL;
    struct sound *s=calloc(1,sizeof *s);
    if (!s) return NULL;
    s->fd=(int)fd;
    s->rate=(unsigned)rate;
    s->in=src_new(SRC_SINC_FASTEST,1,&err);
    s->out=src_new(SRC_SINC_FASTEST,1,&err);
    s->start=frames_now();
    if (!s->in || !s->out || fcntl(s->fd,F_SETFD,FD_CLOEXEC)<0) {
        sound_close(s);
        return NULL;
    }
    return s;
}
void sound_close(struct sound *s) {
    if (!s) return;
    if (s->in) src_delete(s->in);
    if (s->out) src_delete(s->out);
    close(s->fd);
    free(s);
}

static int convert(SRC_STATE *state, const float *in, unsigned n, float *out, unsigned room,
                   double ratio) {
    SRC_DATA d={.data_in=in,.input_frames=n,.data_out=out,.output_frames=room,.src_ratio=ratio};
    return src_process(state,&d) || d.input_frames_used!=n ? -1 : (int)d.output_frames_gen;
}
static int16_t clip(float v) {
    return (int16_t)lrintf(fminf(32767.f,fmaxf(-32768.f,32768.f*v)));
}

int sound_read(struct sound *s, int16_t *stereo, unsigned max) {
    const unsigned step=PCM_RATE/s->rate;
    uint8_t raw[PCM_CHUNK*2+1];
    float in[PCM_CHUNK], out[PCM_CHUNK+64];
    unsigned have=0, room=max/step;
    if (room>PCM_CHUNK/3) room=PCM_CHUNK/3;
    if (room<2) return 0;
    --room;                              /* the filter may give a frame more */
    if (s->odd) raw[have++]=s->half;
    ssize_t n=recv(s->fd,raw+have,room*2-have,MSG_DONTWAIT);
    if (!n || (n<0 && errno!=EAGAIN && errno!=EINTR)) return -1;
    if (n>0) {
        have+=(unsigned)n;
        s->odd=have&1;
        if (s->odd) s->half=raw[have-1];
    }
    uint64_t due=frames_now()-s->start;
    int got=0;
    if (n>0 && have>1) {
        unsigned count=have/2;
        for (unsigned i=0;i<count;++i) {
            int16_t v;
            memcpy(&v,raw+2*i,2);
            in[i]=v/32768.f;
        }
        got=convert(s->in,in,count,out,PCM_CHUNK+64,step);
        if (got<0 || (unsigned)got>max) return -1;
        if (s->given>due+EARLY) return 0;
        for (int i=0;i<got;++i) stereo[2*i]=stereo[2*i+1]=clip(out[i]);
    } else if (s->given+LATE<due) {
        uint64_t miss=due-LATE/2-s->given;
        got=miss>max ? (int)max : (int)miss;
        memset(stereo,0,(size_t)got*2*sizeof *stereo);
        if (miss>PCM_RATE) s->given=due-LATE/2-(unsigned)got; /* the phone was asleep */
    }
    s->given+=(unsigned)got;
    return got;
}

int sound_needed(struct sound *s) {
    uint64_t due=frames_now()-s->start+AHEAD;
    if (due<=s->taken) return 0;
    if (due-s->taken>PCM_RATE/2) s->taken=due-PCM_CHUNK;
    uint64_t want=due-s->taken;
    return want>4*PCM_CHUNK ? 4*PCM_CHUNK : (int)want;
}

/* A listener who does not read loses sound, but never half a sample. */
static int push(struct sound *s, const uint8_t *data, unsigned size) {
    if (s->kept) {
        ssize_t n=send(s->fd,s->left,s->kept,MSG_DONTWAIT|MSG_NOSIGNAL);
        if (n<0) return errno==EAGAIN || errno==EINTR ? 0 : -1;
        s->kept-=(unsigned)n;
        memmove(s->left,s->left+n,s->kept);
        if (s->kept) return 0;
    }
    ssize_t n=send(s->fd,data,size,MSG_DONTWAIT|MSG_NOSIGNAL);
    if (n<0) return errno==EAGAIN || errno==EINTR ? 0 : -1;
    s->kept=size-(unsigned)n;
    memcpy(s->left,data+n,s->kept);
    return 0;
}

int sound_write(struct sound *s, const int16_t *stereo, unsigned frames) {
    float in[PCM_CHUNK], out[PCM_CHUNK];
    int16_t mono[PCM_CHUNK];
    if (frames>PCM_CHUNK) return -1;
    for (unsigned i=0;i<frames;++i) in[i]=stereo[2*i]/32768.f;
    int n=convert(s->out,in,frames,out,PCM_CHUNK,(double)s->rate/PCM_RATE);
    if (n<0) return -1;
    for (int i=0;i<n;++i) mono[i]=clip(out[i]);
    s->taken+=frames;
    return n ? push(s,(const uint8_t *)mono,(unsigned)n*2) : 0;
}
