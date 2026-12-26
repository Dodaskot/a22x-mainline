/* SPDX-License-Identifier: GPL-2.0-or-later */ /* The two device endpoints always use 48 kHz, stereo S16_LE. */
#pragma once
#include <stdint.h>
#include <stddef.h>

enum { PCM_RATE = 48000, PCM_PERIOD = 240, PCM_CHUNK = 960 };
struct pcm;
struct pcm *pcm_open_pair(void);
int pcm_read(struct pcm *p, int16_t *stereo, unsigned max);
int pcm_needed(struct pcm *p);
int pcm_write(struct pcm *p, const int16_t *stereo, unsigned frames);
void pcm_close_pair(struct pcm *p);
