/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_BUSMON_HISTORY_CORE_H
#define A22X_BUSMON_HISTORY_CORE_H
#ifdef __KERNEL__
#include <linux/types.h>
#include <linux/errno.h>
#include <linux/string.h>
#include <linux/compiler.h>
#include <linux/smp.h>
typedef u32 bh_u32;
typedef u64 bh_u64;
#else
#include <stdint.h>
#include <errno.h>
#include <string.h>
#include <stdatomic.h>
typedef uint32_t bh_u32;
typedef uint64_t bh_u64;
#endif
#define BH_BANKS 2U
#define BH_ENTRIES 8U
#define BH_PASSES 2U
#define BH_WORDS 6U
#define BH_MAX_GUARDS 256U
#define BH_MAX_NS 500000000ULL
#define BH_HEADER 512U
#define BH_RECORD_BYTES 128U
#define BH_GUARD_OFFSET (BH_HEADER + 34U * BH_RECORD_BYTES)
#define BH_WIRE_BYTES (BH_GUARD_OFFSET + BH_MAX_GUARDS * 24U)
enum bh_phase { BH_NEW, BH_INITIAL, BH_FREEZE, BH_READ, BH_FINAL, BH_DONE };
struct bh_guard_record { bh_u64 begin,end; int error; bh_u32 phase; };
struct bh_record {
 bh_u32 bank,index,select_attempted,selection_verified,words,complete;
 bh_u32 control_after_select,control_after_read;
 int select_io_error,error;
 bh_u64 select_begin,select_end,read_begin,read_end,reply[4];
 bh_u32 data[BH_WORDS];
};
struct bh_state {
 bh_u32 attempted,complete,phase,guard_count,mutation_mask,records_read;
 bh_u32 initial_control[2],initial_control_valid[2],unequal_entries[2];
 int error;
 bh_u64 budget_start,start,end,deadline,last;
 struct bh_record freeze[2],records[2][2][8];
 struct bh_guard_record guards[BH_MAX_GUARDS];
};
/* guard must bind the current terminal fault, exclusive owner, generation,
 * powered domain, IRQ state, fixed metadata and fresh uncached clock ACK.
 * The caller owns clock acquisition/release. This core never restores history
 * enable bits: any attempted select requires controller recovery afterward. */
