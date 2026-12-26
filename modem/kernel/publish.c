// SPDX-License-Identifier: GPL-2.0-only
#include "publish.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif
static void put32(u8 *p, u32 v)
{ p[0] = v; p[1] = v >> 8; p[2] = v >> 16; p[3] = v >> 24; }
int a22x_diag_profile(const struct a22x_hs1 *md, struct a22x_runtime_cap caps[64])
{
 static const unsigned int enabled[] = {0, 1, 2, 8, 27, 28, 36};
 unsigned int i;
 if (!md || !caps) return -EINVAL;
 if (!a22x_mem.valid) return -ENODATA;
 for (i = 0; i < sizeof(enabled)/sizeof(enabled[0]); i++)
  if (md->support[enabled[i]] < 2 || md->support[enabled[i]] > 4 ||
      md->version[enabled[i]]) return -EOPNOTSUPP;
 memset(caps, 0, 64 * sizeof(*caps));
 for (i = 0; i < 64; i++) caps[i].support = 1;
 for (i = 0; i < sizeof(enabled)/sizeof(enabled[0]); i++) caps[enabled[i]].support = 2;
 /* NORMAL_BOOT_ID=0, MODE_IDLE=0, no wait; four boot words all zero. */
 caps[0].size = 16;
 /* T01: Samsung MISC_INFO_GPS_COCLOCK is unconditional v0 metadata.
  * ccci_modem.c emits its zero-initialized four-word misc element without
  * calling a GPS/clock service. This does not claim a running GPS consumer
  * or change a clock register. All other capability records stay baseline. */
 caps[8].size = 16;
 caps[1].size = 8;
 put32(caps[1].payload, a22x_mem.exc_md); put32(caps[1].payload + 4, a22x_mem.exc_size);
 caps[2].size = 8;
 /* Vendor shrinks normal ccism->size to used bytes after ring init. */
 put32(caps[2].payload, a22x_mem.rings_md); put32(caps[2].payload + 4, a22x_mem.rings_used_size);
 /* D48: LK cached id32 is volatile RAM, prepared/readback by D25.
  * MT6297 vendor MUST_SUPPORT NVRAM_CACHE_SHARE_MEMORY. */
 caps[36].size = 8;
 put32(caps[36].payload, a22x_mem.nvram_cache_md); put32(caps[36].payload + 4, a22x_mem.nvram_cache_size);
 caps[28].size = 8;
 put32(caps[28].payload, a22x_mem.exp_rings_md); put32(caps[28].payload + 4, a22x_mem.exp_rings_size);
 return 0;
}
int a22x_publish_runtime(const struct a22x_publish_io *io, const void *ap,
 const void *reply, struct a22x_publish_scratch *s, struct a22x_publish_result *r)
{
 int ret;
 if (!io || !ap || !reply || !s || !r || !io->read || !io->write ||
     !io->copy_from || !io->copy_to || !io->order || !io->fault) return -EINVAL;
 memset(r, 0, sizeof(*r));
 ret = io->fault(io->ctx);
 if (ret) return ret;
 if (io->read(io->ctx, A22X_CCIF, 0x10) != 0x8000 ||
     io->read(io->ctx, A22X_CCIF, 4)) return -EBUSY;
 io->copy_from(io->ctx, A22X_CCIF, 0x100, s->sram, 512);
 io->copy_from(io->ctx, A22X_RUNTIME, 2048, s->mdhalf, 2048);
 r->started = 1;
 io->copy_to(io->ctx, A22X_RUNTIME, 0, ap, 2048);
 io->order(io->ctx);
 io->copy_from(io->ctx, A22X_RUNTIME, 0, s->check, 2048);
 if (memcmp(s->check, ap, 2048)) return -EIO;
 io->copy_to(io->ctx, A22X_CCIF, 0x1f0, reply, 172);
 io->order(io->ctx);
 io->copy_from(io->ctx, A22X_CCIF, 0x100, s->check, 512);
 if (memcmp(s->check, s->sram, 240) || memcmp(s->check + 240, reply, 172) ||
     memcmp(s->check + 412, s->sram + 412, 100)) return -EIO;
 io->copy_from(io->ctx, A22X_RUNTIME, 2048, s->check, 2048);
 if (memcmp(s->check, s->mdhalf, 2048)) return -EIO;
 ret = io->fault(io->ctx);
 if (ret) return ret;
 if (io->read(io->ctx, A22X_CCIF, 0x10) != 0x8000 ||
     io->read(io->ctx, A22X_CCIF, 4)) return -EBUSY;
 r->verified = 1;
 /* Only observed HS1 bit. Other channels are never cleared indiscriminately. */
 io->write(io->ctx, A22X_CCIF, 0x14, 0x8000);
 r->acked = 1;
 io->order(io->ctx);
 if (io->read(io->ctx, A22X_CCIF, 0x10) || io->read(io->ctx, A22X_CCIF, 4))
  return -EBUSY;
 ret = io->fault(io->ctx);
 if (ret) return ret;
 io->order(io->ctx);
 io->write(io->ctx, A22X_CCIF, 4, 0x8000);
 io->write(io->ctx, A22X_CCIF, 0x0c, 15);
 r->triggered = 1;
 return 0;
}
