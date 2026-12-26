/* SPDX-License-Identifier: GPL-2.0-only */
/* n103 (W06 step 1): the owner is linked into this module. Its functions are
 * taken by their address, not looked up with symbol_get(), and there is no
 * reference of another module to drop. The pointers stay: they are also the
 * state of each part (taken, released). */
#ifndef A22X_OWNER_LINK_H
#define A22X_OWNER_LINK_H
#define a22x_owner_get(sym) (&(sym))
#define a22x_owner_put(sym) do { } while (0)
#endif
