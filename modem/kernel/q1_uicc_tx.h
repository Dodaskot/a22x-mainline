/* SPDX-License-Identifier: GPL-2.0-only */ #include "uicc_model.h"
#define Q1_UICC_FILE_GET 25U
/* Ordinary AP producer, sole owner of Q1 TX. No CCIF RX ACK, no RX cursor write.
 * The current RX write cut also binds the new query to this observed generation. */
static int q1_uicc_guard(const struct a22x_rpc_io *io,const struct q1_state *s,u32 floor)
{
 u32 busy,pending;
 int rc=io->fault(io->ctx);
 if (rc) return rc;
 busy=io->read(io->ctx,A22X_RPC_CCIF,4);
 pending=io->read(io->ctx,A22X_RPC_CCIF,16);
 if (busy&~A22X_READY_CCIF_MASK() || pending&~A22X_READY_CCIF_MASK()) return -EPROTO;
 if (io->read(io->ctx,A22X_RPC_RING,0)!=0xee0000ee || io->read(io->ctx,A22X_RPC_RING,4)!=0xee0000ee ||
     io->read(io->ctx,A22X_RPC_RING,A22X_RING_TAIL_AT(A22X_RPC_RING_NO))!=0xff0000ff || io->read(io->ctx,A22X_RPC_RING,A22X_RING_TAIL_AT(A22X_RPC_RING_NO)+4)!=0xff0000ff ||
     io->read(io->ctx,A22X_RPC_RING,16)!=Q1_RX || io->read(io->ctx,A22X_RPC_RING,28)!=Q1_TX) return -EPROTO;
 if (io->read(io->ctx,A22X_RPC_RING,8)!=s->rx || io->read(io->ctx,A22X_RPC_RING,24)!=s->tx) return -ESTALE;
 if (io->read(io->ctx,A22X_RPC_RING,20)!=s->tx || io->read(io->ctx,A22X_RPC_RING,12)!=floor) return -EAGAIN;
 return 0;
}
/* Redact the entire AID from the user-visible Q1 record. */
static int q1_uicc_file_tx(const struct a22x_rpc_io *io,struct q1_state *s,
                          struct uicc_flow *flow,u32 floor,u32 *attempted)
{
 u8 frame[80]={0},check[80],*r;u32 end,busy,mark,master=s->cap.master_next;
 int rc;
 if (*attempted || flow->phase!=UICC_AID_READY || s->cap.phase!=Q1_CAP_DONE || !s->cap.apps_issued) return -EALREADY;
 if (s->blocked && s->blocked!=EOPNOTSUPP && s->blocked!=ENOSPC) return -EPROTO;
 if (s->count>=Q1_MAX) return -ENOSPC;
 if (floor>=Q1_RX || (floor|s->rx|s->tx)&7 || s->rx>=Q1_RX || s->tx>=Q1_TX-80) return -ERANGE;
 rc=q1_uicc_guard(io,s,floor);if(rc)return rc;
 end=s->tx+80;
 rc=uicc_build(flow,1,s->cap.tx_next,master,frame+8,60);if(rc!=60)return -EPROTO;
 q1_put(frame,0xaabbaabb);q1_put(frame+4,60);q1_put(frame+72,0xccddeeff);q1_put(frame+76,0xccddeeff);
 io->copy_to(io->ctx,32+Q1_RX+s->tx,frame,80);io->order(io->ctx);
 io->copy_from(io->ctx,32+Q1_RX+s->tx,check,80);
 if(memcmp(frame,check,80)||memcmp(check+8+26,flow->aid,flow->aid_len))return -EIO;
 rc=q1_uicc_guard(io,s,floor);if(rc)return rc;
 *attempted=1;
 io->write(io->ctx,A22X_RPC_RING,24,end);io->order(io->ctx);
 if(io->read(io->ctx,A22X_RPC_RING,24)!=end)return -EIO;
 busy=io->read(io->ctx,A22X_RPC_CCIF,4);if(busy&~A22X_READY_CCIF_MASK())return -EPROTO;
 if(!(busy&2)){io->write(io->ctx,A22X_RPC_CCIF,4,2);io->write(io->ctx,A22X_RPC_CCIF,12,1);mark=1;}else mark=2;
 r=s->wire+64+s->count*Q1_RECORD;memset(r,0,Q1_RECORD);q1_put(r,s->rx);q1_put(r+4,s->rx);
 q1_put(r+8,s->tx);q1_put(r+12,end);q1_put(r+20,60);q1_put(r+24,Q1_UICC_FILE_GET);
 q1_put(r+28,2);q1_put(r+32,s->sequence);q1_put(r+36,mark);q1_put(r+40,floor);
 q1_put(r+44,1);q1_put(r+48,1);
 memcpy(r+192,frame+8,26);memcpy(r+192+42,frame+8+42,18);
 rc=uicc_published(flow,1,master);if(rc)return rc;
 s->cap.master_next=(master+1)&255;s->cap.tx_next=(s->cap.tx_next+1)&32767;
 s->tx=end;s->count++;q1_put(s->wire+12,s->count);q1_put(s->wire+16,s->rx);
 q1_put(s->wire+20,s->tx);q1_put(s->wire+24,s->sequence);return 0;
}
