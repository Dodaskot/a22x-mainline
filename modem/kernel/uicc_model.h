/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_UICC_MODEL_H
#define A22X_UICC_MODEL_H
/* Samsung SIPC 4.1 GET-only application discovery + EF_ICCID READ BINARY.
 * The caller supplies epoch, transaction floor and own transport sequence.
 * AID stays in private RAM until cleared. No card number or digest is retained. */
enum uicc_phase { UICC_IDLE, UICC_APPS_PENDING, UICC_AID_READY, UICC_FILE_PENDING,
                  UICC_FILE_READ, UICC_GENERIC, UICC_FILE_STATUS, UICC_UNSUPPORTED,
                  UICC_RESET, UICC_NO_APPS };
struct uicc_flow {
 enum uicc_phase phase;
 u32 epoch, master;
 u8 aid[16], aid_len, sw1, sw2;
};
static void uicc_zero_aid(struct uicc_flow *s)
{
 unsigned int i;
 for(i=0;i<sizeof(s->aid);i++) ((volatile u8 *)s->aid)[i]=0;
 s->aid_len=0;
}
static void uicc_reset(struct uicc_flow *s)
{
 uicc_zero_aid(s);s->phase=UICC_RESET;s->master=0;s->sw1=0;s->sw2=0;
}
static int uicc_build(const struct uicc_flow *s,u32 epoch,u32 tx_seq,u32 master,u8 *packet,u32 size)
{
 u32 n,op;
 if(!s || !packet || epoch!=s->epoch || tx_seq>32767 || master>255) return -EINVAL;
 if(s->phase==UICC_IDLE) {n=23;op=15;}
 else if(s->phase==UICC_AID_READY && s->aid_len>=7 && s->aid_len<=16){n=60;op=5;}
 else return -EOPNOTSUPP;
 if(size<n)return -ENOSPC;
 memset(packet,0,n);q1_put(packet+4,n);q1_put(packet+8,194U|0x80000000U|(tx_seq<<16));
 packet[16]=n-16;packet[18]=(u8)master;packet[20]=5;packet[21]=op;packet[22]=2;
 if(op==5){
  u8 *b=packet+23;
  b[0]=0xb0;b[2]=s->aid_len;memcpy(b+3,s->aid,s->aid_len);
  b[19]=0xe2;b[20]=0x2f;b[21]=1;b[22]=0;b[23]=0x3f;b[36]=10;
 }
 return n;
}
static int uicc_published(struct uicc_flow *s,u32 epoch,u32 master)
{
 if(epoch!=s->epoch || master>255)return -EINVAL;
 if(s->phase==UICC_IDLE)s->phase=UICC_APPS_PENDING;
 else if(s->phase==UICC_AID_READY){
  s->phase=UICC_FILE_PENDING;uicc_zero_aid(s);
 } else return -EALREADY;
 s->master=master;return 0;
}
static int uicc_choose_app(struct uicc_flow *s,const u8 *b)
{
 static const u8 usim[]={0xa0,0,0,0,0x87,0x10,0x02};
 const u8 *chosen=NULL;u32 len=0,i;
 if(!b[0] || b[0]>10)return -EOPNOTSUPP;
 for(i=0;i<b[0];i++){
  const u8 *row=b+1+24*i;
  if(row[0]!=0)continue;  /* exact DZC3 RIL conversion table maps 0 to USIM */
  if(chosen || row[1]<sizeof(usim) || row[1]>sizeof(s->aid) ||
     memcmp(row+2,usim,sizeof(usim)))return -EOPNOTSUPP;
  chosen=row+2;len=row[1];
 }
 if(!chosen)return -EOPNOTSUPP;
 memcpy(s->aid,chosen,len);s->aid_len=len;return 0;
}
static int uicc_receive(struct uicc_flow *s,u32 epoch,int after_floor,const u8 *p,u32 n)
{
 u32 op;
 if(!s||!p||n<23 || !after_floor || epoch!=s->epoch)return 0;
 if(q1_u32(p) || q1_u32(p+4)!=n || (q1_u32(p+8)&65535)!=193 || q1_u32(p+12) ||
    (p[16]|((u32)p[17]<<8))!=n-16)return 0;
 if(n==23 && p[18]==255 && p[19]==255 && p[20]==1 && p[21]==1 && p[22]==3) {
  uicc_reset(s);return 1;
 }
 if(s->phase!=UICC_APPS_PENDING && s->phase!=UICC_FILE_PENDING)return 0;
 if(p[19]!=s->master || p[22]!=2)return 0;
 op=s->phase==UICC_APPS_PENDING?15:5;
 if(n==28 && p[20]==128 && p[21]==1 && p[23]==5 && p[24]==op && p[25]==2){
  uicc_zero_aid(s);s->phase=UICC_GENERIC;return 1;
 }
 if(p[20]!=5 || p[21]!=op)return 0;
 if(op==15){
  if ((n==24 || n==264) && !p[23]) {uicc_zero_aid(s);s->phase=UICC_NO_APPS;return 1;}
  int rc=(n==264)?uicc_choose_app(s,p+23):-EPROTO;
  if(rc){uicc_zero_aid(s);s->phase=UICC_UNSUPPORTED;}else s->phase=UICC_AID_READY;
  return 1;
 }
 if(n<26 || n!=26U+p[25]){s->phase=UICC_UNSUPPORTED;return 1;}
 s->sw1=p[23];s->sw2=p[24];
 if(s->sw1!=0x90 || s->sw2!=0){s->phase=UICC_FILE_STATUS;return 1;}
 /* Card response claims a successful EF read only with the full valid 10-byte
  * BCD ICCID. Nothing from this response is copied to any exported structure. */
 if(p[25]!=10 || !sim_card_identifier_valid(p+26)){s->phase=UICC_UNSUPPORTED;return 1;}
 s->phase=UICC_FILE_READ;return 1;
}
#endif
