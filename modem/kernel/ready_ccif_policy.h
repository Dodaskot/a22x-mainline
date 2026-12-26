/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_READY_CCIF_POLICY_H
#define A22X_READY_CCIF_POLICY_H
/* Default retains all historical guards. Native READY supplies the only
 * alternate policy: source-qualified CCB bit7 for this claimed READY event.
 * Never filter raw register reads, rewrite pending, or acknowledge bit7 here. */
#ifndef A22X_READY_CCIF_MASK
#define A22X_READY_CCIF_MASK() 0x17fU
#endif
#endif
