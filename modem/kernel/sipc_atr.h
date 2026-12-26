/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_SIPC_ATR_H
#define A22X_SIPC_ATR_H
enum c28_phase {ATR_IDLE, ATR_WAIT, ATR_VALID, ATR_GENERIC, ATR_INVALID, ATR_RESET};
struct c28_view {
 u32 phase,master,length,convention,source; /* no ATR bytes are stored */
};
static int c28_shape(const u8 *a,u32 n)
{
 u32 pos=2,hist,flags,non_t0=0,xor=0;
 if(n<2 || n>33 || (a[0]!=0x3b && a[0]!=0x3f))return 0;
 hist=a[1]&15;flags=a[1]>>4;
 while(flags){
  pos+=!!(flags&1)+!!(flags&2)+!!(flags&4);
  if(pos>n)return 0;
  if(!(flags&8))break;
  if(pos>=n)return 0;
  non_t0|=!!(a[pos]&15);flags=a[pos++]>>4;
 }
 if(pos+hist+non_t0!=n)return 0;
 if(non_t0)for(pos=1;pos<n;pos++)xor^=a[pos];
 return xor==0;
}
static int c28_apps_absent(const u8 *p,u32 n,u32 master)
{
 return n==28 && !q1_u32(p) && q1_u32(p+4)==28 && (q1_u32(p+8)&65535)==193 && !q1_u32(p+12) &&
  p[16]==12 && !p[17] && p[19]==master && p[20]==128 && p[21]==1 && p[22]==2 &&
  p[23]==5 && p[24]==15 && p[25]==2 && p[26]==10 && !p[27];
}
/* 1=matched reply, 2=reset, 0=not the transaction. Caller validates the generation, window and sequence. */
static int c28_receive(struct c28_view *v,const u8 *p,u32 n)
{
 u32 len,i;
 if(v->phase!=ATR_WAIT || n<23 || q1_u32(p) || q1_u32(p+4)!=n || (q1_u32(p+8)&65535)!=193 ||
    q1_u32(p+12) || (p[16]|(u32)p[17]<<8)!=n-16)return 0;
 if(n==23 && p[18]==255 && p[19]==255 && p[20]==1 && p[21]==1 && p[22]==3){v->phase=ATR_RESET;return 2;}
 if(p[19]!=v->master || p[22]!=2)return 0;
 if(n==28 && p[20]==128 && p[21]==1 && p[23]==5 && p[24]==10 && p[25]==2){v->phase=ATR_GENERIC;return 1;}
 if(n!=280 || p[20]!=5 || p[21]!=10)return 0;
 len=p[23];v->phase=ATR_INVALID;
 if(!c28_shape(p+24,len))return 1;
 for(i=24+len;i<n;i++)if(p[i])return 1;
 v->phase=ATR_VALID;v->length=len;v->convention=p[24]==0x3b?1:2;return 1;
}
#endif
