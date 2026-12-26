// Host check: the recorded boot of one phone, answered by nvfs from that phone's partitions.
#include "nvfs.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
static u32 rd(const u8*p){return p[0]|p[1]<<8|p[2]<<16|(u32)p[3]<<24;}
static u8*slurp(const char*p,size_t*n){FILE*f=fopen(p,"rb");if(!f){perror(p);exit(2);}fseek(f,0,SEEK_END);*n=ftell(f);rewind(f);u8*b=malloc(*n);if(fread(b,1,*n,f)!=*n)exit(2);fclose(f);return b;}
static struct nvfs fs;
int main(int c,char**v){
 size_t in,sn;u8*image=slurp(v[1],&in),*steps=slurp(v[2],&sn);static u8 out[NVFS_FRAME];
 if(nvfs_init(&fs,malloc,free)||nvfs_load(&fs,image,in)){puts("load failed");return 1;}
 printf("store: %u files, %u bytes reserved\n",fs.file_count,fs.bytes);
 unsigned total=0,same=0,shape=0,differ=0,refused=0,byop[64][4]={{0}};u32 ops[64]={0};unsigned nops=0;
 for(size_t at=0;at+12<=sn;){
  u32 k=rd(steps+at),qn=rd(steps+at+4),rn=rd(steps+at+8);const u8*q=steps+at+12,*want=q+qn;at+=12+qn+rn;
  /* The record of a WRITE in several frames keeps the length of its last frame. */
  static u8 fixed[NVFS_FRAME];if(rd(q+4)!=qn&&qn<=NVFS_FRAME){memcpy(fixed,q,qn);fixed[4]=qn;fixed[5]=qn>>8;fixed[6]=fixed[7]=0;q=fixed;}
  size_t n=0;u32 op=rd(q+16);unsigned o;for(o=0;o<nops&&ops[o]!=op;o++){} if(o==nops)ops[nops++]=op;
  int rc=nvfs_request(&fs,q,qn,rd(want+8),out,sizeof(out),&n);total++;
  int kind;
  if(rc!=1){kind=3;refused++;if(refused<=12)printf("step %u op %#x refused %d\n",k,op,rc);}
  else if(n==rn&&!memcmp(out,want,rn)){kind=0;same++;}
  else{
   /* Same length and same words up to the data: only file content differs. */
   size_t head=op==0x1022?56:op==0x1003?44:rn; if(head>rn)head=rn;
   /* A reply in several frames is recorded by its first frame only. */
   if(n>rn&&rn==3476&&!memcmp(out+8,want+8,head-8)){kind=1;shape++;}
   else if(n==rn&&!memcmp(out,want,head)){kind=1;shape++;}
   /* The size word of a failed COMPOUND is whatever the caller's memory held. */
   else if(op==0x1022&&n==rn&&rd(out+32)==0xfffffff7&&rd(want+32)==0xfffffff7){kind=1;shape++;}
   else{kind=2;differ++;if(differ<=25){printf("step %u op %#x: got %zu want %u words:",k,op,n,rn);for(unsigned i=6;i<14&&4*i<n&&4*i<rn;i++)printf(" %x/%x",rd(out+4*i),rd(want+4*i));puts("");}}
  }
  byop[o][kind]++;
 }
 printf("steps %u: identical %u, same shape with newer content %u, different %u, refused %u\n",total,same,shape,differ,refused);
 for(unsigned o=0;o<nops;o++)printf(" op %#x: identical %u, content %u, different %u, refused %u\n",ops[o],byop[o][0],byop[o][1],byop[o][2],byop[o][3]);
 printf("counters: missing %u created %u deleted %u writes %u\n",fs.missing,fs.created,fs.deleted,fs.writes);
 return 0;
}
