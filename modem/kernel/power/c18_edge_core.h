// SPDX-License-Identifier: GPL-2.0-only
#ifndef A22X_C18_EDGE_CORE_H
#define A22X_C18_EDGE_CORE_H
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/types.h>
#else
#include <errno.h>
#include <stdbool.h>
#include <stdint.h>
typedef uint64_t u64;
#endif

/* Operational deadline with no delay. Known stock samples span 0.295–34.327 ms. */
#define C18_FORWARD_NS 35000000ULL
#define C18_MASK 0x300u
enum c18_stage {
    C18_DOMAIN_IN, C18_CLOCKS_IN, C18_TOP_IN, C18_FLIGHT1, C18_TOP_SET,
    C18_TOP_OFF, C18_RAILS, C18_TOP_PRE_ON, C18_TOP_CLEAR, C18_TOP_ON,
    C18_DOMAIN_ON, C18_FLIGHT0, C18_DOMAIN_OUT, C18_CLOCKS_OUT,
    C18_RB_DOMAIN, C18_RB_CLEAR, C18_RB_TOP, C18_RB_FLIGHT0, C18_RB_FINAL,
    C18_COUNT
};
struct c18_record {
    bool called;
    int rc;
    u64 begin, end, value[4];
};
struct c18_edge {
    struct c18_record event[C18_COUNT];
    bool submitted, touched, closed, rollback, restored, finished;
    int error, rollback_error, release_error;
};
struct c18_ops {
    u64 (*now)(void *ctx);
    int (*apply)(void *ctx, enum c18_stage stage, u64 value[4]);
};
int c18_begin(struct c18_edge *, const struct c18_ops *, void *);
int c18_forward_time(const struct c18_edge *, const struct c18_ops *, void *);
int c18_close(struct c18_edge *, const struct c18_ops *, void *);
void c18_cleanup(struct c18_edge *, const struct c18_ops *, void *);
#endif
