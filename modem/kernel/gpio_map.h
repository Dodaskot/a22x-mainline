/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_GPIO_MAP_H
#define A22X_GPIO_MAP_H
#include "hs1.h"
/* The names the modem asks for. The pin numbers are not written here: they
 * are read at load time from the device tree node "mediatek,gpio_usage_mapping"
 * of the phone the module runs on (guard_gpio_mapping). */
struct a22x_md_gpio { const char *name; u32 pin; };
#define A22X_MD_GPIO_COUNT 14U
extern struct a22x_md_gpio a22x_md_gpios[A22X_MD_GPIO_COUNT];
#endif
