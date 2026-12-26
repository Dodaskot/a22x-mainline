/* SPDX-License-Identifier: GPL-2.0-only */
/* Same cycle lock as claim/reset/release. The runtime holds its claim and
 * module reference for this entire fixed-window read-only capability.
 */
int a22x_ccci_cycle_exp_copy(void *out, size_t bytes)
{
 int ret;
 if (!mutex_trylock(&cycle_lock))
  return -EBUSY;
 if (!cycle_ready || !cycle_claimed || !cycle_used || reset_prepared ||
     cycle_failed || result || strcmp(stage, "hs1"))
  ret = -EBUSY;
 else
  ret = a22x_ccci_prep_exp_copy(out, bytes);
 mutex_unlock(&cycle_lock);
 return ret;
}
