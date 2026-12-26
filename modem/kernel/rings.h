/* SPDX-License-Identifier: GPL-2.0-only */
/* The one table of the CCCI rings (vendor D25 sizes; LK allocates the area from them).
 *
 * The 16 normal rings lie one after the other from the start of the ring area. Each ring is
 *   a 32-byte head (two 0xee0000ee guards, RX read +8, RX write +12, RX size +16,
 *   TX read +20, TX write +24, TX size +28), its RX data, its TX data, two 0xff0000ff guards.
 * The 16 exception rings lie the same way in the exception area. Every ring position, size
 * and guard position used anywhere in the module comes from the macros below. Before any
 * ring is used, snapshot_counters() (stage "initial-rings") compares the RX and TX size of
 * every live ring head with this table and the end of the last ring with A22X_RING_USED;
 * post_scan() does the same after the start. A firmware with other sizes is refused there.
 *
 * Plain macros only, so that every C file and every PC test can take them. */
#ifndef A22X_RINGS_H
#define A22X_RINGS_H

#define A22X_RING_HEAD 32U	/* head before the RX data */
#define A22X_RING_GUARD 8U	/* two guard words after the TX data */
/* Whole ring with RX and TX data of these sizes. */
#define A22X_RING_SPAN(rx, tx) (A22X_RING_HEAD + A22X_RING_GUARD + (rx) + (tx))

/* Normal rings: RX and TX data sizes. */
#define A22X_R0_RX 0x14000U
#define A22X_R0_TX 0x20000U
#define A22X_R1_RX 0x14000U
#define A22X_R1_TX 0xa000U
#define A22X_R2_RX 0xa000U
#define A22X_R2_TX 0x2000U
#define A22X_R3_RX 0x14000U
#define A22X_R3_TX 0xa000U
#define A22X_R4_RX 0x5000U
#define A22X_R4_TX 0x5000U
#define A22X_R5_RX 0x5000U
#define A22X_R5_TX 0x5000U
#define A22X_R6_RX 0x10000U
#define A22X_R6_TX 0x10000U
#define A22X_R7_RX 0x0U
#define A22X_R7_TX 0x0U
#define A22X_R8_RX 0x2000U
#define A22X_R8_TX 0x2000U
#define A22X_R9_RX 0x0U
#define A22X_R9_TX 0x0U
#define A22X_R10_RX 0x0U
#define A22X_R10_TX 0x0U
#define A22X_R11_RX 0x0U
#define A22X_R11_TX 0x0U
#define A22X_R12_RX 0x0U
#define A22X_R12_TX 0x0U
#define A22X_R13_RX 0x0U
#define A22X_R13_TX 0x0U
#define A22X_R14_RX 0x0U
#define A22X_R14_TX 0x0U
#define A22X_R15_RX 0x0U
#define A22X_R15_TX 0x0U

/* Exception rings: RX and TX data sizes (RX and TX are equal in each). */
#define A22X_X0_RX 0x3000U
#define A22X_X0_TX 0x3000U
#define A22X_X1_RX 0x8000U
#define A22X_X1_TX 0x8000U
#define A22X_X2_RX 0x2000U
#define A22X_X2_TX 0x2000U
#define A22X_X3_RX 0x0U
#define A22X_X3_TX 0x0U
#define A22X_X4_RX 0x0U
#define A22X_X4_TX 0x0U
#define A22X_X5_RX 0x0U
#define A22X_X5_TX 0x0U
#define A22X_X6_RX 0x2000U
#define A22X_X6_TX 0x2000U
#define A22X_X7_RX 0x0U
#define A22X_X7_TX 0x0U
#define A22X_X8_RX 0x0U
#define A22X_X8_TX 0x0U
#define A22X_X9_RX 0x0U
#define A22X_X9_TX 0x0U
#define A22X_X10_RX 0x0U
#define A22X_X10_TX 0x0U
#define A22X_X11_RX 0x0U
#define A22X_X11_TX 0x0U
#define A22X_X12_RX 0x0U
#define A22X_X12_TX 0x0U
#define A22X_X13_RX 0x0U
#define A22X_X13_TX 0x0U
#define A22X_X14_RX 0x0U
#define A22X_X14_TX 0x0U
#define A22X_X15_RX 0x0U
#define A22X_X15_TX 0x0U

/* Ring i (a number, or a macro which gives one). */
#define A22X_RING_RX(i) A22X_RING_RX_(i)
#define A22X_RING_RX_(i) A22X_R##i##_RX
#define A22X_RING_TX(i) A22X_RING_TX_(i)
#define A22X_RING_TX_(i) A22X_R##i##_TX
#define A22X_XRING_RX(i) A22X_XRING_RX_(i)
#define A22X_XRING_RX_(i) A22X_X##i##_RX
#define A22X_XRING_TX(i) A22X_XRING_TX_(i)
#define A22X_XRING_TX_(i) A22X_X##i##_TX
/* Whole ring, and where its TX data and its end guards are, from the start of the ring. */
#define A22X_RING_SIZE(i) A22X_RING_SPAN(A22X_RING_RX(i), A22X_RING_TX(i))
#define A22X_RING_TX_AT(i) (A22X_RING_HEAD + A22X_RING_RX(i))
#define A22X_RING_TAIL_AT(i) (A22X_RING_HEAD + A22X_RING_RX(i) + A22X_RING_TX(i))
#define A22X_XRING_SIZE(i) A22X_RING_SPAN(A22X_XRING_RX(i), A22X_XRING_TX(i))
#define A22X_XRING_TX_AT(i) (A22X_RING_HEAD + A22X_XRING_RX(i))

