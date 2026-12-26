/* SPDX-License-Identifier: GPL-2.0-only */ /* Included in the existing fixed-selector owner, under operation_lock. */
static struct c18_edge edge;
static struct regmap *c18_top_map;
static bool c18_edge;
module_param(c18_edge, bool, 0400);
MODULE_PARM_DESC(c18_edge, "Require a single parked MT6833 flight/TOP pulse around restore 1");
static const char * const c18_names[] = {
    "domain_in", "clocks_in", "top_in", "flight1", "top_set", "top_off",
    "rails", "top_pre_on", "top_clear", "top_on", "domain_on", "flight0",
    "domain_out", "clocks_out", "rb_domain", "rb_clear", "rb_top",
    "rb_flight0", "rb_final",
};
static_assert(ARRAY_SIZE(c18_names) == C18_COUNT);

static int c18_map_top(void)
{
    struct device_node *np;
    struct resource res;
    int rc;

    np = of_find_compatible_node(NULL, NULL, "mediatek,mt6833-topckgen");
    if (!np)
        return -ENODEV;
    rc = of_address_to_resource(np, 0, &res);
    if (!rc && (res.start != 0x10000000 || resource_size(&res) != 0x1000))
        rc = -ENODEV;
    if (!rc) {
        c18_top_map = syscon_node_to_regmap(np);
        rc = PTR_ERR_OR_ZERO(c18_top_map);
    }
    of_node_put(np);
    return rc;
}

static int c18_clock_mask(u64 value[4])
{
    static const char * const expected[] = {
        "infra-ccif-ap", "infra-ccif-md", "infra-ccif1-ap", "infra-ccif1-md",
        "infra-ccif2-ap", "infra-ccif2-md", "infra-ccif4-md", "infra-ccif5-md"
    };
    struct device_node *np = of_find_compatible_node(NULL, NULL, "mediatek,mddriver");
    unsigned int i;
    int rc = -ENODEV;

    if (!np)
        return rc;
    if (of_device_is_available(np) ||
        of_count_phandle_with_args(np, "clocks", "#clock-cells") != 11)
        goto out;
    for (i = 0; i < ARRAY_SIZE(expected); i++) {
        struct clk *clk;
        const char *name;

        rc = of_property_read_string_index(np, "clock-names", i + 3, &name);
        if (rc)
            goto out;
        if (strcmp(expected[i], name)) {
            rc = -EINVAL;
            goto out;
        }
        clk = of_clk_get(np, i + 3);
        if (IS_ERR(clk)) {
            rc = PTR_ERR(clk);
            goto out;
        }
        if (__clk_is_enabled(clk))
            value[0] |= BIT(i);
        value[1] |= BIT(i);
        clk_put(clk);
    }
    rc = value[0] == 255 ? 0 : -EHOSTDOWN;
out:
    of_node_put(np);
    return rc;
}

static int c18_off_state(struct restore_context *ctx, u64 value[4])
{
    static const u32 offset[] = { 0x16c, 0x300, 0x398, 8 };
    unsigned int i, word;
    int rc;

    if (!ctx->epoch->gate.acquired || ctx->epoch->gate.released ||
        !ctx->epoch->gate.rpm_disabled || !ctx->owner.owner || !ctx->owner.spm)
        return -EACCES;
    for (i = 0; i < ARRAY_SIZE(offset); i++) {
        rc = regmap_read(ctx->owner.spm, offset[i], &word);
        if (rc)
            return rc;
        value[i] = word;
    }
    if ((value[0] & 1) || value[1] != 8 || (value[2] & 3) != 3 ||
        !(value[3] & BIT(21)))
        return -EHOSTDOWN;
    return 0;
}

static u64 c18_now(void *unused)
{
    return ktime_get_ns();
}

