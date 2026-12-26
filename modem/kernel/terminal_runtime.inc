/* SPDX-License-Identifier: GPL-2.0-only */ /* Passive terminal observer: the callbacks deliberately expose no writes. */
#include "terminal_capture.h"
#include "fault_capture.h"
static u8 terminal_wire[TP_SIZE];
static struct debugfs_blob_wrapper terminal_blob={.data=terminal_wire,.size=sizeof(terminal_wire)};
static struct dentry *terminal_entry;
static u8 terminal_fault_wire[FC_SIZE];
static struct debugfs_blob_wrapper terminal_fault_blob={.data=terminal_fault_wire,.size=sizeof(terminal_fault_wire)};
static struct dentry *terminal_fault_entry;
static u64 terminal_last_success;
static int terminal_prepare(void)
{
 if(terminal_entry)return -EALREADY;
 terminal_entry=debugfs_create_blob("terminal-rings",0400,root,&terminal_blob);
 if(IS_ERR_OR_NULL(terminal_entry)){int err=terminal_entry?PTR_ERR(terminal_entry):-ENOMEM;terminal_entry=NULL;return err;}
 terminal_fault_entry=debugfs_create_blob("terminal-fault",0400,root,&terminal_fault_blob);
 if(IS_ERR_OR_NULL(terminal_fault_entry)){int err=terminal_fault_entry?PTR_ERR(terminal_fault_entry):-ENOMEM;terminal_fault_entry=NULL;debugfs_remove(terminal_entry);terminal_entry=NULL;return err;}
 return 0;
}
static int terminal_read(void *context,u32 offset,void *out,u32 length)
{
 (void)context;if(offset>TP_MAP_SIZE||length>TP_MAP_SIZE-offset)return -ERANGE;
 memcpy_fromio(out,rings_map+offset,length);return 0;
}
static void terminal_barrier(void *context){(void)context;mb();}
static unsigned long long terminal_clock(void *context){(void)context;return ktime_get_ns();}
static u32 terminal_pending(void *context){(void)context;return readl(ccif_map+16);}
static const struct tp_io terminal_io={NULL,terminal_read,terminal_barrier,terminal_clock,terminal_pending};
/* debug_map already maps only the qualified 16 KiB AP window. The callback
 * accepts offsets inside that fixed window; no address is read from firmware.
 * Trailer/source/pending registers are read-only and explicitly enumerated.
 */
static int terminal_fault_read(void *context,u32 offset,void *out,u32 length)
{
 (void)context;if(!debug_map)return -ENXIO;
 if(offset>FC_DEBUG_SIZE||length>FC_DEBUG_SIZE-offset)return -ERANGE;
 memcpy_fromio(out,debug_map+offset,length);return 0;
}
static int terminal_fault_reg(void *context,u32 offset,u32 *out)
{
 (void)context;if(offset!=16&&offset!=0x104&&offset!=0x2f8&&offset!=0x2fc)return -ERANGE;
 *out=readl(ccif_map+offset);return 0;
}
static const struct fc_io terminal_fault_io={NULL,terminal_fault_read,terminal_fault_reg,terminal_barrier,terminal_clock};
static void terminal_fault_capture(u64 start,u64 last_success,int error,u32 stop,u32 count,u32 pending,u32 rx,u32 tx)
{
 struct fc_event event={start,last_success,error,stop,count,pending,rx,tx,readl(ccif_map+16)};
 /* fc_capture records its own diagnostic failure; never replace READY errno,
  * stop, state or counters, retry the run, clear a pending bit, or ACK it. */
 (void)fc_capture(&terminal_fault_io,terminal_fault_wire,sizeof(terminal_fault_wire),&event);
}
