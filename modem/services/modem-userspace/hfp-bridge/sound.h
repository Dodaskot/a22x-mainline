/* SPDX-License-Identifier: GPL-2.0-or-later */ /* The other end of the bridge for a call which has no PCM of the modem: a call
 * over Wi-Fi. A stream socket carries signed 16 bit mono at the rate of its
 * codec in both directions. It keeps the pace of the clock by itself, so the
 * rest of the bridge sees a sound device. */
#pragma once
#include <stdbool.h>
#include <stdint.h>

struct sound;
/* "FD:RATE" with 8000 or 16000. */
struct sound *sound_open(const char *text);
void sound_close(struct sound *s);
int sound_read(struct sound *s, int16_t *stereo, unsigned max);
int sound_needed(struct sound *s);
int sound_write(struct sound *s, const int16_t *stereo, unsigned frames);
#ifdef SOUND_TEST
extern uint64_t sound_clock;
#endif
