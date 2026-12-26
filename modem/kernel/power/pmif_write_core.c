// SPDX-License-Identifier: GPL-2.0-only
#include "pmif_read_core.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#else
#include <errno.h>
#endif

/* Only the two full-byte stock saved-selector restore destinations. */
int pmif_write_saved_byte(const struct pmif_io *io, u16 address, u8 saved,
                          struct pmif_write_evidence *e)
{
 static const u32 offsets[5] = {0, 0x24, 0x150, 0x3b8, 0x8a8};
 unsigned int i;
 u64 start;
 int ret;
 if (!io || !e || !io->read32 || !io->write32 || !io->now_us || !io->delay)
  return -EINVAL;
 if (address != 0x144f && address != 0x1449)
  return e->error = -EPERM;
 /* Experiment admission follows stock saved selector range, not arbitrary data. */
 if (saved < 0x30 || saved > 0xbf)
  return e->error = -ERANGE;
 e->begin_us = io->now_us(io->ctx);
 for (i = 0; i < 5; ++i)
  e->admission[i] = io->read32(io->ctx, offsets[i]);
 if (!(e->admission[0] & 1) || !(e->admission[1] & 64) ||
     !(e->admission[2] & 64) || !(e->admission[3] & 1) ||
     ((e->admission[4] >> 1) & 7)) {
  ret = -EBUSY;
  goto out;
 }
 e->write_data = saved;
 io->write32(io->ctx, 0x884, saved);
 e->data_written = true;
 e->command = 0xe3000000u | address;
 e->issued = true;
 io->write32(io->ctx, 0x880, e->command);
 /* Stock returns after issue; bounded IDLE + subsequent target RG readback
  * are stronger completion evidence. Fast writes need not expose BUSY.
  * Never VLDCLR a write, never recover/clear a stale channel here. */
 start = io->now_us(io->ctx);
 do {
  e->final_state = io->read32(io->ctx, 0x8a8);
  e->polls++;
  if (((e->final_state >> 1) & 7) == 0) {
   e->idle_after = true;
   ret = 0;
   goto out;
  }
  if (io->now_us(io->ctx) - start >= 10000 || e->polls >= 10002) {
   ret = -ETIMEDOUT;
   goto out;
  }
  io->delay(io->ctx);
 } while (true);
out:
 e->end_us = io->now_us(io->ctx);
 e->error = ret;
 return ret;
}
