// SPDX-License-Identifier: GPL-2.0-only
#include "ccb.h"
#include "ccb_gear.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif

/* The rows of gear 4 (ccb_gear.h). Four sizes only; this is not the padded
 * 24-byte kernel config ABI. */
#define CCB_ROW_(dl_page, dl_bytes, ul_page, ul_bytes) {dl_page, dl_bytes, ul_page, ul_bytes},
static const struct ccb_sizes {
    u32 dl_page, dl_bytes, ul_page, ul_bytes;
} config[A22X_CCB_ROWS] = {
    A22X_CCB_GEAR4_TABLE(CCB_ROW_)
};
#undef CCB_ROW_

static void put_le32(u8 *p, u32 v)
{
    p[0] = (u8)v;
    p[1] = (u8)(v >> 8);
    p[2] = (u8)(v >> 16);
    p[3] = (u8)(v >> 24);
}

int a22x_ccb_control_image(void *out, size_t size)
{
    u8 *p = out;
    unsigned int i;
    if (!out || size != A22X_CCB_CONTROL_SIZE)
        return -EINVAL;
    memset(p, 0, A22X_CCB_CONTROL_SIZE);
    for (i = 0; i < A22X_CCB_ROWS; ++i, p += 64) {
        put_le32(p + 0x14, config[i].dl_page);
        put_le32(p + 0x18, config[i].dl_bytes);
        put_le32(p + 0x1c, 0xeeff0011);
        put_le32(p + 0x34, config[i].ul_page);
        put_le32(p + 0x38, config[i].ul_bytes);
        put_le32(p + 0x3c, 0xeeff0011);
    }
    return 0;
}

int a22x_diag_ccb_profile(const struct a22x_hs1 *md,
                         struct a22x_runtime_cap caps[64])
{
    unsigned int i, j;
    if (!md || !caps)
        return -EINVAL;
    if (!a22x_mem.valid)
        return -ENODATA;
    for (i = 15; i <= 16; ++i)
        if (md->support[i] < 2 || md->support[i] > 4 || md->version[i])
            return -EOPNOTSUPP;
    for (i = 15; i <= 16; ++i) {
        if (caps[i].support != 1 || caps[i].version || caps[i].size)
            return -EALREADY;
        for (j = 0; j < A22X_RUNTIME_PAYLOAD_MAX; ++j)
            if (caps[i].payload[j])
                return -EALREADY;
    }
    /* All failure paths precede the first write. Zero tails were validated. */
    caps[15].support = 2;
    caps[15].size = 16;
    put_le32(caps[15].payload, a22x_mem.ccb_ctrl_md);
    put_le32(caps[15].payload + 4, a22x_mem.ccb_ctrl_size);
    put_le32(caps[15].payload + 8, a22x_mem.ccb_data_md);
    put_le32(caps[15].payload + 12, A22X_CCB_DATA_BYTES);
    caps[16].support = 2;
    caps[16].size = 8;
    put_le32(caps[16].payload, a22x_mem.dhl_raw_md);
    put_le32(caps[16].payload + 4, a22x_mem.dhl_raw_size);
    return 0;
}
