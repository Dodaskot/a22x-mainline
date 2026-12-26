// SPDX-License-Identifier: GPL-2.0-only
#include "publish.h"
#include "t01b_profile.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#else
#include <errno.h>
#endif
struct a22x_t01b_row a22x_t01b_rows[A22X_T01B_ROWS] = {
 {5, 4, {0, 0, 0, 0}},			/* MISC_INFO_HIF_DMA_REMAP */
 {6, 4, {0, 0, 0, 0}},			/* MISC_INFO_RTC_32K_LESS */
 {9, 4, {0, 0x79, 0, 0}},		/* MISC_INFO_SBP_ID: SBP 0, RAT 0x79 */
 {12, 4, {0, 0, 0, 0}},			/* MISC_INFO_C2K */
 {13, 2, {0, 0}},			/* MD_IMAGE_START_MEMORY: set at load from the bootloader tags */
 {19, 4, {0, 0, 0, 0}},			/* EE_AFTER_EPOF */
 {25, 2, {0, 0}},			/* LWA_SHARE_MEMORY, empty */
 {32, 1, {0}},				/* MD_MTEE_SHARE_MEMORY_ENABLE = 0 */
 {37, 2, {0, 0}},			/* SECURITY_SHARE_MEMORY, size 0 */
 {48, 1, {0}},				/* AP_DEBUG_LEVEL = 0 */
 /* T01C: remaining static Android rows that only name LK-reserved smem
  * regions or a constant; addresses/sizes are filled at load from LK tags. */
 {17, 2, {0, 0}},			/* DT_NETD_SHARE_MEMORY */
 {18, 2, {0, 0}},			/* DT_USB_SHARE_MEMORY */
 {20, 1, {0x00000df0U}},		/* AP_CCMNI_MTU 3568 */
 {26, 2, {0, 0}},			/* AUDIO_RAW_SHARE_MEMORY */
 {31, 2, {0, 0}},			/* MD_USIP_SHARE_MEMORY */
 {35, 2, {0, 0}},			/* MD_WIFI_PROXY_SHARE_MEMORY */
 {46, 2, {0, 0}},			/* CCCI_MD_BIGDATA_SHARE_MEMORY */
 {47, 2, {0, 0}},			/* CCCI_MD_IPCA_BIGDATA_SHARE_MEMORY */
};
static void t01b_put32(u8 *p, u32 v)
{ p[0] = (u8)v; p[1] = (u8)(v >> 8); p[2] = (u8)(v >> 16); p[3] = (u8)(v >> 24); }
int a22x_diag_t01b_profile(const struct a22x_hs1 *md, struct a22x_runtime_cap caps[64])
{
 unsigned int i, j;
 if (!md || !caps) return -EINVAL;
 if (!a22x_mem.valid) return -ENODATA;
 if (caps[0].support != 2 || caps[0].size != 16) return -EPROTO;
 for (j = 0; j < 16; j++) if (caps[0].payload[j]) return -EALREADY;
 for (i = 0; i < A22X_T01B_ROWS; i++) {
  const struct a22x_t01b_row *r = &a22x_t01b_rows[i];
  const struct a22x_runtime_cap *c = &caps[r->id];
  if (md->support[r->id] < 2 || md->support[r->id] > 4 || md->version[r->id]) return -EOPNOTSUPP;
  if (c->support != 1 || c->version || c->size) return -EALREADY;
  for (j = 0; j < A22X_RUNTIME_PAYLOAD_MAX; j++) if (c->payload[j]) return -EALREADY;
 }
 /* All failure paths precede the first write. */
 t01b_put32(caps[0].payload + 4, A22X_T01B_BOOT_WORD1);
 for (i = 0; i < A22X_T01B_ROWS; i++) {
  const struct a22x_t01b_row *r = &a22x_t01b_rows[i];
  struct a22x_runtime_cap *c = &caps[r->id];
  c->support = 2; c->size = (u16)(4U * r->words);
  for (j = 0; j < r->words; j++) t01b_put32(c->payload + 4 * j, r->payload[j]);
 }
 return 0;
}
