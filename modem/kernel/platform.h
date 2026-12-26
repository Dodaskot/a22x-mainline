/* SPDX-License-Identifier: GPL-2.0-only */
/* n106 (W06 step 4): the module as the platform driver a22x_modem of the one
 * device-tree node "mediatek,mddriver" (platform.c), and the stage control
 * which its probe makes (stages.inc). */
#ifndef A22X_PLATFORM_H
#define A22X_PLATFORM_H

#define A22X_MD_COMPATIBLE "mediatek,mddriver"
#define A22X_MD_DRIVER "a22x_modem"
/* The node's interrupts: the three which the owner of the first start takes
 * and the runtime checks (guard_device: of_irq_count == 3). */
#define A22X_MD_IRQS 3

/* platform.c: the one node, the driver, its device and the probe; 0 only when
 * the driver is bound. Reads the tree, touches no hardware. */
int a22x_modem_bind(void);
/* platform.c: undo a22x_modem_bind (the module's init failed after it). */
void a22x_modem_unbind(void);

/* stages.inc: the control file /sys/kernel/debug/a22x_ccci_modem/stage. */
int a22x_stage_files_add(void);
void a22x_stage_files_remove(void);
#endif
