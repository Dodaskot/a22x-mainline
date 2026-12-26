/* SPDX-License-Identifier: GPL-2.0-only */
#define Q1_POST_ATR 31U
static int c28_atr_tx(const struct a22x_rpc_io *io,struct q1_state *s,u32 floor,u32 ordinal)
{
 u8 frame[40]={0},check[40],*r;
 u32 end,busy,mark;
 int rc;
 if (!s || !io || !io->fault || !io->read || !io->write || !io->order || !io->copy_from || !io->copy_to) return -EINVAL;
 if (s->cap.apps_issued || s->cap.atr_attempted || s->cap.phase!=Q1_CAP_DONE || s->cap.atr_issued) return -EALREADY;
 if (s->blocked) return -EPROTO;
 if (s->count>=Q1_MAX) return -ENOSPC;
 if (floor>=Q1_RX || (floor|s->rx|s->tx)&7 || s->rx>=Q1_RX || s->tx>=Q1_TX-40) return -ERANGE;
 rc=q1_uicc_guard(io,s,floor);if(rc)return rc;
 end=s->tx+40;
 q1_put(frame,0xaabbaabb);q1_put(frame+4,23);
 q1_put(frame+12,23);q1_put(frame+16,194U|0x80000000U|((s->cap.tx_next&32767)<<16));
 frame[24]=7;frame[26]=(u8)s->cap.master_next;
 frame[28]=5;frame[29]=10;frame[30]=2;
 q1_put(frame+32,0xccddeeff);q1_put(frame+36,0xccddeeff);
 io->copy_to(io->ctx,32+Q1_RX+s->tx,frame,40);io->order(io->ctx);
 io->copy_from(io->ctx,32+Q1_RX+s->tx,check,40);if(memcmp(frame,check,40))return -EIO;
 rc=q1_uicc_guard(io,s,floor);if(rc)return rc;
 /* After this line a possibly published request must never be attempted twice. */
 s->cap.atr_attempted=1;
 io->write(io->ctx,A22X_RPC_RING,24,end);io->order(io->ctx);
 if (io->read(io->ctx,A22X_RPC_RING,24)!=end) return -EIO;
 busy=io->read(io->ctx,A22X_RPC_CCIF,4);
 if (busy&~A22X_READY_CCIF_MASK())return -EPROTO;
 if (!(busy&2)) {
  io->write(io->ctx,A22X_RPC_CCIF,4,2);io->write(io->ctx,A22X_RPC_CCIF,12,1);mark=1;
 } else mark=2;
 r=s->wire+64+s->count*Q1_RECORD;
 memset(r,0,Q1_RECORD);q1_put(r,s->rx);q1_put(r+4,s->rx);
 q1_put(r+8,s->tx);q1_put(r+12,end);q1_put(r+20,23);q1_put(r+24,Q1_POST_ATR);
 q1_put(r+28,2);q1_put(r+32,s->sequence);q1_put(r+36,mark);q1_put(r+40,floor);q1_put(r+44,0x0507);q1_put(r+48,ordinal);
 memcpy(r+192,frame+8,23);
 s->cap.atr_issued=1;s->cap.atr_master=s->cap.master_next;s->cap.atr_floor=floor;
 s->cap.master_next=(s->cap.master_next+1)&255;s->cap.tx_next=(s->cap.tx_next+1)&32767;
 s->tx=end;s->count++;q1_put(s->wire+12,s->count);q1_put(s->wire+16,s->rx);q1_put(s->wire+20,s->tx);q1_put(s->wire+24,s->sequence);
 return 0;
}
