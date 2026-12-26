/* SPDX-License-Identifier: GPL-2.0-or-later */ #pragma once
#include <stdbool.h>
#include <stdint.h>

struct media;

/* Exactly one control thread and one graph thread. After media_fault(), silence
 * both legs until the route owner releases PCM and destroys this bridge. */
struct media *media_new(void);
void media_free(struct media *m);
void media_rt(struct media *m, float *microphone, float *speaker, uint32_t count,
              uint32_t rate);
bool media_graph_started(const struct media *m);
uint32_t media_cycles(const struct media *m);
/* Open the BTCVSD link while the local voice path is still in use and count how
 * long it delivers intact frames. Touches neither PCM 2 nor the mixer. */
int media_warm(struct media *m);
bool media_warm_ready(const struct media *m);
unsigned media_progress(const struct media *m);
int media_start(struct media *m);
int media_tick(struct media *m);
bool media_ready(const struct media *m);
void media_voice(struct media *m,bool muted);
/* The tone for a peer which is ringing: 425 Hz, one second of five. Mixed
 * with whatever comes from the modem, on its way to the headset only. */
void media_ring(struct media *m,bool on);
void media_fault(struct media *m);
bool media_failed(struct media *m);
