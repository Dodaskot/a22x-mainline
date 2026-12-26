/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_BUSMON_CORE_H
#define A22X_BUSMON_CORE_H
#ifdef __KERNEL__
#include <linux/types.h>
#include <linux/errno.h>
#include <linux/string.h>
#include <linux/compiler.h>
#include <linux/smp.h>
typedef u32 bm_u32;
typedef u64 bm_u64;
#else
#include <stdint.h>
#include <errno.h>
#include <string.h>
#include <stdatomic.h>
typedef uint32_t bm_u32;
typedef uint64_t bm_u64;
#endif

#define BM_RANGES 22U
#define BM_WORDS 746U
#define BM_HEADER 8192U
#define BM_WIRE_BYTES (BM_HEADER + 2U * BM_WORDS * 4U)
#define BM_CAPTURE_NS 500000000ULL
#define BM_CLEANUP_NS 1000000000ULL
#define BM_FAULT_FRESH_NS 150000000ULL
#define BM_MAX_SMC 4U
#define BM_MAX_GUARDS 128U
#define BM_SMC_OFFSET 640U
#define BM_BLOCK_OFFSET 896U
#define BM_GUARD_OFFSET 2304U
#if BM_RANGES > 32U || 256U + 16U * BM_RANGES > BM_SMC_OFFSET || \
    BM_SMC_OFFSET + 64U * BM_MAX_SMC > BM_BLOCK_OFFSET || \
    BM_BLOCK_OFFSET + 64U * BM_RANGES > BM_GUARD_OFFSET || \
    BM_GUARD_OFFSET + 32U * BM_MAX_GUARDS > BM_HEADER
#error Invalid BUSMON wire geometry
#endif
/* There is deliberately no BUSMON selector/control operation. */
enum bm_command {BM_REQUEST, BM_SETTLE, BM_TIMEOUT, BM_RELEASE};
enum bm_register {BM_SPM_REQUEST, BM_TIMEOUT_REG};
enum bm_phase {BM_NEW, BM_INITIAL, BM_CLOCK, BM_TIME_OUT, BM_READING,
               BM_FINAL_CHECK, BM_CLEANUP, BM_FINISHED};
enum bm_guard_mode {BM_FAST, BM_FULL, BM_RESTORE};
enum bm_detail_kind {BM_NONE, BM_AP_CHANGED, BM_MDSS_CHANGED, BM_CONTEXT,
                     BM_POWER, BM_IRQ, BM_METADATA, BM_PENDING, BM_TIME};
struct bm_range {bm_u32 bank,offset,bytes,word;};
static const bm_u32 bm_banks[2]={0x0d138000U,0x0d108000U};	/* MT6833 SoC constants: modem-bus monitors, not in the AP device tree (W12 item 6, n102) */
static const struct bm_range bm_ranges[BM_RANGES]={
 {0,0x000,0x108,0},{0,0x200,0x1c,66},{0,0x220,0x34,73},
 {0,0x280,0x1c,86},{0,0x2a0,0x34,93},{0,0x400,0x0c,106},
 {0,0x500,0x04,109},{0,0x700,0x04,110},{0,0x900,0x10,111},
 {0,0xa00,0x08,115},{0,0xb00,0x400,117},
 {1,0x000,0x108,373},{1,0x200,0x1c,439},{1,0x220,0x34,446},
 {1,0x280,0x1c,459},{1,0x2a0,0x34,466},{1,0x400,0x0c,479},
 {1,0x500,0x04,482},{1,0x700,0x04,483},{1,0x900,0x10,484},
 {1,0xa00,0x08,488},{1,0xb00,0x400,490}
};
struct bm_reply {bm_u64 a[4];};
struct bm_detail {bm_u32 kind,offset;unsigned char expected,observed;};
struct bm_guard_record {
 bm_u64 begin,end;
 int error;
 struct bm_detail detail;
 unsigned char mode,phase;
};
struct bm_smc {
 bm_u32 command,phase,attempted;
 int io_error;
 bm_u64 begin,end;
 struct bm_reply reply;
};
struct bm_block {bm_u64 begin,end;int error;bm_u32 words,attempted;};
struct bm_event {
 bm_u64 run_start,last_success,fault_end;
 bm_u32 pending,fs_count,fs_phase,hs2_verified,ready_count,stop;
 int ready_error;
};
struct bm_state {
 bm_u32 attempted,complete,phase,guard_calls,smc_count,words_read;
 bm_u32 request_attempted,preheld,release_attempted,timeout_attempted,data_passes;
 bm_u32 initial_request,request_after,ack_before_read,release_after,timeout_before,timeout_after;
 bm_u32 unequal_ranges;
 int error,cleanup_error;
 bm_u64 start,end;
 struct bm_event event;
 struct bm_smc calls[BM_MAX_SMC];
 struct bm_block blocks[2][BM_RANGES];
 struct bm_guard_record guards[BM_MAX_GUARDS];
 bm_u32 data[2][BM_WORDS];
};
struct bm_io {
 void *context;
 int (*guard_fn)(void *,enum bm_guard_mode,struct bm_detail *);
 int (*read_reg)(void *,enum bm_register,bm_u32 *);
 int (*secure)(void *,enum bm_command,struct bm_reply *);
 int (*read_block)(void *,unsigned,bm_u32 *,unsigned,unsigned *);
 bm_u64 (*now)(void *);
 void (*sleep_ms)(void *,unsigned);
 void (*order)(void *);
 int (*history)(void *,bm_u64,bm_u64);
};

