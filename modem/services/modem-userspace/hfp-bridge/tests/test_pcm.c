/* SPDX-License-Identifier: GPL-2.0-or-later */
/* A late tick must not end the bridge. The PCM functions below replace those
 * of alsa-lib, whose streams need the sound card of the phone. */
#include "../hardware.c"
#include <assert.h>
#include <stdio.h>

struct sound { int unused; };
struct sound *sound_open(const char *s) { (void)s; return NULL; }
void sound_close(struct sound *s) { (void)s; }
int sound_read(struct sound *s, int16_t *d, unsigned n) { (void)s; (void)d; (void)n; return -1; }
int sound_needed(struct sound *s) { (void)s; return -1; }
int sound_write(struct sound *s, const int16_t *d, unsigned n) { (void)s; (void)d; (void)n; return -1; }

enum { CAPACITY = 1920, TARGET = 960 };
static long queued;
static bool dry, stuck;
static unsigned prepared;

snd_pcm_sframes_t snd_pcm_avail_update(snd_pcm_t *s) {
    (void)s;
    return dry ? -EPIPE : CAPACITY-queued;
}
int snd_pcm_prepare(snd_pcm_t *s) {
    (void)s;
    ++prepared;
    if (stuck) return -EIO;
    dry=false;
    queued=0;
    return 0;
}
snd_pcm_sframes_t snd_pcm_writei(snd_pcm_t *s, const void *d, snd_pcm_uframes_t n) {
    (void)s; (void)d;
    if (dry) return -EPIPE;
    if (n>(snd_pcm_uframes_t)(CAPACITY-queued)) return -EAGAIN;
    queued+=(long)n;
    return (snd_pcm_sframes_t)n;
}

int main(void) {
    struct pcm p={.capacity=CAPACITY,.target=TARGET};
    static const int16_t block[2*PCM_CHUNK];

    assert(pcm_needed(&p)==TARGET);
    assert(!pcm_write(&p,block,TARGET) && !pcm_needed(&p));
    queued-=PCM_PERIOD;
    assert(pcm_needed(&p)==PCM_PERIOD && !prepared);

    /* Seen when asking for the room, as on 24.12.2026 in the middle of a call. */
    dry=true;
    int need=pcm_needed(&p);
    assert(need==TARGET && prepared==1);
    assert(!pcm_write(&p,block,(unsigned)need) && !pcm_needed(&p) && prepared==1);

    /* Between the question and the write. */
    dry=true;
    assert(!pcm_write(&p,block,PCM_PERIOD) && prepared==2);
    assert(queued>=PCM_PERIOD && queued<=CAPACITY);

    /* A stream which cannot start again is still the end. */
    dry=stuck=true;
    assert(pcm_needed(&p)<0);
    puts("PASS pcm");
    return 0;
}
