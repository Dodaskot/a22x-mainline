/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_PUBLISH_H
#define A22X_PUBLISH_H
#include "runtime.h"
enum a22x_area { A22X_CCIF, A22X_RUNTIME };
struct a22x_publish_io {
 void *ctx;
 u32 (*read)(void *, enum a22x_area, u32);
 void (*write)(void *, enum a22x_area, u32, u32);
 void (*copy_from)(void *, enum a22x_area, u32, void *, size_t);
 void (*copy_to)(void *, enum a22x_area, u32, const void *, size_t);
 void (*order)(void *);
 int (*fault)(void *);
};
struct a22x_publish_scratch { u8 sram[512], mdhalf[2048], check[2048]; };
struct a22x_publish_result { u32 started, verified, acked, triggered; };
/* Caller-owned distinct CPU buffers. Single writer. Exact D27 HS1 pending,
 * D25 preparation and current-boot mapping/profile guards required. */
int a22x_publish_runtime(const struct a22x_publish_io *io, const void *ap,
 const void *reply, struct a22x_publish_scratch *scratch,
 struct a22x_publish_result *result);
/* Minimal diagnostic profile, no service-response promises. */
int a22x_diag_profile(const struct a22x_hs1 *md, struct a22x_runtime_cap caps[64]);
int a22x_diag_consys_profile(const struct a22x_hs1 *md, struct a22x_runtime_cap caps[64]);
#endif
