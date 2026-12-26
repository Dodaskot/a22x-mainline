// SPDX-License-Identifier: GPL-2.0-only
/* One5s IRQ window around caller-provided release. No CCIF ACK or TX. At most one
 * interrupt per line; timer and handler share atomic disable ownership.
 * Caller keeps domain/clocks on and must reboot after collecting evidence.
 */
#include "window.h"
#include <linux/io.h>
#include <linux/irq.h>
#include <linux/jiffies.h>
#include <linux/kernel.h>

static void disarm(struct a22x_irq_slot *s)
{
 if (atomic_xchg(&s->armed, 0))
  disable_irq_nosync(s->irq);
}

static irqreturn_t capture_irq(int irq, void *cookie)
{
 struct a22x_irq_window *w = cookie;
 struct a22x_irq_slot *s = NULL;
 unsigned int i;

 for (i = 0; i < 3; i++)
  if (irq > 0 && w->slots[i].irq == (unsigned int)irq) {
   s = &w->slots[i];
   break;
  }
 if (!s)
  return IRQ_NONE;
 disarm(s);
 s->calls++;
 /* GIC masking stops repeat delivery; intentionally no CCIF ACK here. */
 s->pending = readl(w->ccif + 0x10);
 s->busy = readl(w->ccif + 4);
 if (i == 1 && (s->pending & BIT(15))) {
  for (i = 0; i < A22X_HS1_SIZE / 4; i++)
   s->packet[i] = readl(w->ccif + 0x100 + i * 4);
  s->packet_copied = true;
  s->parse_result = a22x_ccci_parse_hs1(s->packet, sizeof(s->packet), &s->decoded);
 }
 complete(&w->done);
 return IRQ_HANDLED;
}

static enum hrtimer_restart deadline(struct hrtimer *timer)
{
 struct a22x_irq_window *w = container_of(timer, struct a22x_irq_window, timer);
 unsigned int i;

 for (i = 0; i < 3; i++)
  disarm(&w->slots[i]);
 w->end_ns = ktime_get_ns();
 w->timer_fired = true;
 complete(&w->done);
 return HRTIMER_NORESTART;
}

void a22x_window_init(struct a22x_irq_window *w, void __iomem *ccif)
{
 unsigned int i;

 memset(w, 0, sizeof(*w));
 w->ccif = ccif;
 init_completion(&w->done);
 hrtimer_setup(&w->timer, deadline, CLOCK_MONOTONIC, HRTIMER_MODE_REL_HARD);
 for (i = 0; i < 3; i++) {
  atomic_set(&w->slots[i].armed, 0);
  w->slots[i].parse_result = -ENODATA;
 }
}

int a22x_window_request(struct a22x_irq_window *w)
{
 static const char * const names[] = { "a22x-d27-wdt", "a22x-d27-data", "a22x-d27-exception" };
 unsigned int i;
 int ret;

 for (i = 0; i < 3; i++) {
 irq_set_status_flags(w->slots[i].irq, IRQ_DISABLE_UNLAZY);
  ret = request_irq(w->slots[i].irq, capture_irq,
       IRQF_NO_AUTOEN | IRQF_NO_THREAD, names[i], w);
  if (ret)
   return ret;
  w->slots[i].requested = true;
 }
 return 0;
}

void a22x_window_quiesce(struct a22x_irq_window *w)
{
 unsigned int i;

 hrtimer_cancel(&w->timer);
 for (i = 0; i < 3; i++)
  if (w->slots[i].requested)
   disarm(&w->slots[i]);
 for (i = 0; i < 3; i++)
  if (w->slots[i].requested)
   synchronize_irq(w->slots[i].irq);
}

int a22x_window_run(struct a22x_irq_window *w, int (*release)(void))
{
 unsigned int i;
 int ret = 0;

 if (!release)
  return -EINVAL;
 for (i = 0; i < 3; i++)
  if (!w->slots[i].requested)
   return -EINVAL;
 w->start_ns = ktime_get_ns();
 for (i = 0; i < 3; i++) {
  atomic_set(&w->slots[i].armed, 1);
  enable_irq(w->slots[i].irq);
 }
 hrtimer_start(&w->timer, ms_to_ktime(5000), HRTIMER_MODE_REL_HARD);
 /* A stale event while arming forbids release. Do not ACK it away. */
 if (completion_done(&w->done)) {
  ret = -EINTR;
  goto out;
 }
 ret = release();
 if (ret)
  goto out;
 if (!wait_for_completion_timeout(&w->done, msecs_to_jiffies(6000)))
  ret = -ETIMEDOUT;
out:
 a22x_window_quiesce(w);
 if (!w->end_ns)
  w->end_ns = ktime_get_ns();
 if (!ret && w->timer_fired)
  ret = -ETIMEDOUT;
 if (!ret && w->end_ns - w->start_ns > 5250000000ULL)
  ret = -ETIME;
 return ret;
}
