// SPDX-License-Identifier: GPL-2.0-only
#include "gpio_service.h"
#include "gpio_map.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif
struct a22x_md_gpio a22x_md_gpios[A22X_MD_GPIO_COUNT] = {
 {"GPIO_FDD_BAND_SUPPORT_DETECT_1ST_PIN", 0},
 {"GPIO_FDD_BAND_SUPPORT_DETECT_2ND_PIN", 0},
 {"GPIO_FDD_BAND_SUPPORT_DETECT_3RD_PIN", 0},
 {"GPIO_FDD_BAND_SUPPORT_DETECT_4TH_PIN", 0},
 {"GPIO_FDD_BAND_SUPPORT_DETECT_5TH_PIN", 0},
 {"GPIO_RF_PWREN_RST_PIN", 0},
 {"GPIO_SIM1_HOT_PLUG", 0},
 {"GPIO_SIM1_SCLK", 0},
 {"GPIO_SIM1_SIO", 0},
 {"GPIO_SIM1_SRST", 0},
 {"GPIO_SIM2_HOT_PLUG", 0},
 {"GPIO_SIM2_SCLK", 0},
 {"GPIO_SIM2_SIO", 0},
 {"GPIO_SIM2_SRST", 0},
};
static u32 get32(const u8 *p)
{ return (u32)p[0] | (u32)p[1]<<8 | (u32)p[2]<<16 | (u32)p[3]<<24; }
static void put32(u8 *p,u32 x)
{ p[0]=x; p[1]=x>>8; p[2]=x>>16; p[3]=x>>24; }
int a22x_gpio_number_reply(const void *request, size_t n, unsigned int ordinal,
 void *out, size_t cap, struct a22x_rpc_query *query)
{
 const u8 *p=request;
 u8 result[40]={0};
 struct a22x_rpc_query q = {0};
 u32 length,aligned,channel,i,j;
 size_t name_size;
 if(!p||!out||!query)return -EINVAL;
 if(ordinal>=A22X_RPC_BATCH_LIMIT)return -EOPNOTSUPP;
 if(n<40||n>A22X_RPC_QUERY_MAX)return -EMSGSIZE;
 if(cap<40)return -ENOSPC;
 channel=ordinal?0x80000020|((ordinal-1)<<16):32;
 if(get32(p)||get32(p+4)!=n||get32(p+8)!=channel||get32(p+12)||
    get32(p+16)!=0x4002||get32(p+20)!=2)return -EOPNOTSUPP;
 length=get32(p+24);
 if(!length||length>64)return -EPROTO;
 aligned=(length+3)&~3U;
 if(n!=36+aligned||get32(p+28+aligned)!=4||get32(p+32+aligned)!=length)
  return -EPROTO;
 for(i=0;i<A22X_MD_GPIO_COUNT;i++) {
  name_size=strlen(a22x_md_gpios[i].name)+1;
  if(length<name_size||memcmp(p+28,a22x_md_gpios[i].name,name_size))continue;
  /* Declared trailing NULs occur in the first RF query. Alignment bytes
   * beyond declared length are deliberately ignored, matching vendor. */
  for(j=name_size;j<length;j++)if(p[28+j])return -EOPNOTSUPP;
  break;
 }
 if(i==A22X_MD_GPIO_COUNT)return -EOPNOTSUPP;
 if(!ordinal&&(n!=60||length!=24||strcmp(a22x_md_gpios[i].name,"GPIO_RF_PWREN_RST_PIN")))
  return -EOPNOTSUPP;
 q.operation=0x4002; q.reply0=a22x_md_gpios[i].pin; q.map_index=i; q.value=a22x_md_gpios[i].pin; q.request_size=n;
 q.rx_extent=((u32)n+23)&~7U;
 put32(result+4,40);put32(result+8,0x80000021|(ordinal<<16));
 put32(result+16,0xffff4002);put32(result+20,2);
 put32(result+24,4);put32(result+28,q.value);
 put32(result+32,4);put32(result+36,q.value);
 memcpy(out,result,40);*query=q;
 return 0;
}
