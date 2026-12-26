/* SPDX-License-Identifier: GPL-2.0-only */ /* Read-only decoder of published CCCI queue 1 RX packets (MediaTek + Samsung SIPC).
 * The cursor is local to this observer. It never advances the AP transport cursor.
 * The structures below hold state labels and event counts, never card identifiers. */
#ifndef A22X_SIM_PIN_OBSERVER_H
#define A22X_SIM_PIN_OBSERVER_H
#include "rings.h"
#include "card_word.h"
struct sim_pin_slot {
 unsigned int count;
 unsigned char status;
 unsigned char card_status;
 unsigned char has_card_status;
 unsigned char facility;
};
enum sim_pin_query_phase { PIN_NOT_SENT, PIN_BEFORE_FLOOR, PIN_WAITING, PIN_ANSWERED, PIN_RESET, PIN_RX_GAP, PIN_GENERIC };
struct sim_pin_query {
 unsigned int floor, master, prev_ccci;
 unsigned char phase, status, facility;
};
struct sim_pin_snapshot {
 struct sim_pin_query query;
 struct sim_pin_slot slot[2];
 unsigned int cursor;
 int has_cursor;
};
static const char *sim_pin_label(unsigned int code)
{
 static const char *const locks[] = {
  "READY", "SIM_LOCK_REQUIRED", "INSIDE_PF_ERROR", "LOCK_SC", "LOCK_FD",
  "LOCK_PN", "LOCK_PU", "LOCK_PP", "LOCK_PC"
 };
 static const char *const extended[] = {
  "CARD_NOT_PRESENT", "CARD_ERROR", "INIT_COMPLETE", "PB_INIT_COMPLETE"
 };
 if (code < sizeof(locks)/sizeof(locks[0])) return locks[code];
 if (code >= 128 && code <= 131) return extended[code-128];
 return 0;
}
/* SC facility substate; values source-qualified, locked A22x traces pending. */
static const char *sim_pin_refined_label(unsigned int status,unsigned int facility)
{
 if(status==3) {
  switch(facility) {
  case 1:return "PIN_REQUIRED";
  case 2:return "PUK_REQUIRED";
  case 5:return "CARD_BLOCKED";
  }
 }
 return sim_pin_label(status);
}
static const char *sim_query_label(const struct sim_pin_query *q)
{
 switch(q->phase) {
 case PIN_BEFORE_FLOOR: case PIN_WAITING: return "PENDING";
 case PIN_ANSWERED: {
  const char *label=sim_pin_refined_label(q->status,q->facility);
  return label ? label : "UNRECOGNIZED";
 }
 case PIN_RESET:return "RESET";
 case PIN_RX_GAP:return "RX_GAP";
 case PIN_GENERIC:return "GENERIC_RESPONSE";
 default:return "NOT_SENT";
 }
}
static unsigned int sim_pin_le32(const unsigned char *p)
{
 return (unsigned int)p[0] | ((unsigned int)p[1]<<8) |
        ((unsigned int)p[2]<<16) | ((unsigned int)p[3]<<24);
}
static unsigned int sim_pin_dist(unsigned int a, unsigned int b, unsigned int cap)
{
 return b >= a ? b-a : cap-a+b;
}
static void sim_pin_copy(unsigned char *dst, const unsigned char *ring,
                         unsigned int cap, unsigned int start, unsigned int n)
{
 start %= cap;
 while (n--) {
  *dst++=ring[start++];
  if (start==cap) start=0;
 }
}
static void sim_pin_state(struct sim_pin_slot *s, unsigned int code, unsigned int facility)
{
 s->has_card_status=1;
 s->card_status=code;
 s->facility=facility;
}
static void sim_pin_packet(struct sim_pin_snapshot *state, const unsigned char *p)
{
 unsigned int channel = sim_pin_le32(p+8) & 65535U;
 unsigned int slot;
 enum card_word said;
 if (channel != 193 && channel != 195) return;
 if (sim_pin_le32(p) || sim_pin_le32(p+12)) return;
 slot = channel == 193 ? 0 : 1;
 if (sim_pin_le32(p+4)==23 && p[16]==7 && !p[17] && p[18]==255 &&
     p[19]==255 && p[20]==1 && p[21]==1 && p[22]==3) {
  /* Stock PHONE_PWR_UP invalidates any card report from the previous boot. */
  struct sim_pin_slot reset={0};
  state->slot[slot]=reset;
  return;
 }
 /* The answer to a question says the same as a report, as in the stock RIL. */
 if ((p[22]!=3 && !(p[22]==2 && p[21]==1)) || p[20]!=5 || p[16]!=sim_pin_le32(p+4)-16 || p[17]) return;
 if (p[21]==7 && sim_pin_le32(p+4)==24) {
  if (card_type_word(p[23])==CARD_ABSENT) sim_pin_state(&state->slot[slot],128,0);
  return;
 }
 if (p[21]!=1 || sim_pin_le32(p+4)!=25) return;
 if (state->slot[slot].count != ~0U) state->slot[slot].count++;
 if (sim_pin_label(p[23])) state->slot[slot].status=p[23];
 said=card_status_word(p[23]);
 if (said==CARD_USED && !state->slot[slot].has_card_status) said=CARD_READY;
 switch (said) {
 case CARD_READY: sim_pin_state(&state->slot[slot],0,0); break;
 case CARD_ABSENT: sim_pin_state(&state->slot[slot],128,0); break;
 case CARD_ERROR: case CARD_LOCK: sim_pin_state(&state->slot[slot],sim_pin_label(p[23])?p[23]:1,p[24]); break;
 case CARD_OTHER: sim_pin_state(&state->slot[slot],2,0); break;
 case CARD_USED: case CARD_SAME: break;
 }
}
/* The query only owns a typed answer on IPC0 after the publication floor.
 * Track every intervening IPC0 header, even a large unrelated notification.
 * A later PHONE_PWR_UP invalidates every earlier solicited result. */
