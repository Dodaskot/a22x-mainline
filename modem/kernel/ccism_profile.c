// SPDX-License-Identifier: GPL-2.0-only
/* T03: the Android CCISM_SHARE_MEMORY descriptor (ID14): MUST_SUPPORT, v0,
 * 8 bytes: MD view 0x400bd000, 0x8000 bytes. This is the LK NC-smem CCISM_SCP
 * region (AP 0x8e0bd000), which precedes the CCB control page. Declaring it
 * creates the obligation served by ccism0: answer the modem ACK by clearing
 * the region and by the APCCCI SHM_INIT towards a retained SCP owner. */
#include "publish.h"
#include "ccism_profile.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#else
#include <errno.h>
#endif
int a22x_diag_ccism_profile(const struct a22x_hs1 *md, struct a22x_runtime_cap caps[64])
{
 struct a22x_runtime_cap *c;
 unsigned int j;
 if (!md || !caps) return -EINVAL;
 if (!a22x_mem.valid) return -ENODATA;
 if (md->support[14] < 2 || md->support[14] > 4 || md->version[14]) return -EOPNOTSUPP;
 c = &caps[14];
 if (c->support != 1 || c->version || c->size) return -EALREADY;
 for (j = 0; j < A22X_RUNTIME_PAYLOAD_MAX; j++)
  if (c->payload[j]) return -EALREADY;
 /* All failure paths precede the first write. */
 c->support = 2;
 c->size = 8;
 c->payload[0] = (u8)A22X_CCISM_MD_BASE; c->payload[1] = (u8)(A22X_CCISM_MD_BASE >> 8);
 c->payload[2] = (u8)(A22X_CCISM_MD_BASE >> 16); c->payload[3] = (u8)(A22X_CCISM_MD_BASE >> 24);
 c->payload[4] = (u8)A22X_CCISM_BYTES; c->payload[5] = (u8)(A22X_CCISM_BYTES >> 8);
 c->payload[6] = (u8)(A22X_CCISM_BYTES >> 16); c->payload[7] = (u8)(A22X_CCISM_BYTES >> 24);
 return 0;
}
