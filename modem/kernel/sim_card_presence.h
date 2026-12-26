/* SPDX-License-Identifier: GPL-2.0-only */ /* A22x Samsung IPC0/1 RX. The output retains no digits, raw card bytes or digest. */
#ifndef A22X_SIM_CARD_PRESENCE_H
#define A22X_SIM_CARD_PRESENCE_H
#include "rings.h"
struct sim_card_slot { unsigned char type_report, identifier_read; };
struct sim_card_view {
 struct sim_card_slot slot[2];
 unsigned int cursor;
 int has_cursor;
};
static int sim_card_identifier_valid(const unsigned char *data)
{
 unsigned int i, digits=0;
 int padding=0;
 if (data[0]!=0x98) return 0; /* low-nibble first, telecommunications IIN 89 */
 for (i=0;i<20;i++) {
  unsigned int digit=(data[i/2] >> ((i%2)*4)) & 15;
  if (digit==15) { padding=1; continue; }
  if (digit>9 || padding) return 0;
  digits++;
 }
 return digits>=18;
}
static void sim_card_record(struct sim_card_view *view, const unsigned char *p, unsigned int n)
{
 unsigned int channel=sim_pin_le32(p+8)&65535U;
 struct sim_card_slot *s;
 if ((channel!=193 && channel!=195) || sim_pin_le32(p) || sim_pin_le32(p+4)!=n ||
     sim_pin_le32(p+12) || p[16]!=n-16 || p[17]!=0 || p[19]!=255 || p[22]!=3) return;
 s=&view->slot[channel==193?0:1];
 if ((n==23 && p[18]==255 && p[20]==1 && p[21]==1) ||
     (n==25 && p[20]==5 && p[21]==1 && p[23]==128)) {
  s->type_report=0; s->identifier_read=0;
  return;
 }
 if (p[20]!=5) return;
 if (n==24 && p[21]==7) s->type_report=1;
 if (n==34 && p[21]==12 && p[23]==10) s->identifier_read=sim_card_identifier_valid(p+24);
}
static int sim_card_scan(struct sim_card_view *view, const unsigned char *ring,
                         unsigned int cap, unsigned int rd, unsigned int wr)
{
 struct sim_card_view next=*view;
 unsigned int at=rd, available, n, extent;
 unsigned char header[8],tail[8],packet[34];
 if (cap<48 || cap>A22X_RING_RX(A22X_RPC_RING_NO) || ((cap|rd|wr)&7U) || rd>=cap || wr>=cap) return -1;
 available=sim_pin_dist(rd,wr,cap);
 if (next.has_cursor && next.cursor<cap && sim_pin_dist(rd,next.cursor,cap)<=available)
  at=next.cursor;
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
  if (n==23 || n==24 || n==25 || n==34) {
   sim_pin_copy(packet,ring,cap,at+8,n);
   sim_card_record(&next,packet,n);
  }
  available-=extent;
  at=(at+extent)%cap;
 }
 next.cursor=wr;
 next.has_cursor=1;
 *view=next;
 return 0;
}
#endif