/* First differing byte, relative to the named AP or MDSS extent. */
static int bm_compare(const unsigned char *expected,const unsigned char *observed,
 unsigned bytes,bm_u32 kind,struct bm_detail *detail)
{
 unsigned i;
 for(i=0;i<bytes;i++)if(expected[i]!=observed[i]){
  detail->kind=kind;detail->offset=i;
  detail->expected=expected[i];detail->observed=observed[i];return -ESTALE;
 }
 return 0;
}
static int bm_time(const struct bm_state *s,bm_u64 before,bm_u64 after,int cleanup)
{
 return before<s->start||after<before||after-s->start>=
  (cleanup?BM_CLEANUP_NS:BM_CAPTURE_NS)?-ETIMEDOUT:0;
}
static int bm_guard(const struct bm_io *io,struct bm_state *s,enum bm_guard_mode mode)
{
 struct bm_guard_record *r;int ret;
 if(s->guard_calls>=BM_MAX_GUARDS)return -EOVERFLOW;
 r=&s->guards[s->guard_calls++];r->mode=mode;r->phase=s->phase;
 r->detail.offset=~0U;r->begin=io->now(io->context);
 ret=bm_time(s,r->begin,r->begin,mode==BM_RESTORE);
 if(ret)r->detail.kind=BM_TIME;
 else ret=io->guard_fn(io->context,mode,&r->detail);
 r->end=io->now(io->context);
 if(!ret){ret=bm_time(s,r->begin,r->end,mode==BM_RESTORE);if(ret)r->detail.kind=BM_TIME;}
 r->error=ret;return ret;
}
static int bm_reg(const struct bm_io *io,struct bm_state *s,
 enum bm_register reg,bm_u32 *out,enum bm_guard_mode mode)
{
 bm_u64 begin,end;int ret=bm_guard(io,s,mode);if(ret)return ret;
 begin=io->now(io->context);ret=io->read_reg(io->context,reg,out);
 io->order(io->context);end=io->now(io->context);
 return ret?ret:bm_time(s,begin,end,mode==BM_RESTORE);
}
static int bm_smc_call(const struct bm_io *io,struct bm_state *s,
 enum bm_command command,int cleanup)
{
 struct bm_smc *c;int ret=bm_guard(io,s,cleanup?BM_RESTORE:BM_FAST);
 if(ret)return ret;
 if(s->smc_count>=BM_MAX_SMC)return -EOVERFLOW;
 c=&s->calls[s->smc_count++];c->command=command;c->phase=s->phase;
 c->begin=io->now(io->context);c->attempted=1;
 /* A transport/error return does not establish that the SMC had no effect. */
 if(command==BM_REQUEST)s->request_attempted=1;
 if(command==BM_TIMEOUT)s->timeout_attempted=1;
 if(command==BM_RELEASE)s->release_attempted=1;
 ret=io->secure(io->context,command,&c->reply);
 io->order(io->context);c->io_error=ret;c->end=io->now(io->context);
 if(ret)return ret;
 ret=bm_time(s,c->begin,c->end,cleanup);if(ret)return ret;
 if(command==BM_REQUEST||command==BM_RELEASE)return c->reply.a[0]==~(bm_u64)15?0:-EPROTO;
 if(command==BM_SETTLE)return c->reply.a[0]==3?0:-EPROTO;
 return c->reply.a[0]?-EPROTO:0;
}
static void bm_cleanup_error(struct bm_state *s,int error)
{if(error&&!s->cleanup_error)s->cleanup_error=error;}

