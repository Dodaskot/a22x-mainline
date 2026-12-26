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
int media_start(struct media *m);
int media_tick(struct media *m);
bool media_ready(const struct media *m);
void media_voice(struct media *m,bool muted);
void media_fault(struct media *m);
bool media_failed(struct media *m);
