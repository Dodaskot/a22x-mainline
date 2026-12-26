/* SPDX-License-Identifier: GPL-2.0-only */
/* Public cache bank only. Count ALL covering/overlapping reserved-memory reg
 * tuples, not name matches. No new mapping, resource claim or data read. */
static int accb_bank_admission(void)
{
 struct device_node *parent,*node;
 struct resource r;
 unsigned int matches=0;
 bool malformed=false,exact=false;
 parent=of_find_node_by_path("/reserved-memory");
 if(!parent)return -ENODEV;
 for_each_child_of_node(parent,node){
  unsigned int i;
  for(i=0;of_get_address(node,i,NULL,NULL);i++){
   if(of_address_to_resource(node,i,&r)||r.end<r.start){malformed=true;continue;}
   if(r.start<=0x8c95ffffULL&&r.end>=0x8a000000ULL){
    ++matches;
    exact=r.start==0x8a000000ULL&&resource_size(&r)==0x2960000ULL&&
          of_property_read_bool(node,"no-map");
   }
  }
 }
 of_node_put(parent);
 if(malformed||matches!=1||!exact)return -EINVAL;
 if(region_intersects(0x8a000000ULL,0x2960000ULL,
                      IORESOURCE_SYSTEM_RAM,IORES_DESC_NONE)!=REGION_DISJOINT)
  return -EBUSY;
 return 0;
}
