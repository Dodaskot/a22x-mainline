/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_PCMON_CORE_H
#define A22X_PCMON_CORE_H
#ifdef __KERNEL__
#include <linux/types.h>
#include <linux/errno.h>
#include <linux/string.h>
#include <linux/compiler.h>
#include <linux/smp.h>
typedef u32 pcm_u32;
typedef u64 pcm_u64;
#else
#include <stdint.h>
#include <errno.h>
#include <string.h>
#include <stdatomic.h>
typedef uint32_t pcm_u32;
typedef uint64_t pcm_u64;
#endif

#define PCM_RANGES 10U
#define PCM_WORDS 2096U
#define PCM_HEADER 2048U
#define PCM_WIRE_BYTES (PCM_HEADER + 2U * PCM_WORDS * 4U)
#define PCM_CAPTURE_NS 500000000ULL
#define PCM_CLEANUP_NS 1000000000ULL
#define PCM_FAULT_FRESH_NS 150000000ULL
#define PCM_MAX_SMC 6U
enum pcm_command {PCM_REQUEST, PCM_SETTLE, PCM_TIMEOUT, PCM_STOP, PCM_RESTART, PCM_RELEASE};
enum pcm_register {PCM_SPM_REQUEST, PCM_TIMEOUT_REG};
enum pcm_phase {PCM_NEW, PCM_INITIAL, PCM_CLOCK, PCM_TIME_OUT, PCM_STOPPING,
                PCM_READING, PCM_CLEANUP, PCM_FINISHED};
struct pcm_range {pcm_u32 offset,bytes,word;};
static const struct pcm_range pcm_ranges[PCM_RANGES] = {
 {0x1c00,0x100,0}, {0x1d00,0x100,64}, {0x1e00,0xb0,128},
 {0x1f00,0xb0,172}, {0x2000,0xb0,216}, {0x2100,0xb0,260},
 {0,0x700,304}, {0x700,0x700,752}, {0xe00,0x700,1200}, {0x1500,0x700,1648}
};
struct pcm_reply {pcm_u64 a[4];};
struct pcm_smc {
 pcm_u32 command,phase,attempted;
 int io_error;
 pcm_u64 begin,end;
 struct pcm_reply reply;
};
struct pcm_event {
 pcm_u64 run_start,last_success,fault_end;
 pcm_u32 pending,fs_count,fs_phase,hs2_verified,ready_count,stop;
 int ready_error;
};
struct pcm_state {
 pcm_u32 attempted,complete,phase,guard_calls,smc_count,words_read;
 pcm_u32 request_attempted,preheld,stop_attempted,restart_attempted,release_attempted;
 pcm_u32 timeout_attempted,data_passes;
 pcm_u32 initial_request,request_after,ack_before_stop,release_after,timeout_before,timeout_after;
 int error,cleanup_error;
 pcm_u64 start,end;
 struct pcm_event event;
 struct pcm_smc calls[PCM_MAX_SMC];
 pcm_u64 block_begin[2][PCM_RANGES],block_end[2][PCM_RANGES];
 pcm_u32 data[2][PCM_WORDS];
};
struct pcm_io {
 void *context;
 int (*guard_fn)(void *); /* Current claim, bootstrap/FS/HS2/RAM, powered domain,
                       * IRQ state and unchanged exception. No MMIO writes. */
 int (*read_reg)(void *,enum pcm_register,pcm_u32 *);
 int (*secure)(void *,enum pcm_command,struct pcm_reply *);
 int (*read_block)(void *,unsigned,pcm_u32 *,unsigned); /* Fixed range index. */
 pcm_u64 (*now)(void *);
 void (*sleep_ms)(void *,unsigned);
 void (*order)(void *);
};

static int pcm_guard(const struct pcm_io *io,struct pcm_state *s,int cleanup)
{
 pcm_u64 now=io->now(io->context),after;int ret;
 pcm_u64 limit=cleanup?PCM_CLEANUP_NS:PCM_CAPTURE_NS;
 if(now<s->start||now-s->start>=limit)return -ETIMEDOUT;
 ++s->guard_calls;ret=io->guard_fn(io->context);if(ret)return ret;
 after=io->now(io->context);
 return after<now||after<s->start||after-s->start>=limit?-ETIMEDOUT:0;
}
static int pcm_reg(const struct pcm_io *io,struct pcm_state *s,
 enum pcm_register reg,pcm_u32 *out,int cleanup)
{
 int ret=pcm_guard(io,s,cleanup);if(ret)return ret;
 ret=io->read_reg(io->context,reg,out);io->order(io->context);return ret;
}
static int pcm_smc_call(const struct pcm_io *io,struct pcm_state *s,
 enum pcm_command command,int cleanup)
{
 struct pcm_smc *call;int ret=pcm_guard(io,s,cleanup);
 if(ret)return ret;
 if(s->smc_count>=PCM_MAX_SMC)return -EOVERFLOW;
 call=&s->calls[s->smc_count++];call->command=command;call->phase=s->phase;
 call->begin=io->now(io->context);call->attempted=1;
 /* Record possible effects BEFORE calling. An error is not proof of no store. */
 if(command==PCM_REQUEST)s->request_attempted=1;
 if(command==PCM_TIMEOUT)s->timeout_attempted=1;
 if(command==PCM_STOP)s->stop_attempted=1;
 if(command==PCM_RESTART)s->restart_attempted=1;
 if(command==PCM_RELEASE)s->release_attempted=1;
 ret=io->secure(io->context,command,&call->reply);
 io->order(io->context);call->io_error=ret;call->end=io->now(io->context);
 if(ret)return ret;
 if(call->end<call->begin||call->end<s->start||
    call->end-s->start>=(cleanup?PCM_CLEANUP_NS:PCM_CAPTURE_NS))return -ETIMEDOUT;
 if(command==PCM_REQUEST||command==PCM_RELEASE)
  return call->reply.a[0]==~(pcm_u64)15?0:-EPROTO;
 if(command==PCM_SETTLE)return call->reply.a[0]==3?0:-EPROTO;
 return call->reply.a[0]? -EPROTO:0;
}
static void pcm_cleanup_error(struct pcm_state *s,int ret)
{if(ret&&!s->cleanup_error)s->cleanup_error=ret;}

