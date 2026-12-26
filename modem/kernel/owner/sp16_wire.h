/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_SP16_WIRE_H
#define A22X_SP16_WIRE_H
/* Fixed source-qualified query. It cannot change logging mode/profile. */
static inline unsigned int sp16_wire_u32(const unsigned char *p)
{ return (unsigned int)p[0] | ((unsigned int)p[1]<<8) |
         ((unsigned int)p[2]<<16) | ((unsigned int)p[3]<<24); }
static inline void sp16_wire_put32(unsigned char *p,unsigned int v)
{ p[0]=(unsigned char)v;p[1]=(unsigned char)(v>>8);
  p[2]=(unsigned char)(v>>16);p[3]=(unsigned char)(v>>24); }
static inline void sp16_request(unsigned char out[12],unsigned int token,unsigned char sequence)
{
 unsigned int i;
 for(i=0;i<12;++i)out[i]=0;
 out[0]=0x59;sp16_wire_put32(out+4,token);out[9]=16;out[10]=sequence;
 for(i=0;i<11;++i)out[11]^=out[i];
}
static inline int sp16_reply_header_valid(const unsigned char in[16])
{
 unsigned int i,x=0;
 for(i=0;i<12;++i)x^=in[i];
 return in[0]==0x59 && in[1]==0 && in[2]==4 && in[3]==0 &&
        in[8]==1 && in[9]==16 && x==0;
}
#endif
