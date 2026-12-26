/* SPDX-License-Identifier: GPL-2.0-or-later */ #pragma once
#include <stdbool.h>
#include <stdint.h>
/* A link may leave ACTIVE for a moment (the Bluetooth transport is re-acquired)
 * while eSCO audio still flows. It only counts as lost once it stayed down. */
enum { LINK_GRACE_MS=1500 };
static inline bool link_down_too_long(uint64_t lost_at, uint64_t now) {
    return lost_at && now>lost_at && now-lost_at>LINK_GRACE_MS;
}
