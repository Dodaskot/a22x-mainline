/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCB_H
#define A22X_CCB_H
#include "runtime.h"
#define A22X_CCB_CONTROL_SIZE 1280
/* Caller-owned CPU buffer, no alignment requirement. Returns 0 on success,
 * -EINVAL for NULL or size != 1280; errors preserve output. */
int a22x_ccb_control_image(void *out, size_t size);
/* Distinct, exclusively caller-owned inputs. Call after baseline+CONSYS and
 * before runtime_build. Only slots 15/16 are inspected or modified.
 * Returns -EINVAL for NULL, -EOPNOTSUPP for MD support outside 2..4 or
 * nonzero version, -EALREADY for a non-baseline target slot. All errors
 * preserve every byte of caps. Structural validation grants no live admission.
 */
int a22x_diag_ccb_profile(const struct a22x_hs1 *md,
                         struct a22x_runtime_cap caps[64]);
#endif
