/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_CCB_TRANSACTION_H
#define A22X_CCB_TRANSACTION_H
#include "ccb.h"
#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stdbool.h>
#include <stdint.h>
typedef uint64_t u64;
#endif
#define CCB_BYTES 1280
#define CCB_MAP_BYTES 4096
/* No callback may access beyond [0,1280). Failed copies report valid prefix.
 * Single writer; caller supplies finalized publication ordering to readers. */
enum ccb_phase { CCB_NEW, CCB_INITIAL, CCB_PREWRITE, CCB_PREPUBLICATION,
                 CCB_POST_A, CCB_POST_B, CCB_STOPPED };
/* Guard observation is independent of whether a subsequent copy succeeds. */
struct ccb_guard {
 bool attempted, registers_valid;
 u64 ns;
 int error;
 u32 pending, busy;
};
enum ccb_rejection { CCB_REJECT_NONE, CCB_PREEXISTING_MD_GUARD };
/* Stable Linux errno -EUCLEAN, distinct from the structured reason above. */
#define CCB_PREIMAGE_ERRNO (-117)
struct ccb_sample {
 bool attempted;
 u8 data[CCB_BYTES];
 size_t valid;
 u64 ns;
 int error;
 u32 pending, busy;
 bool registers_valid;
};
struct ccb_ops {
 void *ctx;
 int (*guard_fn)(void *, enum ccb_phase, u32 *, u32 *, bool *);
 int (*read)(void *, void *, size_t, size_t *);
 int (*write)(void *, const void *, size_t, size_t *);
 void (*barrier_fn)(void *);
 u64 (*time)(void *);
};
struct ccb_transaction {
 bool attempted, write_started, finalized;
 enum ccb_phase phase, phase_before_stop;
 struct ccb_guard guards[5]; /* initial, prewrite, prepublication, after A/B */
 enum ccb_rejection rejection;
 unsigned int match_row, match_half, match_offset;
 u32 match_value;
 int error, post_error;
 unsigned int write_count, read_count;
 size_t write_bytes, read_bytes;
 struct ccb_sample before, readback, after[2];
 u8 image[CCB_BYTES];
};
struct ccb_geometry {
 unsigned int matches;
 u64 base, size, control, map_size, usable_end;
 bool no_map, system_ram_overlap;
};
int ccb_geometry_validate(const struct ccb_geometry *g);
int ccb_profile_validate(const void *hs1, size_t hs1_size,
                         const void *ap, size_t ap_size, size_t used);
int ccb_transaction_begin(struct ccb_transaction *, const struct ccb_ops *);
void ccb_transaction_stop(struct ccb_transaction *, const struct ccb_ops *);
/* CPU-only range primitive shared by evidence adapters and host tests. */
int ccb_evidence_range(bool finalized, size_t valid, long long offset,
                       size_t requested, size_t *available);
#endif
