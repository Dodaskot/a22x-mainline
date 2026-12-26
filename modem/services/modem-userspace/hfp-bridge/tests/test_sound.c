/* SPDX-License-Identifier: GPL-2.0-or-later */ /* Offline test of the socket end. sound.c is the real file, the clock is ours. */
#include "../sound.h"
#include "../pcm.h"
#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

enum { TICK=PCM_RATE*5/1000 };
static int16_t stereo[2*PCM_CHUNK];

static struct sound *begin(int *peer, unsigned rate) {
    int fd[2];
    char text[32];
    assert(!socketpair(AF_UNIX,SOCK_STREAM,0,fd));
    snprintf(text,sizeof text,"%d:%u",fd[0],rate);
    struct sound *s=sound_open(text);
    assert(s);
    *peer=fd[1];
    return s;
}
static double loud(const int16_t *v, unsigned n, unsigned step) {
    double sum=0;
    for (unsigned i=0;i<n;++i) sum+=(double)v[i*step]*v[i*step];
    return n ? sqrt(sum/n) : 0;
}

static void refuses(void) {
    int fd[2], dgram[2];
    char text[64];
    assert(!socketpair(AF_UNIX,SOCK_STREAM,0,fd) && !socketpair(AF_UNIX,SOCK_DGRAM,0,dgram));
    const char *bad[]={"","16000",":16000","0:16000","2:8000","999:16000","-4:8000"};
    for (unsigned i=0;i<sizeof bad/sizeof *bad;++i) assert(!sound_open(bad[i]));
    const char *tail[]={"","x",":",":44100",":16000 ",":16000x"};
    for (unsigned i=0;i<sizeof tail/sizeof *tail;++i) {
        snprintf(text,sizeof text,"%d%s",fd[0],tail[i]);
        assert(!sound_open(text));
    }
    snprintf(text,sizeof text,"%d:16000",dgram[0]);
    assert(!sound_open(text));
    close(fd[0]); close(fd[1]); close(dgram[0]); close(dgram[1]);
}

/* A tone passes both ways at the pace of the clock, also in odd pieces. */
static void tone(unsigned rate) {
    int peer;
    struct sound *s=begin(&peer,rate);
    const unsigned part=rate/200;                       /* 5 ms */
    unsigned long heard=0, sent=0, at=0, wrote=0;
    double in=0, back=0;
    uint8_t split=0;
    bool half=false;
    for (int t=0;t<400;++t) {                           /* two seconds */
        int16_t mono[80];
        uint8_t raw[162];
        unsigned size=0;
        for (unsigned i=0;i<part;++i)
            mono[i]=(int16_t)(8000*sin(2*M_PI*440*(double)at++/rate));
        if (half) raw[size++]=split;
        memcpy(raw+size,mono,part*2);
        size+=part*2;
        half=t%2==0;
        if (half) split=raw[--size];
        assert(write(peer,raw,size)==(ssize_t)size);
        sound_clock+=TICK;
        int got;
        while ((got=sound_read(s,stereo,PCM_CHUNK))>0) {
            if (t>100) { in+=loud(stereo,(unsigned)got,2)*got; heard+=(unsigned)got; }
            for (int i=0;i<got;++i) assert(stereo[2*i]==stereo[2*i+1]);
        }
        assert(!got);
        int need=sound_needed(s);
        assert(need>=0 && need<=4*PCM_CHUNK);
        while (need>0) {
            unsigned n=need>PCM_CHUNK?PCM_CHUNK:(unsigned)need;
            for (unsigned i=0;i<n;++i)
                stereo[2*i]=stereo[2*i+1]=(int16_t)(8000*sin(2*M_PI*440*(double)wrote++/PCM_RATE));
            assert(!sound_write(s,stereo,n));
            need-=(int)n;
        }
        assert(!sound_needed(s));
        int16_t out[2048];
        ssize_t r=recv(peer,out,sizeof out,MSG_DONTWAIT);
        assert(r<0 || r%2==0);
        if (r>0) { sent+=(unsigned)r/2; if (t>100) back=loud(out,(unsigned)r/2,1); }
    }
    assert(labs((long)heard-(long)299*TICK)<PCM_RATE/50);
    assert(fabs(in/(double)heard-8000/sqrt(2))<300 && fabs(back-8000/sqrt(2))<900);
    assert(labs((long)sent-(long)2*rate)<rate/20);
    sound_close(s);
    close(peer);
}

/* Silence of the network is no dead link, early sound does not pile up, a
 * sleep of the phone is not caught up, and the end of the peer is an end. */
static void gaps(void) {
    int peer;
    struct sound *s=begin(&peer,16000);
    unsigned long total=0;
    int quiet=0, longest=0, got;
    for (int t=0;t<200;++t) {
        sound_clock+=TICK;
        got=sound_read(s,stereo,PCM_CHUNK);
        assert(got>=0);
        for (int i=0;i<2*got;++i) assert(!stereo[i]);
        total+=(unsigned)got;
        quiet=got?0:quiet+1;
        if (quiet>longest) longest=quiet;
    }
    assert(longest<29 && total>200*TICK-PCM_RATE/10);
    int16_t much[1600];                                  /* 100 ms at once, ten times */
    for (unsigned i=0;i<1600;++i) much[i]=1000;
    for (int i=0;i<10;++i) assert(write(peer,much,sizeof much)==sizeof much);
    total=0;
    for (int t=0;t<100;++t) { got=sound_read(s,stereo,PCM_CHUNK); assert(got>=0); total+=(unsigned)got; }
    assert(total<PCM_RATE*3/10);
    assert(recv(peer,much,sizeof much,MSG_DONTWAIT|MSG_PEEK)<0);
    sound_clock+=(uint64_t)PCM_RATE*120;
    total=0;
    for (int t=0;t<100;++t) { got=sound_read(s,stereo,PCM_CHUNK); assert(got>=0); total+=(unsigned)got; }
    assert(total<PCM_RATE/2);
    assert(sound_needed(s)<=4*PCM_CHUNK);
    /* nobody listens: nothing blocks, and what arrives is whole samples */
    memset(stereo,0,sizeof stereo);
    for (int i=0;i<20000;++i) { sound_clock+=TICK; assert(!sound_write(s,stereo,TICK)); }
    close(peer);
    assert(sound_read(s,stereo,PCM_CHUNK)<0);
    sound_close(s);
}

int main(void) {
    refuses();
    tone(16000);
    tone(8000);
    gaps();
    puts("socket sound: OK");
    return 0;
}
