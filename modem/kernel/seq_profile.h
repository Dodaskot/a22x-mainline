/* SPDX-License-Identifier: GPL-2.0-only */
/* Must precede the two independent native adapters. No concurrent mode. */
#ifndef A22X_SEQ_PROFILE_H
#define A22X_SEQ_PROFILE_H
static bool seq_peer_enable;
static bool seq_nr_allowed;
module_param(seq_peer_enable, bool, 0400);
static bool seq_sp_passed(void);
static int seq_publication_readback(void);
#endif
