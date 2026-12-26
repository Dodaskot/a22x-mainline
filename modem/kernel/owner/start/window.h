/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_IRQ_WINDOW_H
#define A22X_IRQ_WINDOW_H
#include <linux/atomic.h>
#include <linux/interrupt.h>
#include <linux/hrtimer.h>
#include <linux/completion.h>
#include "hs1.h"
struct a22x_irq_slot {
 unsigned int irq;
 bool requested;
 atomic_t armed;
 unsigned int calls;
 u32 pending, busy;
 int parse_result;
 bool packet_copied;
 u32 packet[A22X_HS1_SIZE / 4];
 struct a22x_hs1 decoded;
};
struct a22x_irq_window {
 struct a22x_irq_slot slots[3]; /* WDT, data, exception */
 void __iomem *ccif;
 struct hrtimer timer;
 struct completion done;
 bool timer_fired;
 u64 start_ns, end_ns;
};
void a22x_window_init(struct a22x_irq_window *w, void __iomem *ccif);
int a22x_window_request(struct a22x_irq_window *w);
int a22x_window_run(struct a22x_irq_window *w, int (*release)(void));
void a22x_window_quiesce(struct a22x_irq_window *w);
#endif