static void sim_pin_query_packet(struct sim_pin_query *q, const unsigned char *p, unsigned int n)
{
 unsigned int word,seq;
 if (q->phase!=PIN_WAITING && q->phase!=PIN_ANSWERED && q->phase!=PIN_GENERIC) return;
 word=sim_pin_le32(p+8);
 if ((word&65535)!=193) return;
 if(sim_pin_le32(p) || sim_pin_le32(p+4)!=n || sim_pin_le32(p+12) ||
    n<23 || (unsigned int)(p[16] | (p[17]<<8))!=n-16) {
  q->phase=PIN_RX_GAP; return;
 }
 seq=(word>>16)&32767;
 if ((word>>31) && q->prev_ccci && ((seq-q->prev_ccci)&32767)!=1) {
  q->phase=PIN_RX_GAP;return;
 }
 q->prev_ccci=seq;
 if (n==23 && p[18]==255 && p[19]==255 && p[20]==1 && p[21]==1 && p[22]==3) {
  q->phase=PIN_RESET;return;
 }
 /* Stock generic response echoes the requested group/index/type and AP
  * master sequence. Its result word never describes a physical card state. */
 if (n==28 && p[19]==q->master && p[20]==0x80 && p[21]==1 && p[22]==2 &&
     p[23]==5 && p[24]==1 && p[25]==2) {
  q->phase=(q->phase==PIN_WAITING)?PIN_GENERIC:PIN_RX_GAP;
  return;
 }
 if (n==25 && p[19]==q->master && p[20]==5 && p[21]==1 && p[22]==2) {
  if(q->phase!=PIN_WAITING) {q->phase=PIN_RX_GAP;return;}
  q->status=p[23];q->facility=p[24];q->phase=PIN_ANSWERED;
 }
}
/* The caller commits next only if both published ring cursors still match.
 * Parse complete envelopes from a known frame boundary; reject a malformed
 * interval as a unit. Never search arbitrary data for a message signature. */
static int sim_pin_scan(struct sim_pin_snapshot *next, const unsigned char *ring,
                        unsigned int cap, unsigned int rd, unsigned int wr)
{
 unsigned int at, available, n, extent;
 unsigned char header[8], tail[8], packet[28];
 if (cap<32 || cap>A22X_RING_RX(A22X_RPC_RING_NO) || (cap|rd|wr)&7U || rd>=cap || wr>=cap) return -1;
 at=rd;
 available=sim_pin_dist(rd,wr,cap);
 if (next->has_cursor && next->cursor<cap &&
     sim_pin_dist(rd,next->cursor,cap)<=available)
  at=next->cursor;
 available=sim_pin_dist(at,wr,cap);
 while (available) {
  if (available<32) return -1;
  sim_pin_copy(header,ring,cap,at,8);
  n=sim_pin_le32(header+4);
  if (sim_pin_le32(header)!=0xaabbaabbU || n<16 || n>cap-16) return -1;
  extent=(n+23U)&~7U;
  if (extent>available) return -1;
  sim_pin_copy(tail,ring,cap,at+extent-8,8);
  if (sim_pin_le32(tail)!=0xccddeeffU || sim_pin_le32(tail+4)!=0xccddeeffU) return -1;
  if (next->query.phase==PIN_BEFORE_FLOOR && at==next->query.floor)
   next->query.phase=PIN_WAITING;
  if (next->query.phase==PIN_WAITING || next->query.phase==PIN_ANSWERED || next->query.phase==PIN_GENERIC) {
   unsigned int prefix=n<sizeof(packet)?n:sizeof(packet);
   sim_pin_copy(packet,ring,cap,at+8,prefix);
   sim_pin_query_packet(&next->query,packet,n);
  }
  if (n>=23 && n<=25) {
   sim_pin_copy(packet,ring,cap,at+8,n);
   if (sim_pin_le32(packet+4)==n) sim_pin_packet(next,packet);
  }
  available-=extent;
  at=(at+extent)%cap;
 }
 next->cursor=wr;
 next->has_cursor=1;
 return 0;
}
#endif
