/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_FAULT_CAPTURE_H
#define A22X_FAULT_CAPTURE_H
#include "hs1.h"
#include "lk_layout.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif

/* A22XTF01: passive, fixed-range, first-attempt evidence. No write/ACK or
 * firmware-pointer callback exists. Samples can contain private shared RAM;
 * retain raw blobs only in restricted evidence, publish decoded metadata.
 * complete means bounded reads finished; it does not prove an exception,
 * stable data, vendor completion, SIM state, or a successful READY lifecycle.
 */
#define FC_HEADER 192U
#define FC_DEBUG_SIZE 0x4000U
#define FC_MDSS_OFFSET 0x800U
#define FC_MDSS_SIZE 0x3800U
#define FC_SIZE (FC_HEADER + 2U * FC_DEBUG_SIZE)
#define FC_AP_BASE (a22x_mem.valid ? a22x_mem.exc_ap : 0U)
#define FC_MD_BASE (a22x_mem.valid ? a22x_mem.debug_mdss_md : 0U)
#define FC_EXCEPTION_MASK 0x000f0000U
#define FC_FULL_EQUAL 1U
#define FC_MDSS_EQUAL 2U
struct fc_io {
 void *context;
 int (*read_debug)(void *,u32,void *,u32);
 int (*read_ccif)(void *,u32,u32 *);
 void (*order)(void *);
 unsigned long long (*clock_ns)(void *);
};
struct fc_event {
 unsigned long long run_start,last_success;
 int error;
 u32 stop,count,pending,rx,tx,trigger_pending;
};
static u32 fc_get32(const u8 *p)
{return (u32)p[0]|(u32)p[1]<<8|(u32)p[2]<<16|(u32)p[3]<<24;}
static void fc_put32(u8 *p,u32 v)
{unsigned i;for(i=0;i<4;i++)p[i]=(u8)(v>>(8*i));}
static void fc_put64(u8 *p,unsigned long long v)
{unsigned i;for(i=0;i<8;i++)p[i]=(u8)(v>>(8*i));}
static int fc_wanted(int error,u32 pending)
{return error!=0||(pending&FC_EXCEPTION_MASK)!=0;}
static int fc_reg(const struct fc_io *io,u8 *out,u32 offset,u32 field)
{u32 value;int rc=io->read_ccif(io->context,offset,&value);if(!rc)fc_put32(out+field,value);return rc;}
static int fc_capture(const struct fc_io *io,u8 *out,size_t capacity,
 const struct fc_event *event)
{
 int rc;u32 flags=0;
 if(!io||!io->read_debug||!io->read_ccif||!io->order||!io->clock_ns||!out||capacity<FC_SIZE||!event)return -EINVAL;
 if(fc_get32(out+24))return -EALREADY; /* Includes failed/partial first attempts. */
 if(!fc_wanted(event->error,event->pending|event->trigger_pending))return 0;
 memset(out,0,FC_SIZE);memcpy(out,"A22XTF01",8);
 fc_put32(out+8,1);fc_put32(out+12,FC_SIZE);fc_put32(out+16,FC_HEADER);fc_put32(out+24,1);
 fc_put64(out+32,event->run_start);fc_put64(out+40,event->last_success);
 fc_put64(out+48,io->clock_ns(io->context));fc_put64(out+56,io->clock_ns(io->context));
 fc_put32(out+104,(u32)event->error);fc_put32(out+108,event->stop);fc_put32(out+112,event->count);
 fc_put32(out+116,event->pending);fc_put32(out+180,event->rx);fc_put32(out+184,event->tx);fc_put32(out+188,event->trigger_pending);
 fc_put32(out+156,FC_AP_BASE);fc_put32(out+160,FC_DEBUG_SIZE);fc_put32(out+164,FC_MDSS_OFFSET);fc_put32(out+168,FC_MDSS_SIZE);
 fc_put32(out+172,FC_HEADER);fc_put32(out+176,FC_HEADER+FC_DEBUG_SIZE);
 io->order(io->context);
 rc=fc_reg(io,out,16,120);if(rc)goto done;
 rc=fc_reg(io,out,0x104,128);if(rc)goto done;
 rc=fc_reg(io,out,0x2f8,136);if(rc)goto done;
 rc=fc_reg(io,out,0x2fc,140);if(rc)goto done;
 if(fc_get32(out+136)!=FC_MD_BASE||fc_get32(out+140)!=FC_MDSS_SIZE){rc=-EPROTO;goto done;}
 fc_put64(out+72,io->clock_ns(io->context));
 rc=io->read_debug(io->context,0,out+FC_HEADER,FC_DEBUG_SIZE);
 fc_put64(out+80,io->clock_ns(io->context));if(rc)goto done;
 io->order(io->context);
 fc_put64(out+88,io->clock_ns(io->context));
 rc=io->read_debug(io->context,0,out+FC_HEADER+FC_DEBUG_SIZE,FC_DEBUG_SIZE);
 fc_put64(out+96,io->clock_ns(io->context));if(rc)goto done;
 io->order(io->context);
 rc=fc_reg(io,out,16,124);if(rc)goto done;
 rc=fc_reg(io,out,0x104,132);if(rc)goto done;
 rc=fc_reg(io,out,0x2f8,144);if(rc)goto done;
 rc=fc_reg(io,out,0x2fc,148);if(rc)goto done;
 if(fc_get32(out+144)!=FC_MD_BASE||fc_get32(out+148)!=FC_MDSS_SIZE){rc=-EPROTO;goto done;}
 if(!memcmp(out+FC_HEADER,out+FC_HEADER+FC_DEBUG_SIZE,FC_DEBUG_SIZE))flags|=FC_FULL_EQUAL;
 if(!memcmp(out+FC_HEADER+FC_MDSS_OFFSET,out+FC_HEADER+FC_DEBUG_SIZE+FC_MDSS_OFFSET,FC_MDSS_SIZE))flags|=FC_MDSS_EQUAL;
 fc_put32(out+152,flags);
done:
 fc_put32(out+28,rc<0?(u32)-rc:0);fc_put64(out+64,io->clock_ns(io->context));
 io->order(io->context);if(!rc)fc_put32(out+20,1);return rc;
}
#endif
