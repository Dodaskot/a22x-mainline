/* SPDX-License-Identifier: GPL-2.0-only */
#include "publish.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#else
#include <errno.h>
#endif
static void put32(u8 *p, u32 v)
{ p[0] = (u8)v; p[1] = (u8)(v >> 8); p[2] = (u8)(v >> 16); p[3] = (u8)(v >> 24); }
int a22x_diag_consys_profile(const struct a22x_hs1 *md,struct a22x_runtime_cap caps[64])
{
 struct a22x_runtime_cap *c;
 if(!md||!caps)return -EINVAL;
 if(!a22x_mem.valid)return -ENODATA;
 c=&caps[30];
 if(md->support[30]!=3||md->version[30]||c->support!=1||c->version||c->size)return -EPROTO;
 c->support=2;c->size=8;
 put32(c->payload,a22x_mem.consys_md);
 put32(c->payload+4,a22x_mem.consys_size);
 return 0;
}
