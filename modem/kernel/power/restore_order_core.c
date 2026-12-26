// SPDX-License-Identifier: GPL-2.0-only
#include "restore_order_core.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#else
#include <errno.h>
#endif
int restore_order_run(struct restore_order_state *s, unsigned int epoch,
                      restore_step_fn step, void *ctx,
                      struct restore_order_evidence *e)
{
 unsigned int stage;
 int rc = 0, released;
 if (!s || !step || !e) return -EINVAL;
 if (!s->defaults_ready || s->quarantined) return -EPERM;
 if (!epoch || epoch > 3 || epoch != s->attempts + 1) return -ERANGE;
 s->attempts++;
 e->accepted = true;
 e->epoch = epoch;
 for (stage = RESTORE_GATE; stage < RESTORE_RELEASE; stage++) {
  e->attempted[stage] = true;
  rc = step(ctx, stage);
  e->result[stage] = rc;
  if (rc) break;
 }
 /* Every acquisition, including a partial one, has exactly one release.
  * This only restores our temporary RPM/owner gate, never target values. */
 e->attempted[RESTORE_RELEASE] = true;
 released = step(ctx, RESTORE_RELEASE);
 e->result[RESTORE_RELEASE] = released;
 if (!rc) rc = released;
 e->error = rc;
 e->complete = !rc;
 if (rc) s->quarantined = true;
 return rc;
}