static int pcm_capture(const struct pcm_io *io,struct pcm_state *s,const struct pcm_event *event)
{
 pcm_u32 value=0;unsigned pass,index;int ret;
 if(!io||!s||!event||!io->guard_fn||!io->read_reg||!io->secure||!io->read_block||
    !io->now||!io->sleep_ms||!io->order)return -EINVAL;
 if(s->attempted)return -EALREADY;
 s->attempted=1;s->phase=PCM_INITIAL;s->start=io->now(io->context);s->event=*event;
 if(event->fs_phase!=2||event->hs2_verified!=1||
    !event->ready_count||event->stop||
    (event->ready_error!=-EIO&&event->ready_error!=-EPROTO)||
    (event->pending&~0x17fU)!=0x10000U||
    !event->run_start||event->run_start>event->last_success||
    event->last_success>event->fault_end||event->fault_end>s->start||
    s->start-event->fault_end>PCM_FAULT_FRESH_NS){ret=-EPROTO;goto finished;}
 ret=pcm_reg(io,s,PCM_SPM_REQUEST,&s->initial_request,0);if(ret)goto finished;
 s->phase=PCM_CLOCK;s->preheld=s->initial_request&1U;
 if(!s->preheld){ret=pcm_smc_call(io,s,PCM_REQUEST,0);if(ret)goto cleanup;}
 ret=pcm_reg(io,s,PCM_SPM_REQUEST,&s->request_after,0);if(ret)goto cleanup;
 if(!(s->request_after&1)){ret=-EHOSTDOWN;goto cleanup;}
 ret=pcm_smc_call(io,s,PCM_SETTLE,0);if(ret)goto cleanup;
 io->sleep_ms(io->context,3);
 ret=pcm_reg(io,s,PCM_SPM_REQUEST,&s->ack_before_stop,0);if(ret)goto cleanup;
 if((s->ack_before_stop&0x11)!=0x11){ret=-EHOSTDOWN;goto cleanup;}
 s->phase=PCM_TIME_OUT;
 ret=pcm_reg(io,s,PCM_TIMEOUT_REG,&s->timeout_before,0);if(ret)goto cleanup;
 ret=pcm_smc_call(io,s,PCM_TIMEOUT,0);if(ret)goto cleanup;
 ret=pcm_reg(io,s,PCM_TIMEOUT_REG,&s->timeout_after,0);if(ret)goto cleanup;
 if(s->timeout_after!=0x8001e848U){ret=-EIO;goto cleanup;}
 s->phase=PCM_STOPPING;ret=pcm_smc_call(io,s,PCM_STOP,0);if(ret)goto cleanup;
 s->phase=PCM_READING;
 for(pass=0;pass<2;pass++){
  for(index=0;index<PCM_RANGES;index++){
   ret=pcm_guard(io,s,0);if(ret)goto cleanup;
   ret=pcm_reg(io,s,PCM_SPM_REQUEST,&value,0);if(ret)goto cleanup;
   if((value&0x11)!=0x11){ret=-EHOSTDOWN;goto cleanup;}
   s->block_begin[pass][index]=io->now(io->context);
   ret=io->read_block(io->context,index,s->data[pass]+pcm_ranges[index].word,
                      pcm_ranges[index].bytes);
   io->order(io->context);s->block_end[pass][index]=io->now(io->context);
   if(ret)goto cleanup;
   s->words_read+=pcm_ranges[index].bytes/4;
   ret=pcm_guard(io,s,0);if(ret)goto cleanup;
  }
  ++s->data_passes;
 }
 ret=0;
cleanup:
 s->phase=PCM_CLEANUP;
 if(s->stop_attempted){
  int clean=pcm_reg(io,s,PCM_SPM_REQUEST,&value,1);
  if(!clean&&(value&0x11)!=0x11)clean=-EHOSTDOWN;
  if(!clean)clean=pcm_smc_call(io,s,PCM_RESTART,1);
  pcm_cleanup_error(s,clean);
 }
 if(s->request_attempted){
  int clean=pcm_reg(io,s,PCM_SPM_REQUEST,&value,1);
  if(!clean&&(value&1))clean=pcm_smc_call(io,s,PCM_RELEASE,1);
  pcm_cleanup_error(s,clean);
  clean=pcm_reg(io,s,PCM_SPM_REQUEST,&s->release_after,1);
  if(!clean&&(s->release_after&1))clean=-EIO;
  pcm_cleanup_error(s,clean);
 }
finished:
 s->error=ret;s->phase=PCM_FINISHED;s->end=io->now(io->context);
 if(!s->error&&!s->cleanup_error&&(s->end<s->start||s->end-s->start>=PCM_CLEANUP_NS))
  s->cleanup_error=-ETIMEDOUT;
 s->complete=!s->error&&!s->cleanup_error&&s->data_passes==2;
 return s->error?s->error:s->cleanup_error;
}

