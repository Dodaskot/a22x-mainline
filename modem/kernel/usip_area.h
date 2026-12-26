/* SPDX-License-Identifier: GPL-2.0-only */
/* The part of the speech engine's shared memory that the phone side writes. The first 0x30000 bytes of the area belong
 * to it, the rest to the audio DSP (EMI_TABLE in Samsung's GPL mtk-usip.c). Its layout, as the phone's own software
 * makes it once per boot: a guard, two offsets, the speech parameters, a guard. The parameters are a store of whole
 * blocks one after the other; a message to the modem names one of them by its place in the store. Plain C, so that a PC
 * test can take it. */
#ifndef A22X_USIP_AREA_H
#define A22X_USIP_AREA_H
#define USIP_OURS 0x30000U
#define USIP_GUARD 0xc00U
#define USIP_GUARD_WORD 0x0a0a0a0aU
#define USIP_GUARD_WORDS 8U
#define USIP_PRIVATE_AT 0xc20U
#define USIP_PRIVATE 0xc28U
#define USIP_STORE_AT 0xc24U
#define USIP_STORE 0x4000U
#define USIP_END 0x2ffe0U
#define USIP_STORE_SIZE (USIP_END-USIP_STORE)
#define USIP_BLOCK 0xc000U	/* the one size of version 3.0 */
/* The place of the next block. A block is never split and 16 bytes stay free. The modem may still read the last block:
 * three fit, so the next place never touches it. */
static inline u32 usip_place(u32 next)
{
 return next>USIP_STORE_SIZE-16U-USIP_BLOCK?0:next;
}
/* Where the area lies for the phone side: inside the cached bank, at the distance the modem was told. 0: refuse. */
static inline u64 usip_address(u32 bank_ap,u32 bank_md,u32 bank_size,u32 md,u32 size)
{
 if(!bank_ap||size<USIP_OURS||md<bank_md||md-bank_md>bank_size||size>bank_size-(md-bank_md)||((md-bank_md)&0xfffU)||(bank_ap&0xfffU))return 0;
 return (u64)bank_ap+(md-bank_md);
}
static inline u32 usip_le16(const u8 *p){return p[0]|(u32)p[1]<<8;}
/* The modem reports the version of the parameters it reads with its alive message 0xafa0: a payload of type 0x1a with 32
 * bytes, in one piece; the second word is the version. Returns 0 for "no alive message", 1 with the version, or with 0
 * if the message has another form. */
static inline int usip_alive(const u8 *p,u32 n,u32 *version)
{
 if(n<16)return 0;
 if(usip_le16(p)==0xffff&&usip_le16(p+2)==0xffff){
  if(usip_le16(p+6)!=0xafa0)return 0;
  *version=0;return 1;
 }
 if(usip_le16(p+14)!=0xafa0)return 0;
 *version=n>=58&&usip_le16(p+16)==0x1234&&usip_le16(p+18)==0x1a&&usip_le16(p+20)==32&&usip_le16(p+22)==usip_le16(p+24)?usip_le16(p+28):0;
 return 1;
}
/* 3.0 in the upper byte, as the phone's own software requires. */
static inline int usip_version_ok(u32 version){return version>>8==0x30U;}
#endif
