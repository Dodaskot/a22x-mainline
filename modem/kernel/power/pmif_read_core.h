/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_PMIF_READ_CORE_H
#define A22X_PMIF_READ_CORE_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stdint.h>
#include <stdbool.h>
typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
#endif
#define PMIF_ID_COUNT 4
#define PMIF_FIELD_COUNT 15
extern const u16 pmif_whitelist[PMIF_FIELD_COUNT];
struct pmif_io {
 void *ctx;
 u32 (*read32)(void *ctx, u32 offset);
 void (*write32)(void *ctx, u32 offset, u32 value);
 u64 (*now_us)(void *ctx);
 void (*delay)(void *ctx);
};
struct pmif_read_evidence {
 u32 admission[5]; /* INIT_DONE, INF_EN, ARB_EN, CMDISSUE_EN, channel STA */
 u32 command, final_state, raw_data;
 u32 polls;
 u64 begin_us, end_us;
 bool issued, data_valid, valid_clear, idle_after;
 int error;
};
int pmif_read_byte(const struct pmif_io *io, u16 address,
                   struct pmif_read_evidence *e);
struct pmif_write_evidence {
 u32 admission[5], command, write_data, final_state, polls;
 u64 begin_us, end_us;
 bool data_written, issued, idle_after;
 int error;
};
int pmif_write_saved_byte(const struct pmif_io *io, u16 address, u8 saved,
                          struct pmif_write_evidence *e);
#endif
