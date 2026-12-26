/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_EXP_RESET_API_H
#define A22X_EXP_RESET_API_H
#include "rings.h"
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stddef.h>
#include <stdint.h>
typedef uint32_t u32;
typedef uint64_t u64;
typedef unsigned char u8;
#endif
#define ER_BYTES A22X_XRING_MAP
#define ER_WORDS 64U
#define ER_BUDGET_NS 250000000ULL
struct a22x_exp_reset_event {
 u32 offset,before,after,attempted;
 int error;
 u64 begin_ns,end_ns;
};
/* CPU-owned result. Not a userspace wire layout. Every attempted write is
 * recorded before its effect; the original fresh image and two post images
 * remain available even when the operation returns a known partial error.
 */
struct a22x_exp_reset_result {
 u32 schema,attempted,generation,resource_valid,geometry_checked;
 u32 pre_read_complete,pre_equal,entries,write_attempts,readbacks;
 u32 post_attempted,post_copies,double_equal,all_cursors_zero;
 u32 payload_unchanged,finished;
 int error;
 u64 begin_ns,end_ns;
 struct a22x_exp_reset_event events[ER_WORDS];
 u8 before[ER_BYTES],after[2][ER_BYTES];
};
int a22x_smem_exp_reset(const void *,size_t,int (*)(void *),void *,
                      struct a22x_exp_reset_result *);
int a22x_ccci_prep_exp_reset(const void *,size_t,int (*)(void *),void *,
                           struct a22x_exp_reset_result *);
int a22x_ccci_cycle_exp_reset(u32,const void *,size_t,int (*)(void *),void *,
                            struct a22x_exp_reset_result *);
#endif
