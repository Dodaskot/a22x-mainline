/* SPDX-License-Identifier: GPL-2.0-or-later */ /* Device I/O runs on the main loop, never inside the PipeWire RT callback.
 * Only the two A22x voice front ends. No default, plug or public capture PCM. */
#include "pcm.h"
#include "sound.h"
#include <alsa/asoundlib.h>
#include <errno.h>
#include <stdlib.h>
#include <syslog.h>

struct pcm {
    struct sound *sound;                 /* in place of both streams */
    snd_pcm_t *tx, *rx;
    snd_pcm_uframes_t capacity, target;
};

static int exact(snd_pcm_t **stream, const char *name, snd_pcm_stream_t dir,
                 snd_pcm_uframes_t *capacity, snd_pcm_uframes_t *target) {
    snd_pcm_hw_params_t *hw;
    snd_pcm_sw_params_t *sw;
    snd_pcm_hw_params_alloca(&hw);
    snd_pcm_sw_params_alloca(&sw);
    unsigned period_us = 10000, buffer_us = 40000, rate = 0, channels = 0;
    snd_pcm_uframes_t frames, period;
    snd_pcm_format_t format;
    if (snd_pcm_open(stream, name, dir, SND_PCM_NONBLOCK) < 0)
        return -1;
    snd_pcm_t *s = *stream;
    if (snd_pcm_hw_params_any(s, hw) < 0 ||
        snd_pcm_hw_params_set_access(s, hw, SND_PCM_ACCESS_RW_INTERLEAVED) < 0 ||
        snd_pcm_hw_params_set_format(s, hw, SND_PCM_FORMAT_S16_LE) < 0 ||
        snd_pcm_hw_params_set_channels(s, hw, 2) < 0 ||
        snd_pcm_hw_params_set_rate(s, hw, PCM_RATE, 0) < 0 ||
        snd_pcm_hw_params_set_period_time_near(s, hw, &period_us, NULL) < 0 ||
        snd_pcm_hw_params_set_buffer_time_near(s, hw, &buffer_us, NULL) < 0 ||
        snd_pcm_hw_params(s, hw) < 0 ||
        snd_pcm_hw_params_get_channels(hw, &channels)<0 || channels!=2 ||
        snd_pcm_hw_params_get_format(hw, &format)<0 || format!=SND_PCM_FORMAT_S16_LE ||
        snd_pcm_hw_params_get_rate(hw, &rate, NULL)<0 || rate!=PCM_RATE ||
        snd_pcm_get_params(s, &frames, &period) < 0 || !period ||
        period > PCM_CHUNK || frames < 4*PCM_PERIOD || frames > 8*PCM_CHUNK ||
        frames < 3*period || frames%4 || period%4)
        return -1;

    if (dir==SND_PCM_STREAM_PLAYBACK) {
        *capacity = frames;
        *target = frames/2;
        if (*target > 2*PCM_CHUNK) *target = 2*PCM_CHUNK;
        if (snd_pcm_sw_params_current(s,sw)<0 ||
            snd_pcm_sw_params_set_start_threshold(s,sw,*target)<0 ||
            snd_pcm_sw_params(s,sw)<0)
            return -1;
    }
    return snd_pcm_prepare(s);
}

void pcm_close_pair(struct pcm *p) {
    if (!p) return;
    sound_close(p->sound);
    if (p->tx) { snd_pcm_drop(p->tx); snd_pcm_close(p->tx); }
    if (p->rx) { snd_pcm_drop(p->rx); snd_pcm_close(p->rx); }
    free(p);
}

struct pcm *pcm_open_pair(void) {
    struct pcm *p = calloc(1,sizeof *p);
    if (!p) return NULL;
    const char *sound=getenv("A22X_HFP_SOUND");
    if (sound) {
        p->sound=sound_open(sound);
        if (p->sound) return p;
        free(p);
        return NULL;
    }
    if (exact(&p->tx, "hw:mt6833mt6359,1", SND_PCM_STREAM_PLAYBACK,
              &p->capacity,&p->target)<0 ||
        exact(&p->rx, "hw:mt6833mt6359,4", SND_PCM_STREAM_CAPTURE,
              NULL, NULL)<0) goto fail;
    const int16_t zero[4*PCM_CHUNK] = {0};
    if (pcm_write(p,zero,p->target)<0 || snd_pcm_start(p->rx)<0) goto fail;
    return p;
fail:
    pcm_close_pair(p);
    return NULL;
}

int pcm_read(struct pcm *p, int16_t *stereo, unsigned max) {
    if (p->sound) return sound_read(p->sound,stereo,max);
    snd_pcm_sframes_t n = snd_pcm_readi(p->rx,stereo,max);
    if (n==-EAGAIN) return 0;
    if (n==-EPIPE) {
        /* A late main-loop tick overran the voice capture: restart it, count it, carry on. */
        syslog(LOG_NOTICE,"a22x-hfp: voice capture overrun");
        return snd_pcm_prepare(p->rx)<0 || snd_pcm_start(p->rx)<0 ? -1 : 0;
    }
    return n>=0 && n<=max ? (int)n : -1;
}

int pcm_needed(struct pcm *p) {
    if (p->sound) return sound_needed(p->sound);
    snd_pcm_sframes_t space = snd_pcm_avail_update(p->tx);
    if (space==-EPIPE) {
        /* A late tick has emptied the uplink. This call notices it before
         * the next write does. Start over with a full target. */
        syslog(LOG_NOTICE,"a22x-hfp: voice playback underrun");
        if (snd_pcm_prepare(p->tx)<0) return -1;
        space = snd_pcm_avail_update(p->tx);
    }
    if (space<0 || (snd_pcm_uframes_t)space>p->capacity) return -1;
    snd_pcm_uframes_t queued = p->capacity-space;
    return queued>=p->target ? 0 : (int)(p->target-queued);
}

int pcm_write(struct pcm *p, const int16_t *stereo, unsigned frames) {
    if (p->sound) return sound_write(p->sound,stereo,frames);
    snd_pcm_sframes_t n=snd_pcm_writei(p->tx,stereo,frames);
    if (n==-EPIPE) {
        /* Uplink underrun after a late tick: re-prime with silence up to the start threshold. */
        syslog(LOG_NOTICE,"a22x-hfp: voice playback underrun");
        const int16_t zero[4*PCM_CHUNK]={0};
        if (snd_pcm_prepare(p->tx)<0) return -1;
        snd_pcm_uframes_t pad=p->target>frames ? p->target-frames : 0;
        if (pad>2*PCM_CHUNK) pad=2*PCM_CHUNK;
        if (pad && snd_pcm_writei(p->tx,zero,pad)!=(snd_pcm_sframes_t)pad) return -1;
        n=snd_pcm_writei(p->tx,stereo,frames);
    }
    if (n==-EAGAIN) return 0;
    return n>=0 && n<=(snd_pcm_sframes_t)frames ? 0 : -1;
}
