/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_LK_LAYOUT_H
#define A22X_LK_LAYOUT_H
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stdbool.h>
#include <stdint.h>
typedef uint32_t u32;
typedef uint64_t u64;
#endif

/* Memory layout derived from bootloader (LK) tags and /reserved-memory. */
struct a22x_mem_layout {
 bool valid;
 u32 nc_ap_base, nc_md_base, nc_usable, nc_total;
 u32 nc_secure_ap, nc_secure_md, nc_secure_size;
 u32 wifi_proxy_md, wifi_proxy_size;
 u32 first_off;
 u32 exc_md, exc_ap, exc_size;
 u32 debug_mdss_md;
 u32 runtime_md, runtime_ap;
 u32 ccism_md, ccism_ap, ccism_size;
 u32 ccb_ctrl_md, ccb_ctrl_ap, ccb_ctrl_size;
 u32 netd_md, netd_size;
 u32 usb_md, usb_size;
 u32 audio_md, audio_size;
 u32 rings_md, rings_ap, rings_map_size, rings_used_size;
 u32 exp_rings_md, exp_rings_ap, exp_rings_size;
 u32 bigdata_md, bigdata_size;
 u32 ipca_bigdata_md, ipca_bigdata_size;
 u32 cached_ap, cached_size, cached_md;
 u32 consys_md, consys_size;
 u32 nvram_cache_md, nvram_cache_size;
 u32 ccb_data_md, ccb_data_ap, ccb_data_size;
 u32 dhl_raw_md, dhl_raw_size;
 u32 usip_md, usip_size;
 u32 md_img_base, md_img_size;
};

extern struct a22x_mem_layout a22x_mem;
#endif
