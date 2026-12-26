/* SPDX-License-Identifier: GPL-2.0-only */
/* Validate every cached response source before publishing any RPC.
 * Named DT nodes are metadata. Never request IRQ0 or change pin state. */
static int guard_eint_metadata(void)
{
 static const char * const properties[]={"interrupts","debounce","sockettype","dedicated","src_pin"};
 static const char * const paths[]={"/md1_sim1_hot_plug_eint","/md1_sim2_hot_plug_eint"};
 struct device_node *node;
 unsigned int sim,i;
 u32 cells[2];
 int ret;
 for(sim=0;sim<2;sim++) {
  /* Mainline name lookup is case-sensitive, unlike the Android tree.
   * Bind the vendor uppercase request to the exact saved lowercase path. */
  node=of_find_node_by_path(paths[sim]);
  if(!node)return -ENODEV;
  ret=of_device_is_available(node)==!sim?0:-EINVAL;
  if(!sim&&!of_device_is_compatible(node,"mediatek,md1_sim1_hot_plug_eint-eint"))ret=-EINVAL;
  for(i=0;!ret&&i<ARRAY_SIZE(properties);i++) {
   if(sim) {if(of_find_property(node,properties[i],NULL))ret=-EINVAL;}
   else if(of_property_count_u32_elems(node,properties[i])!=2 ||
      of_property_read_u32_array(node,properties[i],cells,2))ret=-EINVAL;
   /* The same reading as the Titan 2 driver's mediatek,md-sim-eints row. */
   else switch(i) {
   case 0:a22x_sim1_values[0]=cells[0];a22x_sim1_values[2]=(cells[1]&5)?1:0;
          a22x_sim1_values[3]=(cells[1]&3)?1:0;break;
   case 1:a22x_sim1_values[1]=cells[1]/1000;break;
   case 2:a22x_sim1_values[4]=cells[1];break;
   case 3:a22x_sim1_values[5]=cells[1];break;
   case 4:a22x_sim1_values[6]=cells[1];break;
   }
  }
  of_node_put(node);
  if(ret)return ret;
 }
 /* Vendor scans MD1 SIM1..4 case-insensitively, ignoring availability.
  * SIM3/SIM4 must remain absent anywhere in the tree, including aliases
  * differing in case; do not fabricate a physical slot or IRQ. */
 for(node=of_find_all_nodes(NULL);node;node=of_find_all_nodes(node)) {
  for(sim=2;sim<A22X_EINT_NAMES;sim++)
   if(!strcasecmp(node->name,a22x_eint_names[sim])) {
    of_node_put(node);return -EINVAL;
   }
 }
 return 0;
}
