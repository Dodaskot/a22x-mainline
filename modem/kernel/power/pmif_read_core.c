// SPDX-License-Identifier: GPL-2.0-only
#include "pmif_read_core.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#else
#include <errno.h>
#endif

/* Fixed MT6315 S3 identity and BUCK1/BUCK4 selector/enable words. */
const u16 pmif_whitelist[PMIF_FIELD_COUNT] = {
 0x0008, 0x0009, 0x000a, 0x000b,
 0x1440, 0x1449, 0x144a, 0x144f, 0x1450,
 0x1499, 0x149a, 0x149d, 0x1619, 0x161a, 0x161d
};

static u32 fsm(u32 value) { return (value >> 1) & 7; }

static int wait_state(const struct pmif_io *io, struct pmif_read_evidence *e,
                      u32 wanted)
{
 u64 start = io->now_us(io->ctx);
 /* Both elapsed-time and iteration caps; no unbounded transaction wait. */
 do {
  e->final_state = io->read32(io->ctx, 0x8a8);
  e->polls++;
  if (fsm(e->final_state) == wanted)
   return 0;
  if (io->now_us(io->ctx) - start >= 10000 || e->polls >= 10002)
   return -ETIMEDOUT;
  io->delay(io->ctx);
 } while (true);
}

int pmif_read_byte(const struct pmif_io *io, u16 address,
                   struct pmif_read_evidence *e)
{
 static const u32 admission_offsets[5] = {0, 0x24, 0x150, 0x3b8, 0x8a8};
 unsigned int i;
 bool allowed = false;
 int ret;

 if (!io || !e || !io->read32 || !io->write32 || !io->now_us || !io->delay)
  return -EINVAL;
 for (i = 0; i < PMIF_FIELD_COUNT; ++i)
  allowed |= address == pmif_whitelist[i];
 if (!allowed)
  return e->error = -EPERM;
 e->begin_us = io->now_us(io->ctx);
 for (i = 0; i < 5; ++i)
  e->admission[i] = io->read32(io->ctx, admission_offsets[i]);
 /* Stock MT6833 channel enable = BIT(swinf_ch_start4 + ap_swinf_no2).
  * Reject stale WFVLDCLR without clearing it: that is not our transaction. */
 if (!(e->admission[0] & 1) || !(e->admission[1] & (1u << 6)) ||
     !(e->admission[2] & (1u << 6)) || !(e->admission[3] & 1) ||
     fsm(e->admission[4]) != 0) {
  ret = -EBUSY;
  goto out;
 }
 /* EXT_REG_LONG read, write-bit29 clear, fixed SID3, byte-count0 (one byte).
  * These are controller command writes, never SPMI target register writes. */
 e->command = 0xc3000000u | address;
 e->issued = true;
 io->write32(io->ctx, 0x880, e->command);
 ret = wait_state(io, e, 6);
 if (ret)
  goto out; /* Unknown completion: no recovery/valid-clear write. */
 e->raw_data = io->read32(io->ctx, 0x894);
 e->data_valid = true;
 io->write32(io->ctx, 0x8a4, 1);
 e->valid_clear = true;
 ret = wait_state(io, e, 0);
 e->idle_after = !ret;
out:
 e->end_us = io->now_us(io->ctx);
 e->error = ret;
 return ret;
}
