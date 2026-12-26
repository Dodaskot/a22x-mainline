/* SPDX-License-Identifier: GPL-2.0-only */
/* Register blocks of the SoC which the module maps (W12 item 6, n102).
 * The address used is read from the device tree (dt_regs.inc): reg entry
 * `index` of the one node with `compatible`. The MT6833 column is what n101
 * had built in; it is kept for the comparison in the log and for the guards
 * which already required it (CCIF, the three SPIs).
 * X(name, compatible, reg index, bytes the module needs, MT6833 address) */
#ifndef A22X_SOC_REGS_H
#define A22X_SOC_REGS_H
#define A22X_REG_TABLE(X) \
 X(CCIF,          "mediatek,mddriver",        0, 0x300,  0x10209000U) /* AP CCIF0 */ \
 X(CCIF1,         "mediatek,ap_ccif1",        0, 0x200,  0x1020b000U) /* AP CCIF1: secure pair at 0x1f8 */ \
 X(INFRA_AO,      "mediatek,infracfg_ao",     0, 0x1000, 0x10001000U) \
 X(INFRA_AO_MEM,  "mediatek,infracfg_ao_mem", 0, 0x10,   0x10002000U) \
 X(DPMAIF_AO,     "mediatek,dpmaif",          0, 0x1000, 0x10014000U) \
 X(DPMAIF_PD,     "mediatek,dpmaif",          1, 0x1000, 0x1022d000U)
/* The pair {modem address, size} of the secure tail of the shared memory, which
 * the bootloader leaves at this offset in the AP CCIF1 block; checked against the
 * LK tags at stage guard-secure. */
#define A22X_CCIF1_SECURE_AT 0x1f8U
/* Guards which n101 already had: CCIF0 is reg 0 of mediatek,mddriver, and its
 * three interrupts are these SPIs (GIC, edge, level, level). */
#define A22X_MT6833_CCIF 0x10209000U
#define A22X_MT6833_CCIF_BYTES 0x1000U
#define A22X_MT6833_MD_SPI {78, 194, 195}
#endif
