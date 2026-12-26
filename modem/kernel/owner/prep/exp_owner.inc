/* SPDX-License-Identifier: GPL-2.0-only */
/* Never waits behind a long status/verification operation. No retries. */
int a22x_ccci_prep_exp_copy(void *out, size_t bytes)
{
 int ret;
 if (!mutex_trylock(&audit_lock))
  return -EBUSY;
 if (error || !memory_started || acquired != ARRAY_SIZE(gates) ||
     strcmp(stage, "prepared"))
  ret = -EAGAIN;
 else
  ret = a22x_smem_exp_copy(out, bytes);
 mutex_unlock(&audit_lock);
 return ret;
}