struct bh_io {
 void *context;
 int (*guard_fn)(void *);
 int (*control)(void *,unsigned,bh_u32 *);
 int (*select)(void *,unsigned,unsigned,bh_u64 reply[4]);
 int (*entry)(void *,unsigned,bh_u32 out[6],unsigned *);
 bh_u64 (*now)(void *);
 void (*order)(void *);
};
static bh_u32 bh_selector(unsigned index)
{return index * 0x00100010U;}
static int bh_stamp(const struct bh_io *io,struct bh_state *s,bh_u64 *out)
{
 *out=io->now(io->context);
 if(*out<s->last||*out<s->budget_start||*out>=s->deadline)return -ETIMEDOUT;
 s->last=*out;return 0;
}
static int bh_guard(const struct bh_io *io,struct bh_state *s)
{
 struct bh_guard_record *g;int ret,after;
 if(s->guard_count>=BH_MAX_GUARDS)return -EOVERFLOW;
 g=&s->guards[s->guard_count++];g->phase=s->phase;
 ret=bh_stamp(io,s,&g->begin);
 if(!ret)ret=io->guard_fn(io->context);
 after=bh_stamp(io,s,&g->end);
 if(!ret)ret=after;
 g->error=ret;return ret;
}
static int bh_control(const struct bh_io *io,struct bh_state *s,unsigned bank,bh_u32 *out)
{
 bh_u64 begin,end;int ret,after;
 if(bank>=BH_BANKS)return -ERANGE;
 ret=bh_guard(io,s);if(ret)return ret;
 ret=bh_stamp(io,s,&begin);if(ret)return ret;
 ret=io->control(io->context,bank,out);io->order(io->context);
 after=bh_stamp(io,s,&end);if(!ret)ret=after;
 if(!ret)ret=bh_guard(io,s);
 return ret;
}
static int bh_select(const struct bh_io *io,struct bh_state *s,struct bh_record *r,
 unsigned bank,unsigned index)
{
 int ret,after;
 if(bank>=BH_BANKS||index>=BH_ENTRIES)return -ERANGE;
 r->bank=bank;r->index=index;
 ret=bh_guard(io,s);if(ret)goto out;
 ret=bh_stamp(io,s,&r->select_begin);if(ret)goto out;
 r->select_attempted=1;
 /* Mark uncertainty BEFORE invoking the provider, including error returns. */
 s->mutation_mask|=1U<<bank;
 ret=io->select(io->context,bank,index,r->reply);
 io->order(io->context);r->select_io_error=ret;
 after=bh_stamp(io,s,&r->select_end);if(!ret)ret=after;
 if(!ret&&r->reply[0])ret=-EPROTO;
 if(ret)goto out;
 ret=bh_control(io,s,bank,&r->control_after_select);if(ret)goto out;
 if(r->control_after_select!=bh_selector(index)){ret=-ESTALE;goto out;}
 r->selection_verified=1;
out:
 r->error=ret;return ret;
}
static int bh_read(const struct bh_io *io,struct bh_state *s,struct bh_record *r)
{
 unsigned words=0;int ret,after;
 ret=bh_guard(io,s);if(ret)goto out;
 ret=bh_stamp(io,s,&r->read_begin);if(ret)goto out;
 ret=io->entry(io->context,r->bank,r->data,&words);
 io->order(io->context);r->words=words;
 after=bh_stamp(io,s,&r->read_end);if(!ret)ret=after;
 if(words>BH_WORDS)ret=-EOVERFLOW;
 else if(!ret&&words!=BH_WORDS)ret=-ENODATA;
 if(ret)goto out;
 ret=bh_guard(io,s);if(ret)goto out;
 ret=bh_control(io,s,r->bank,&r->control_after_read);if(ret)goto out;
 if(r->control_after_read!=bh_selector(r->index)){ret=-ESTALE;goto out;}
 r->complete=1;s->records_read++;
out:
 r->error=ret;return ret;
}
static int bh_capture(const struct bh_io *io,struct bh_state *s,
 bh_u64 budget_start,bh_u64 deadline,unsigned terminal_qualified)
{
 unsigned bank,pass,index;int ret=0;
 if(!io||!s||!io->guard_fn||!io->control||!io->select||!io->entry||!io->now||!io->order)return -EINVAL;
 if(s->attempted)return -EALREADY;
 s->attempted=1;s->phase=BH_INITIAL;
 s->budget_start=budget_start;s->deadline=deadline;
 s->start=s->last=io->now(io->context);
 if(terminal_qualified!=1||!budget_start||deadline<=budget_start||
    deadline-budget_start>BH_MAX_NS||s->start<budget_start||s->start>=deadline){
  ret=-EPROTO;goto done;
 }
 /* Save both controls before the first mutation. */
 for(bank=0;bank<BH_BANKS;bank++){
  ret=bh_control(io,s,bank,&s->initial_control[bank]);if(ret)goto done;
  s->initial_control_valid[bank]=1;
 }
 s->phase=BH_FREEZE;
 /* The two banks are frozen sequentially, never claimed atomic. */
 for(bank=0;bank<BH_BANKS;bank++){
  ret=bh_select(io,s,&s->freeze[bank],bank,0);if(ret)goto done;
 }
 s->phase=BH_READ;
 for(pass=0;pass<BH_PASSES;pass++)for(bank=0;bank<BH_BANKS;bank++)
  for(index=0;index<BH_ENTRIES;index++){
   struct bh_record *r=&s->records[pass][bank][index];
   ret=bh_select(io,s,r,bank,index);if(ret)goto done;
   ret=bh_read(io,s,r);if(ret)goto done;
  }
 for(bank=0;bank<BH_BANKS;bank++)for(index=0;index<BH_ENTRIES;index++)
  if(memcmp(s->records[0][bank][index].data,s->records[1][bank][index].data,24))
   s->unequal_entries[bank]|=1U<<index;
 s->phase=BH_FINAL;ret=bh_guard(io,s);
 if(!ret&&s->records_read==32)s->complete=1;
done:
 s->error=ret;s->phase=BH_DONE;s->end=io->now(io->context);
 if(!ret&&(s->end<s->last||s->end>=s->deadline)){s->error=ret=-ETIMEDOUT;s->complete=0;}
 return ret;
}
static void bh_put32(unsigned char *p,bh_u32 v)
{unsigned i;for(i=0;i<4;i++)p[i]=(unsigned char)(v>>(8*i));}
static void bh_put64(unsigned char *p,bh_u64 v)
{unsigned i;for(i=0;i<8;i++)p[i]=(unsigned char)(v>>(8*i));}
static void bh_encode_record(unsigned char *p,const struct bh_record *r)
{
 unsigned i;
 bh_put32(p,r->bank);bh_put32(p+4,r->index);bh_put32(p+8,r->select_attempted);
 bh_put32(p+12,r->selection_verified);bh_put32(p+16,r->words);bh_put32(p+20,r->complete);
 bh_put32(p+24,r->control_after_select);bh_put32(p+28,r->control_after_read);
 bh_put32(p+32,(bh_u32)r->select_io_error);bh_put32(p+36,(bh_u32)r->error);
 bh_put64(p+40,r->select_begin);bh_put64(p+48,r->select_end);
 bh_put64(p+56,r->read_begin);bh_put64(p+64,r->read_end);
 for(i=0;i<4;i++)bh_put64(p+72+8*i,r->reply[i]);
 for(i=0;i<6;i++)bh_put32(p+104+4*i,r->data[i]);
}
static int bh_encode(const struct bh_state *s,unsigned char *out,unsigned bytes)
{
 unsigned i,b,p,n=2;
 if(!s||!out||bytes!=BH_WIRE_BYTES||s->guard_count>BH_MAX_GUARDS||
    s->mutation_mask>3||s->records_read>32)return -EINVAL;
 memset(out,0,bytes);memcpy(out,"A22XBH01",8);
 bh_put32(out+8,1);bh_put32(out+12,bytes);bh_put32(out+16,BH_HEADER);
 bh_put32(out+20,s->attempted);bh_put32(out+28,(bh_u32)s->error);
 bh_put32(out+32,s->phase);bh_put32(out+36,s->guard_count);
 bh_put32(out+40,s->mutation_mask);bh_put32(out+44,s->records_read);
 for(i=0;i<2;i++){
  bh_put32(out+48+4*i,s->initial_control[i]);bh_put32(out+56+4*i,s->initial_control_valid[i]);
  bh_put32(out+64+4*i,s->unequal_entries[i]);
 }
 bh_put64(out+72,s->budget_start);bh_put64(out+80,s->start);bh_put64(out+88,s->end);bh_put64(out+96,s->deadline);
 /* Explicitly report pending recovery, never claim selector restoration. */
 bh_put32(out+104,s->mutation_mask!=0);bh_put32(out+108,0);
 bh_put32(out+112,BH_MAX_GUARDS);bh_put32(out+116,BH_RECORD_BYTES);
 for(i=0;i<2;i++)bh_encode_record(out+BH_HEADER+BH_RECORD_BYTES*i,&s->freeze[i]);
 for(p=0;p<2;p++)for(b=0;b<2;b++)for(i=0;i<8;i++,n++)
  bh_encode_record(out+BH_HEADER+BH_RECORD_BYTES*n,&s->records[p][b][i]);
 for(i=0;i<s->guard_count;i++){
  const struct bh_guard_record *g=&s->guards[i];unsigned char *r=out+BH_GUARD_OFFSET+24*i;
  bh_put64(r,g->begin);bh_put64(r+8,g->end);bh_put32(r+16,(bh_u32)g->error);bh_put32(r+20,g->phase);
 }
#ifdef __KERNEL__
 smp_wmb();WRITE_ONCE(out[24],(unsigned char)s->complete);
#else
 atomic_thread_fence(memory_order_release);out[24]=(unsigned char)s->complete;
#endif
 return 0;
}
#endif

