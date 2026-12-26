// SPDX-License-Identifier: GPL-2.0-only
#include "c18_edge_core.h"

static int event(struct c18_edge *edge, const struct c18_ops *ops, void *ctx,
                 enum c18_stage stage)
{
    struct c18_record *e = &edge->event[stage];

    if (e->called)
        return -EALREADY;
    e->called = true;
    e->begin = ops->now(ctx);
    e->rc = ops->apply(ctx, stage, e->value);
    e->end = ops->now(ctx);
    return e->rc;
}

int c18_forward_time(const struct c18_edge *e, const struct c18_ops *ops, void *ctx)
{
    if (e->touched && !e->closed &&
        ops->now(ctx) - e->event[C18_FLIGHT1].begin > C18_FORWARD_NS)
        return -ETIMEDOUT;
    return 0;
}

static int forward(struct c18_edge *e, const struct c18_ops *ops, void *ctx,
                   enum c18_stage stage)
{
    int rc;

    rc = c18_forward_time(e, ops, ctx);
    if (rc)
        return rc;
    if (stage == C18_FLIGHT1)
        e->touched = true;
    rc = event(e, ops, ctx, stage);
    if (!rc)
        rc = c18_forward_time(e, ops, ctx);
    return rc;
}

int c18_begin(struct c18_edge *e, const struct c18_ops *ops, void *ctx)
{
    enum c18_stage stage;
    int rc;

    if (e->submitted)
        return -EALREADY;
    e->submitted = true;
    for (stage = C18_DOMAIN_IN; stage <= C18_TOP_OFF; stage++) {
        rc = forward(e, ops, ctx, stage);
        if (rc)
            return rc;
    }
    return 0;
}

int c18_close(struct c18_edge *e, const struct c18_ops *ops, void *ctx)
{
    enum c18_stage stage;
    int rc;

    if (!e->touched || !e->event[C18_TOP_OFF].called || e->closed)
        return -EINVAL;
    for (stage = C18_RAILS; stage <= C18_CLOCKS_OUT; stage++) {
        rc = forward(e, ops, ctx, stage);
        /* Preserve a known ON even if its elapsed-time check fails. */
        if (stage == C18_FLIGHT0 && e->event[stage].called && !e->event[stage].rc)
            e->closed = true;
        if (rc)
            return rc;
    }
    return 0;
}

void c18_cleanup(struct c18_edge *e, const struct c18_ops *ops, void *ctx)
{
    enum c18_stage stage;
    int rc;

    if (!e->touched || e->closed || e->rollback)
        return;
    e->rollback = true;
    /* Unknown owner/domain state prohibits any further functional access. */
    e->rollback_error = event(e, ops, ctx, C18_RB_DOMAIN);
    if (e->rollback_error)
        return;
    for (stage = C18_RB_CLEAR; stage <= C18_RB_FINAL; stage++) {
        if (stage == C18_RB_FLIGHT0 && e->event[C18_RB_TOP].rc)
            continue;
        rc = event(e, ops, ctx, stage);
        if (rc && !e->rollback_error)
            e->rollback_error = rc;
    }
    e->restored = !e->rollback_error;
}
