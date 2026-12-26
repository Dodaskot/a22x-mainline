// SPDX-License-Identifier: GPL-2.0-only
#include "board_service.h"
#include "gpio_map.h"
#ifdef __KERNEL__
#include <linux/errno.h>
#include <linux/string.h>
#else
#include <errno.h>
#include <string.h>
#endif
u32 a22x_sim1_values[A22X_EINT_TYPES];
static u32 get32(const u8 *p)
{ return (u32)p[0] | (u32)p[1]<<8 | (u32)p[2]<<16 | (u32)p[3]<<24; }
static void put32(u8 *p, u32 x)
{ p[0]=x; p[1]=x>>8; p[2]=x>>16; p[3]=x>>24; }
int a22x_board_query_valid(const struct a22x_rpc_query *q)
{
 if (!q) return 0;
 if (q->operation == 0x4002)
  return q->map_index < A22X_MD_GPIO_COUNT && !q->attribute &&
   q->value == a22x_md_gpios[q->map_index].pin && q->reply0 == q->value;
 if (q->operation != 0x4005 || q->map_index > A22X_EINT_NAMES) return 0;
 if(q->attribute>=A22X_EINT_TYPES)return q->reply0==(u32)-12 && q->value==(u32)-12;
 return q->map_index ? q->reply0 == (u32)-11 && q->value == (u32)-11 :
  q->reply0 == 0 && q->value == a22x_sim1_values[q->attribute];
}
int a22x_board_rpc_reply(const void *request, size_t n, unsigned int ordinal,
 void *out, size_t cap, struct a22x_rpc_query *query)
{
 const u8 *p=request;
 struct a22x_rpc_query q={0};
 u8 result[40]={0};
 u32 len, aligned, i, j, attr;
 size_t namesize;
 if (!p || !out || !query) return -EINVAL;
 if (ordinal >= A22X_RPC_BATCH_LIMIT) return -EOPNOTSUPP;
 if (n < 40 || n > A22X_RPC_QUERY_MAX) return -EMSGSIZE;
 if (get32(p+16) == 0x4002)
  return a22x_gpio_number_reply(p,n,ordinal,out,cap,query);
 if (cap < 40) return -ENOSPC;
 if (!ordinal || n < 48 || get32(p) || get32(p+4)!=n ||
     get32(p+8)!=(0x80000020|((ordinal-1)<<16)) || get32(p+12) ||
     get32(p+16)!=0x4005 || get32(p+20)!=3) return -EOPNOTSUPP;
 len=get32(p+24);
 if (!len || len>56) return -EPROTO;
 aligned=(len+3)&~3U;
 if (n!=44+aligned || get32(p+28+aligned)!=4 ||
     get32(p+32+aligned)!=len || get32(p+36+aligned)!=4) return -EPROTO;
 attr=get32(p+40+aligned);
 /* Vendor strncmp stops at the first NUL. Bytes after it, even inside
  * the declared argument, are not part of the name (live PMIC1 query).
  * Keep bounds/termination/printable-name guards, no prefix matching. */
 for(j=0;j<len && p[28+j];j++)if(p[28+j]<0x21 || p[28+j]>0x7e)return -EOPNOTSUPP;
 if(!j || j==len)return -EOPNOTSUPP;
 for (i=0;i<A22X_EINT_NAMES;i++) {
  namesize=strlen(a22x_eint_names[i])+1;
  if (len<namesize || memcmp(p+28,a22x_eint_names[i],namesize)) continue;
  break;
 }
 /* Unknown names have no entry in the vendor four-name table.
  * Return QUERY_STRING error without accessing any hardware. */
 q.map_index=i; q.operation=0x4005; q.attribute=attr;
 q.reply0=attr>=A22X_EINT_TYPES?(u32)-12:i?(u32)-11:0;
 q.value=attr>=A22X_EINT_TYPES?(u32)-12:i?(u32)-11:a22x_sim1_values[attr];
 q.request_size=n; q.rx_extent=((u32)n+23)&~7U;
 put32(result+4,40); put32(result+8,0x80000021|(ordinal<<16));
 put32(result+16,0xffff4005); put32(result+20,2);
 put32(result+24,4); put32(result+28,q.reply0);
 put32(result+32,4); put32(result+36,q.value);
 memcpy(out,result,40); *query=q;
 return 0;
}
