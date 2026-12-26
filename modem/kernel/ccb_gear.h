/* SPDX-License-Identifier: GPL-2.0-only */
/* The CCB transfer table (W12 item 7, n102). The bootloader names the gear in the tag
 * ccb_gear_id; the rows of a gear are part of the vendor driver, not of the tags. The
 * module has the rows of gear 4 only, so lktags.inc refuses the layout (failed check
 * 0x40) when the tag names another gear or is missing.
 * Rows: control-init-20.json order, DHL rows 0..17, MD_MONITOR 18, META 19;
 * {downlink page, downlink bytes, uplink page, uplink bytes}. */
#ifndef A22X_CCB_GEAR_H
#define A22X_CCB_GEAR_H
#define A22X_CCB_GEAR 4U
#define A22X_CCB_ROWS 20U
#define A22X_CCB_GEAR4_TABLE(X) \
 X(1024, 32768, 1024, 32768) \
 X(20480, 122880, 128, 128) \
 X(512, 36864, 1024, 32768) \
 X(512, 32768, 128, 128) \
 X(512, 32768, 128, 128) \
 X(512, 131072, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 128, 128, 128) \
 X(128, 640, 128, 128) \
 X(512, 16384, 1024, 16384) \
 X(66560, 532480, 66560, 532480)
#define A22X_CCB_ROW_BYTES_(dl_page, dl_bytes, ul_page, ul_bytes) + (dl_bytes) + (ul_bytes)
#define A22X_CCB_ROW_COUNT_(dl_page, dl_bytes, ul_page, ul_bytes) + 1
/* All buffers of the gear: what capability 15 tells the modem as the size of the CCB data. */
#define A22X_CCB_DATA_BYTES (0U A22X_CCB_GEAR4_TABLE(A22X_CCB_ROW_BYTES_))
_Static_assert((0 A22X_CCB_GEAR4_TABLE(A22X_CCB_ROW_COUNT_)) == A22X_CCB_ROWS, "CCB gear 4 has 20 rows");
#endif