static void pcm_put32(unsigned char *p,pcm_u32 value)
{unsigned i;for(i=0;i<4;i++)p[i]=(unsigned char)(value>>(8*i));}
static void pcm_put64(unsigned char *p,pcm_u64 value)
{unsigned i;for(i=0;i<8;i++)p[i]=(unsigned char)(value>>(8*i));}
static int pcm_encode(const struct pcm_state *s,unsigned char *out,unsigned bytes)
{
 unsigned i,p;if(!s||!out||bytes!=PCM_WIRE_BYTES)return -EINVAL;
 memset(out,0,bytes);memcpy(out,"A22XPC01",8);
 pcm_put32(out+8,1);pcm_put32(out+12,bytes);pcm_put32(out+16,PCM_HEADER);
 pcm_put32(out+20,s->attempted); /* Completion remains0 until all bytes exist. */
 pcm_put32(out+28,(pcm_u32)s->error);pcm_put32(out+32,s->phase);
 pcm_put32(out+36,(pcm_u32)s->cleanup_error);
 pcm_put32(out+40,s->request_attempted|(s->preheld<<1)|(s->stop_attempted<<2)|
  (s->restart_attempted<<3)|(s->release_attempted<<4)|(s->timeout_attempted<<5));
 pcm_put32(out+44,s->data_passes);pcm_put32(out+48,PCM_WORDS);
 pcm_put32(out+52,PCM_RANGES);pcm_put32(out+56,s->smc_count);pcm_put32(out+60,s->guard_calls);
 pcm_put64(out+64,s->start);pcm_put64(out+72,s->end);
 pcm_put64(out+80,s->event.fault_end);pcm_put64(out+88,s->event.run_start);
 pcm_put64(out+96,s->event.last_success);
 pcm_put32(out+104,s->initial_request);pcm_put32(out+108,s->request_after);
 pcm_put32(out+112,s->ack_before_stop);pcm_put32(out+116,s->release_after);
 pcm_put32(out+120,s->timeout_before);pcm_put32(out+124,s->timeout_after);
 pcm_put32(out+128,s->words_read);pcm_put32(out+132,s->event.pending);
 pcm_put32(out+136,s->event.fs_count);pcm_put32(out+140,s->event.fs_phase);
 pcm_put32(out+144,s->event.hs2_verified);pcm_put32(out+148,s->event.ready_count);
 pcm_put32(out+152,(pcm_u32)s->event.ready_error);pcm_put32(out+156,s->event.stop);
 for(i=0;i<PCM_RANGES;i++){
  unsigned char *r=out+256+24*i;
  pcm_put32(r,pcm_ranges[i].offset);pcm_put32(r+4,pcm_ranges[i].bytes);
  pcm_put32(r+8,PCM_HEADER+pcm_ranges[i].word*4);
  pcm_put32(r+12,PCM_HEADER+PCM_WORDS*4+pcm_ranges[i].word*4);
 }
 for(i=0;i<s->smc_count&&i<PCM_MAX_SMC;i++){
  const struct pcm_smc *c=&s->calls[i];unsigned char *r=out+512+64*i;
  pcm_put32(r,c->command);pcm_put32(r+4,c->phase);pcm_put64(r+8,c->begin);pcm_put64(r+16,c->end);
  for(p=0;p<4;p++)pcm_put64(r+24+8*p,c->reply.a[p]);
  pcm_put32(r+56,(pcm_u32)c->io_error);pcm_put32(r+60,c->attempted);
 }
 for(p=0;p<2;p++)for(i=0;i<PCM_RANGES;i++){
  unsigned char *r=out+1024+p*160+i*16;
  pcm_put64(r,s->block_begin[p][i]);pcm_put64(r+8,s->block_end[p][i]);
 }
 for(p=0;p<2;p++)for(i=0;i<PCM_WORDS;i++)
  pcm_put32(out+PCM_HEADER+(p*PCM_WORDS+i)*4,s->data[p][i]);
#ifdef __KERNEL__
 smp_wmb();WRITE_ONCE(out[24],(unsigned char)s->complete);
#else
 atomic_thread_fence(memory_order_release);out[24]=(unsigned char)s->complete;
#endif
 return 0;
}
#endif
