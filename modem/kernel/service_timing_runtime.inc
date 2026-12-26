/* SPDX-License-Identifier: GPL-2.0-only */ /* Serialized diagnostic adapter. The existing owner supplies every ring value.
 * Default-off policy is supplied by the continuity controller, never sysfs. */
#include "service_timing.h"
static bool svc_timing_enabled(void);
static struct st_ledger svc_st;
static struct st_record svc_st_records[ST_MAX_RECORDS];
static u8 svc_st_wire[ST_HEADER_BYTES+ST_MAX_RECORDS*ST_RECORD_BYTES];
static struct debugfs_blob_wrapper svc_st_blob={.data=svc_st_wire,.size=0};
static u32 svc_st_armed,svc_st_fragment,svc_st_id=ST_NONE;
static int svc_st_prepare(void)
{
 struct dentry*entry;
 if(!svc_timing_enabled())return 0;
 if(svc_st_armed)return -EALREADY;
 entry=debugfs_create_blob("ready-service-timing",0400,root,&svc_st_blob);
 if(IS_ERR_OR_NULL(entry))return entry?PTR_ERR(entry):-ENOMEM;
 svc_st_armed=1;return 0;
}
static int svc_st_begin(u64 now)
{
 if(!svc_st_armed)return 0;
 return st_init(&svc_st,svc_st_records,ST_MAX_RECORDS,now);
}
static int svc_st_tick(void)
{return svc_st_armed?st_tick(&svc_st,ktime_get_ns()):0;}
static int svc_st_q1_begin(void)
{return svc_st_armed?st_q1_begin(&svc_st,ktime_get_ns()):0;}
static int svc_st_q1_end(int ret)
{return svc_st_armed?st_q1_end(&svc_st,ktime_get_ns(),ret):0;}
static void svc_st_check_failure(int error)
{if(svc_st_armed)(void)st_note_check_failure(&svc_st,ktime_get_ns(),error);}
static int svc_st_tx(u32 tx_read)
{return svc_st_armed?st_tx_read(&svc_st,ktime_get_ns(),ST_FS,tx_read):0;}
static int svc_st_seen(u32 logical,u32 rd,u32 wr,u32 size,u32 tag)
{
 if(!svc_st_armed)return 0;
 return st_rx_seen(&svc_st,ktime_get_ns(),ST_FS,logical,svc_st_fragment,rd,wr,size,tag,&svc_st_id);
}
static int svc_st_validate(void)
{return svc_st_armed?st_validation_begin(&svc_st,ktime_get_ns(),svc_st_id):0;}
static int svc_st_commit(u32 rx_after,u32 tx_after,u32 published)
{
 int ret;
 if(!svc_st_armed)return 0;
 ret=st_committed(&svc_st,ktime_get_ns(),svc_st_id,rx_after,svc_st.q[ST_FS].tx_read,tx_after,published);
 if(!ret){svc_st_id=ST_NONE;if(published)svc_st_fragment=0;else svc_st_fragment++;}
 return ret;
}
/* Freeze only scalar metadata before fault-first observers. */
static int svc_st_finish(int primary_error)
{
 if(!svc_st_armed)return 0;
 return st_finish(&svc_st,ktime_get_ns(),primary_error,0);
}
/* Bulk encoding belongs AFTER terminal/PCMon/BUSMON capture. */
static int svc_st_emit(void)
{
 int encoded;
 if(!svc_st_armed)return 0;
 encoded=st_encode(&svc_st,svc_st_wire,sizeof(svc_st_wire));
 if(!encoded)svc_st_blob.size=ST_HEADER_BYTES+(size_t)svc_st.count*ST_RECORD_BYTES;
 return encoded;
}
