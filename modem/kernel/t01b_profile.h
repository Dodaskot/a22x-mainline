/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_T01B_PROFILE_H
#define A22X_T01B_PROFILE_H
#include "runtime.h"
/* T01B: static Android runtime descriptors that are pure metadata (no AP
 * service, no fresh per-boot value, no new memory owner). Exact payloads of
 * the working Android runtime data on this board. Not included: 7/11 (fresh
 * values), 10/20 (need a poller/network owner), 17/18/26/31/35/46/47 (service
 * memory), 38 (separately blocked). */
#define A22X_T01B_USED 788U
#define A22X_T01B_ROWS 18U
#define A22X_T01B_BOOT_WORD1 0x000f0000U
struct a22x_t01b_row { u8 id, words; u32 payload[4]; };
/* Not const: the row of the modem image is set at load from what the
 * bootloader says about the image it has loaded on this phone. */
extern struct a22x_t01b_row a22x_t01b_rows[A22X_T01B_ROWS];
/* Requires the baseline + CCB + CCISM profiles to be installed first. */
int a22x_diag_t01b_profile(const struct a22x_hs1 *md, struct a22x_runtime_cap caps[64]);
#endif