static int bm_capture(const struct bm_io *io,struct bm_state *s,const struct bm_event *event)
{
 unsigned pass,index;bm_u32 value;int ret;
 if(!io||!s||!event||!io->guard_fn||!io->read_reg||!io->secure||!io->read_block||
    !io->now||!io->sleep_ms||!io->order)return -EINVAL;
 if(s->attempted)return -EALREADY;
 s->attempted=1;s->phase=BM_INITIAL;s->start=io->now(io->context);s->event=*event;
 /* Low16 are queues. Bit16 is the separately qualified exception indication. */
 if(event->fs_phase!=2||event->hs2_verified!=1||
    !event->ready_count||event->stop||
    (event->ready_error!=-EIO&&event->ready_error!=-EPROTO)||
    (event->pending&~0xffffU)!=0x10000U||
    !event->run_start||event->run_start>event->last_success||
    event->last_success>event->fault_end||event->fault_end>s->start||
    s->start-event->fault_end>BM_FAULT_FRESH_NS){ret=-EPROTO;goto finished;}
 ret=bm_reg(io,s,BM_SPM_REQUEST,&s->initial_request,BM_FULL);if(ret)goto finished;
 s->phase=BM_CLOCK;s->preheld=s->initial_request&1U;
 if(!s->preheld){ret=bm_smc_call(io,s,BM_REQUEST,0);if(ret)goto cleanup;}
 ret=bm_reg(io,s,BM_SPM_REQUEST,&s->request_after,BM_FAST);if(ret)goto cleanup;
 if(!(s->request_after&1U)){ret=-EHOSTDOWN;goto cleanup;}
 ret=bm_smc_call(io,s,BM_SETTLE,0);if(ret)goto cleanup;
 io->sleep_ms(io->context,3);
 ret=bm_reg(io,s,BM_SPM_REQUEST,&s->ack_before_read,BM_FAST);if(ret)goto cleanup;
 if((s->ack_before_read&0x11U)!=0x11U){ret=-EHOSTDOWN;goto cleanup;}
 s->phase=BM_TIME_OUT;
 ret=bm_reg(io,s,BM_TIMEOUT_REG,&s->timeout_before,BM_FAST);if(ret)goto cleanup;
 ret=bm_smc_call(io,s,BM_TIMEOUT,0);if(ret)goto cleanup;
 ret=bm_reg(io,s,BM_TIMEOUT_REG,&s->timeout_after,BM_FAST);if(ret)goto cleanup;
 if(s->timeout_after!=0x8001e848U){ret=-EIO;goto cleanup;}
 s->phase=BM_READING;
 for(pass=0;pass<2;pass++){
  for(index=0;index<BM_RANGES;index++){
   struct bm_block *b=&s->blocks[pass][index];unsigned words=0;
   /* One fast guard per edge, without a nested full-MDSS comparison. */
   ret=bm_reg(io,s,BM_SPM_REQUEST,&value,BM_FAST);if(ret)goto cleanup;
   if((value&0x11U)!=0x11U){ret=-EHOSTDOWN;goto cleanup;}
   b->begin=io->now(io->context);b->attempted=1;
   ret=io->read_block(io->context,index,s->data[pass]+bm_ranges[index].word,
                      bm_ranges[index].bytes,&words);
   io->order(io->context);b->end=io->now(io->context);b->words=words;
   if(words>bm_ranges[index].bytes/4U)ret=-EOVERFLOW;
   else s->words_read+=words;
   if(!ret&&words!=bm_ranges[index].bytes/4U)ret=-ENODATA;
   if(!ret)ret=bm_time(s,b->begin,b->end,0);
   b->error=ret;if(ret)goto cleanup;
   ret=bm_reg(io,s,BM_SPM_REQUEST,&value,BM_FAST);if(ret)goto cleanup;
   if((value&0x11U)!=0x11U){ret=-EHOSTDOWN;goto cleanup;}
  }
  ++s->data_passes;
 }
 for(index=0;index<BM_RANGES;index++)
  if(memcmp(s->data[0]+bm_ranges[index].word,s->data[1]+bm_ranges[index].word,
            bm_ranges[index].bytes))s->unequal_ranges|=1U<<index;
 if(io->history){ret=io->history(io->context,s->start,s->start+BM_CAPTURE_NS);if(ret)goto cleanup;}
 s->phase=BM_FINAL_CHECK;ret=bm_guard(io,s,BM_FULL);
cleanup:
 s->phase=BM_CLEANUP;
 if(s->request_attempted){
  int clean=bm_reg(io,s,BM_SPM_REQUEST,&value,BM_RESTORE);
  if(!clean&&(value&1U))clean=bm_smc_call(io,s,BM_RELEASE,1);
  bm_cleanup_error(s,clean);
  clean=bm_reg(io,s,BM_SPM_REQUEST,&s->release_after,BM_RESTORE);
  if(!clean&&(s->release_after&1U))clean=-EIO;
  bm_cleanup_error(s,clean);
 }
finished:
 s->error=ret;s->phase=BM_FINISHED;s->end=io->now(io->context);
 if(!s->error&&!s->cleanup_error)bm_cleanup_error(s,bm_time(s,s->start,s->end,1));
 s->complete=!s->error&&!s->cleanup_error&&s->data_passes==2;
 return s->error?s->error:s->cleanup_error;
}
static void bm_put32(unsigned char *p,bm_u32 value)
{unsigned i;for(i=0;i<4;i++)p[i]=(unsigned char)(value>>(8*i));}
static void bm_put64(unsigned char *p,bm_u64 value)
{unsigned i;for(i=0;i<8;i++)p[i]=(unsigned char)(value>>(8*i));}
static int bm_encode(const struct bm_state *s,unsigned char *out,unsigned bytes)
{
 unsigned i,p;
 if(!s||!out||bytes!=BM_WIRE_BYTES||s->smc_count>BM_MAX_SMC||s->guard_calls>BM_MAX_GUARDS)return -EINVAL;
 memset(out,0,bytes);memcpy(out,"A22XBM02",8);
 bm_put32(out+8,2);bm_put32(out+12,bytes);bm_put32(out+16,BM_HEADER);
 bm_put32(out+20,s->attempted);bm_put32(out+28,(bm_u32)s->error);
 bm_put32(out+32,s->phase);bm_put32(out+36,(bm_u32)s->cleanup_error);
 bm_put32(out+40,s->request_attempted|(s->preheld<<1)|(s->release_attempted<<2)|(s->timeout_attempted<<3));
 bm_put32(out+44,s->data_passes);bm_put32(out+48,BM_WORDS);bm_put32(out+52,BM_RANGES);
 bm_put32(out+56,s->smc_count);bm_put32(out+60,s->guard_calls);
 bm_put64(out+64,s->start);bm_put64(out+72,s->end);bm_put64(out+80,s->event.fault_end);
 bm_put64(out+88,s->event.run_start);bm_put64(out+96,s->event.last_success);
 bm_put32(out+104,s->initial_request);bm_put32(out+108,s->request_after);
 bm_put32(out+112,s->ack_before_read);bm_put32(out+116,s->release_after);
 bm_put32(out+120,s->timeout_before);bm_put32(out+124,s->timeout_after);
 bm_put32(out+128,s->words_read);bm_put32(out+132,s->event.pending);
 bm_put32(out+136,s->event.fs_count);bm_put32(out+140,s->event.fs_phase);
 bm_put32(out+144,s->event.hs2_verified);bm_put32(out+148,s->event.ready_count);
 bm_put32(out+152,(bm_u32)s->event.ready_error);bm_put32(out+156,s->event.stop);
 bm_put32(out+160,s->unequal_ranges);bm_put32(out+164,BM_MAX_GUARDS);
 for(i=0;i<BM_RANGES;i++){
  unsigned char *r=out+256+16*i;
  bm_put32(r,bm_banks[bm_ranges[i].bank]);bm_put32(r+4,bm_ranges[i].offset);
  bm_put32(r+8,bm_ranges[i].bytes);bm_put32(r+12,bm_ranges[i].word);
 }
 for(i=0;i<s->smc_count;i++){
  const struct bm_smc *c=&s->calls[i];unsigned char *r=out+BM_SMC_OFFSET+64*i;
  bm_put32(r,c->command);bm_put32(r+4,c->phase);bm_put64(r+8,c->begin);bm_put64(r+16,c->end);
  for(p=0;p<4;p++)bm_put64(r+24+8*p,c->reply.a[p]);
  bm_put32(r+56,(bm_u32)c->io_error);bm_put32(r+60,c->attempted);
 }
 for(p=0;p<2;p++)for(i=0;i<BM_RANGES;i++){
  const struct bm_block *b=&s->blocks[p][i];unsigned char *r=out+BM_BLOCK_OFFSET+(p*BM_RANGES+i)*32;
  bm_put64(r,b->begin);bm_put64(r+8,b->end);bm_put32(r+16,(bm_u32)b->error);
  bm_put32(r+20,b->words);bm_put32(r+24,b->attempted);
 }
 for(i=0;i<s->guard_calls;i++){
  const struct bm_guard_record *g=&s->guards[i];unsigned char *r=out+BM_GUARD_OFFSET+32*i;
  bm_put64(r,g->begin);bm_put64(r+8,g->end);bm_put32(r+16,(bm_u32)g->error);
  bm_put32(r+20,g->detail.kind);bm_put32(r+24,g->detail.offset);
  r[28]=g->detail.expected;r[29]=g->detail.observed;r[30]=g->mode;r[31]=g->phase;
 }
 for(p=0;p<2;p++)for(i=0;i<BM_WORDS;i++)bm_put32(out+BM_HEADER+(p*BM_WORDS+i)*4,s->data[p][i]);
#ifdef __KERNEL__
 smp_wmb();WRITE_ONCE(out[24],(unsigned char)s->complete);
#else
 atomic_thread_fence(memory_order_release);out[24]=(unsigned char)s->complete;
#endif
 return 0;
}
#endif