static int c18_apply(void *opaque, enum c18_stage stage, u64 value[4])
{
    struct restore_context *ctx = opaque;
    struct restore_epoch *rail = ctx->epoch;
    struct arm_smccc_res res;
    unsigned int top;
    int rc;

    if (atomic_read(&runtime_present) || atomic_read(&first_seen))
        return -EBUSY;
    switch (stage) {
    case C18_CLOCKS_IN:
    case C18_CLOCKS_OUT:
        return c18_clock_mask(value);
    case C18_DOMAIN_IN:
    case C18_DOMAIN_ON:
    case C18_DOMAIN_OUT:
    case C18_RB_DOMAIN:
    case C18_RB_FINAL:
        return c18_off_state(ctx, value);
    case C18_TOP_IN:
        rc = c18_map_top();
        if (rc)
            return rc;
        fallthrough;
    case C18_TOP_OFF:
    case C18_TOP_PRE_ON:
    case C18_TOP_ON:
    case C18_RB_TOP:
        rc = regmap_read(c18_top_map, 0, &top);
        if (rc)
            return rc;
        value[0] = top;
        return top == ((stage == C18_TOP_OFF || stage == C18_TOP_PRE_ON) ?
                       C18_MASK : 0) ? 0 : -ESTALE;
    case C18_TOP_SET:
    case C18_TOP_CLEAR:
    case C18_RB_CLEAR:
        value[0] = C18_MASK;
        value[1] = stage == C18_TOP_SET ? C18_MASK : 0;
        return regmap_update_bits(c18_top_map, 0, C18_MASK, value[1]);
    case C18_FLIGHT1:
    case C18_FLIGHT0:
    case C18_RB_FLIGHT0:
        arm_smccc_smc(0xc2000505, 7, stage == C18_FLIGHT1, 0, 0, 0, 0, 0, &res);
        value[0] = res.a0; value[1] = res.a1;
        value[2] = res.a2; value[3] = res.a3;
        return res.a0 || res.a1 || res.a2 || res.a3 ? -EIO : 0;
    case C18_RAILS:
        if (!rail->vpu_write_attempted || rail->vpu_write_error || !rail->vpu_after.complete ||
            !rail->after.complete)
            return -ENODATA;
        value[0] = rail->readbacks[0].raw_data & 255;
        value[1] = rail->readbacks[1].raw_data & 255;
        value[2] = rail->vpu_after.rg & 0x7f;
        return value[0] == saved_buck4 && value[1] == saved_buck1 &&
               value[2] == saved_vpu ? 0 : -EIO;
    default:
        return -EINVAL;
    }
}
static const struct c18_ops c18_ops = { .now = c18_now, .apply = c18_apply };

static int c18_status_show(struct seq_file *seq, void *unused)
{
    unsigned int i;
    mutex_lock(&operation_lock);
    seq_printf(seq, "format=A22X_C18_EDGE_V1\nenabled=%u\nepoch_count=%u\n", c18_edge, order_state.attempts);
    seq_printf(seq, "submitted=%u\ntouched=%u\nclosed=%u\nrollback=%u\nrestored=%u\nfinished=%u\n",
               edge.submitted, edge.touched, edge.closed, edge.rollback, edge.restored, edge.finished);
    seq_printf(seq, "error=%d\nrollback_error=%d\nrelease_error=%d\n", edge.error, edge.rollback_error, edge.release_error);
    seq_printf(seq, "forward_limit_ns=%llu\n", C18_FORWARD_NS);
    for (i = 0; i < C18_COUNT; i++) {
        const struct c18_record *e = &edge.event[i];
        seq_printf(seq, "%s=%u,%d,%llu,%llu,%llu,%llu,%llu,%llu\n", c18_names[i],
                   e->called, e->rc, e->begin, e->end, e->value[0], e->value[1],
                   e->value[2], e->value[3]);
    }
    mutex_unlock(&operation_lock);
    return 0;
}
DEFINE_SHOW_ATTRIBUTE(c18_status);
