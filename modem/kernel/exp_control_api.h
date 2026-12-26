/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_EXP_CONTROL_API_H
#define A22X_EXP_CONTROL_API_H
#include "xc_post.h"
#define XC_BUDGET_NS 250000000ULL
struct a22x_exp_control_event {
 u32 offset,before,value,after,attempted;
 int error;
 u64 begin_ns,end_ns;
};
/* CPU-owned record, never a userspace wire layout. */
struct a22x_exp_control_v4_result {
 u32 schema,attempted,generation,resource_valid,source_checked;
 u32 pre_read_complete,pre_equal,entries,write_attempts,readbacks;
 u32 post_attempted,post_copies,double_equal,words_match;
 u32 unrelated_unchanged,finished;
 u32 post_owner_valid;
 int error;
 u64 begin_ns,end_ns;
 struct xc_packet packet;
 struct a22x_exp_control_event events[XC_WORDS];
 struct xp_post post[2];
 u8 before[XC_BYTES],after[2][XC_BYTES];
};
int a22x_smem_exp_control_v4(const void *,size_t,int(*)(void *),void *,struct a22x_exp_control_v4_result *);
int a22x_ccci_prep_exp_control_v4(const void *,size_t,int(*)(void *),void *,struct a22x_exp_control_v4_result *);
int a22x_ccci_cycle_exp_control_v4(u32,const void *,size_t,int(*)(void *),void *,struct a22x_exp_control_v4_result *);
#endif