/* Where each normal ring starts in the ring area: the sum of the rings before it. */
#define A22X_RING_OFF(i) A22X_RING_OFF_(i)
#define A22X_RING_OFF_(i) A22X_ROFF##i
#define A22X_ROFF0 0U
#define A22X_ROFF1 (A22X_ROFF0 + A22X_RING_SIZE(0))
#define A22X_ROFF2 (A22X_ROFF1 + A22X_RING_SIZE(1))
#define A22X_ROFF3 (A22X_ROFF2 + A22X_RING_SIZE(2))
#define A22X_ROFF4 (A22X_ROFF3 + A22X_RING_SIZE(3))
#define A22X_ROFF5 (A22X_ROFF4 + A22X_RING_SIZE(4))
#define A22X_ROFF6 (A22X_ROFF5 + A22X_RING_SIZE(5))
#define A22X_ROFF7 (A22X_ROFF6 + A22X_RING_SIZE(6))
#define A22X_ROFF8 (A22X_ROFF7 + A22X_RING_SIZE(7))
#define A22X_ROFF9 (A22X_ROFF8 + A22X_RING_SIZE(8))
#define A22X_ROFF10 (A22X_ROFF9 + A22X_RING_SIZE(9))
#define A22X_ROFF11 (A22X_ROFF10 + A22X_RING_SIZE(10))
#define A22X_ROFF12 (A22X_ROFF11 + A22X_RING_SIZE(11))
#define A22X_ROFF13 (A22X_ROFF12 + A22X_RING_SIZE(12))
#define A22X_ROFF14 (A22X_ROFF13 + A22X_RING_SIZE(13))
#define A22X_ROFF15 (A22X_ROFF14 + A22X_RING_SIZE(14))
/* End of the last normal ring: the part of the area the rings use. */
#define A22X_RING_USED (A22X_ROFF15 + A22X_RING_SIZE(15))
/* RX data of all normal rings together. */
#define A22X_RING_RX_TOTAL \
	(A22X_R0_RX + A22X_R1_RX + A22X_R2_RX + A22X_R3_RX + A22X_R4_RX + A22X_R5_RX + \
	 A22X_R6_RX + A22X_R7_RX + A22X_R8_RX + A22X_R9_RX + A22X_R10_RX + A22X_R11_RX + \
	 A22X_R12_RX + A22X_R13_RX + A22X_R14_RX + A22X_R15_RX)
/* End of the last exception ring (they lie one after the other the same way). */
#define A22X_XRING_USED \
	(A22X_XRING_SIZE(0) + A22X_XRING_SIZE(1) + A22X_XRING_SIZE(2) + A22X_XRING_SIZE(3) + \
	 A22X_XRING_SIZE(4) + A22X_XRING_SIZE(5) + A22X_XRING_SIZE(6) + A22X_XRING_SIZE(7) + \
	 A22X_XRING_SIZE(8) + A22X_XRING_SIZE(9) + A22X_XRING_SIZE(10) + A22X_XRING_SIZE(11) + \
	 A22X_XRING_SIZE(12) + A22X_XRING_SIZE(13) + A22X_XRING_SIZE(14) + A22X_XRING_SIZE(15))
/* The areas LK gives the normal and the exception rings (its carve-up, not the rings);
 * the rings must fit. */
#define A22X_RING_MAP 0xb4400U
#define A22X_XRING_MAP 0x1e400U
_Static_assert(A22X_RING_USED <= A22X_RING_MAP, "normal rings exceed their area");
_Static_assert(A22X_XRING_USED <= A22X_XRING_MAP, "exception rings exceed their area");
/* The largest normal ring: every whole-ring copy fits a buffer of this size. */
#define A22X_RING_MAX_SIZE A22X_RING_SIZE(0)

/* Which ring carries what. */
#define A22X_Q0_RING 0	/* control, system messages and call audio */
#define A22X_RPC_RING_NO 1	/* board requests and SIPC (queue 1) */
#define A22X_FS_RING 4	/* the modem's file requests */

/* Initialisers of the {rx, tx} tables. */
#define A22X_NORMAL_SIZES_INIT { \
	{A22X_R0_RX, A22X_R0_TX}, {A22X_R1_RX, A22X_R1_TX}, {A22X_R2_RX, A22X_R2_TX}, {A22X_R3_RX, A22X_R3_TX}, \
	{A22X_R4_RX, A22X_R4_TX}, {A22X_R5_RX, A22X_R5_TX}, {A22X_R6_RX, A22X_R6_TX}, {A22X_R7_RX, A22X_R7_TX}, \
	{A22X_R8_RX, A22X_R8_TX}, {A22X_R9_RX, A22X_R9_TX}, {A22X_R10_RX, A22X_R10_TX}, {A22X_R11_RX, A22X_R11_TX}, \
	{A22X_R12_RX, A22X_R12_TX}, {A22X_R13_RX, A22X_R13_TX}, {A22X_R14_RX, A22X_R14_TX}, {A22X_R15_RX, A22X_R15_TX} }
#define A22X_EXCEPTION_RX_INIT { \
	A22X_X0_RX, A22X_X1_RX, A22X_X2_RX, A22X_X3_RX, A22X_X4_RX, A22X_X5_RX, A22X_X6_RX, A22X_X7_RX, \
	A22X_X8_RX, A22X_X9_RX, A22X_X10_RX, A22X_X11_RX, A22X_X12_RX, A22X_X13_RX, A22X_X14_RX, A22X_X15_RX }
#endif
