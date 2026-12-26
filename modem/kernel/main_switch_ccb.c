// SPDX-License-Identifier: GPL-2.0-only
/* A22x CCCI runtime module: LK-tag memory layout, general NV file service,
 * DT-driven board RPC, generic queue-0 control/system dispatcher, and SIPC/DPMAIF. */
#include "publish.h"
#include "ccism_profile.h"
#include "t01b_profile.h"
#include "ccb_diag.h"
#include "q0_ctl.h"
#include "cycle_api.h"
#include "owner_link.h"
#include "owner/stages.h"
#include "rpc_send.h"
#include "gpio_map.h"
#include "board_service.h"
#include "rx.h"
#include "a22x_ccci_ring_layout.h"
#include "rings.h"
#include "soc_regs.h"
static const struct a22x_ccci_ring_size normal_sizes[16] = A22X_NORMAL_SIZES_INIT;
#include <linux/clk.h>
#include <linux/clk-provider.h>
#include <linux/debugfs.h>
#include <linux/delay.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/irq.h>
#include <linux/irqdomain.h>
#include <linux/ktime.h>
#include <linux/mfd/syscon.h>
#include <linux/module.h>
#include <linux/of_address.h>
#include <linux/of_irq.h>
#include <linux/of_platform.h>
#include <linux/overflow.h>
#include <linux/platform_device.h>
#include <linux/pm_runtime.h>
#include <linux/regmap.h>
#include <linux/seq_file.h>
#include <linux/slab.h>
#include <linux/unaligned.h>
#include <linux/vmalloc.h>

#define A22X_FS_RING_OFFSET A22X_RING_OFF(A22X_FS_RING)
#define RT_NV_BATCH 20480


static u32 fs_count;
/* The modem starter always manages the power cycle. */
static bool cycle_managed = true;
module_param(cycle_managed, bool, 0400);
static int (*cycle_claim_fn)(void);
static void (*cycle_release_fn)(void);
static bool cycle_owned;

static void drop_cycle_claim(void)
{
 if (cycle_owned) cycle_release_fn();
 cycle_owned = false;
 if (cycle_release_fn) a22x_owner_put(a22x_ccci_cycle_release);
 if (cycle_claim_fn) a22x_owner_put(a22x_ccci_cycle_claim);
 cycle_release_fn = NULL;
 cycle_claim_fn = NULL;
}

static int take_cycle_claim(void)
{
 int ret;
 if (!cycle_managed) return 0;
 cycle_claim_fn = a22x_owner_get(a22x_ccci_cycle_claim);
 cycle_release_fn = a22x_owner_get(a22x_ccci_cycle_release);
 if (!cycle_claim_fn || !cycle_release_fn) {
  drop_cycle_claim();
  return -ENODEV;
 }
 ret = cycle_claim_fn();
 if (ret) { drop_cycle_claim(); return ret; }
 cycle_owned = true;
 return 0;
}

static void __iomem *ccif_map, *runtime_map, *rings_map;
static struct dentry *root;
static unsigned int irqs[3];
static const unsigned int spi[] = A22X_MT6833_MD_SPI;	/* guard only; the number used is the tree's */
static const unsigned int types[] = {IRQ_TYPE_EDGE_RISING, IRQ_TYPE_LEVEL_HIGH, IRQ_TYPE_LEVEL_HIGH};
static struct a22x_runtime_cap caps[64];
static struct a22x_publish_scratch scratch;
static struct a22x_publish_result pub;
static struct a22x_packet_info packet_info;
static u8 ap[2048], reply[172], hs1[240], packet[4096];
static u8 *snapshot;
static u8 rpc_request[A22X_RPC_BATCH_LIMIT][A22X_RPC_QUERY_MAX], rpc_response[A22X_RPC_BATCH_LIMIT][40];
static struct a22x_rpc_send_result rpc_sent[A22X_RPC_BATCH_LIMIT];
static u32 rpc_count, observed_consumed;
static u32 busy_waits, tx_waits;
static u32 expected_reads[16];
static u32 rpc_tx_read_end, rpc_tx_write_end;
static size_t runtime_used;
static struct a22x_ccb_diag ccb_diag;
static bool ccb_publish_called, ccb_observer_called;
static u32 packet_size, packet_queue = ~0U, pending, busy, poll_count;
static u32 read_before[16], write_before[16], read_after[16], write_after[16];
static int result;
static const char *stage = "preflight";
static u64 started_ns, elapsed_ns, last_rpc_ns, last_consumed_ns;
static void __iomem *debug_map;
static u8 debug_data[3][0x4000];
static u64 debug_capture_ns[3];
static u32 debug_captured, debug_equal, debug_sram_data1;
static struct debugfs_blob_wrapper blobs[9];
#include "guard.inc"
#include "dt_regs.inc"

static bool md_irq_owned;
#define A22X_FS_PENDING_NEEDED() (!md_irq_owned)
static int fault_check(void *unused)
{
 unsigned int i;
 bool masked, active, is_pending;
 int ret;
 (void)unused;
 for (i = 0; i < 3; i++) {
  if (i == 1 && md_irq_owned) continue; /* the CCIF interrupt is in use by the service itself */
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_MASKED, &masked);
  if (ret) return ret;
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_ACTIVE, &active);
  if (ret) return ret;
  if (!masked || active) {
   pr_err("a22x_ccci_runtime_probe: guard IRQ%u masked=%u active=%u\n", irqs[i], masked, active);
   return -EBUSY;
  }
  ret = irq_get_irqchip_state(irqs[i], IRQCHIP_STATE_PENDING, &is_pending);
  if (ret) return ret;
  if (i != 1 && is_pending) {
   pr_err("a22x_ccci_runtime_probe: fault IRQ%u pending=1\n", irqs[i]);
   return -EIO;
  }
 }
 return 0;
}
static void __iomem *base(enum a22x_area area)
{ return area == A22X_CCIF ? ccif_map : runtime_map; }
static u32 hw_read(void *unused, enum a22x_area area, u32 offset)
{ (void)unused; return readl(base(area) + offset); }
static void hw_write(void *unused, enum a22x_area area, u32 offset, u32 value)
{ (void)unused; writel(value, base(area) + offset); }
static void hw_from(void *unused, enum a22x_area area, u32 off, void *out, size_t n)
{
 size_t i;
 (void)unused;
 if (area == A22X_CCIF) {
  for (i = 0; i < n; i += 4)
   put_unaligned_le32(readl(ccif_map + off + i), (u8 *)out + i);
 } else memcpy_fromio(out, runtime_map + off, n);
}
static void hw_to(void *unused, enum a22x_area area, u32 off, const void *in, size_t n)
{
 size_t i;
 (void)unused;
 if (area == A22X_CCIF) {
  for (i = 0; i < n; i += 4)
   writel(get_unaligned_le32((const u8 *)in + i), ccif_map + off + i);
 } else memcpy_toio(runtime_map + off, in, n);
}
static void hw_barrier(void *unused) { (void)unused; mb(); }
static const struct a22x_publish_io io = {
 .read = hw_read, .write = hw_write, .copy_from = hw_from, .copy_to = hw_to,
 .order = hw_barrier, .fault = fault_check,
};
#include "nvsvc.inc"
static void a22x_ee_report_from_pkt(const void *buf, size_t len, const char *from);
static void a22x_ee_report_capture(const char *when, int err, u32 odd);
static void ee_report_debugfs(struct dentry *dir);
#include "lktags.inc"

static int guard_consys_reserved_memory(void)
{
 struct resource res;
 if (!a22x_mem.valid) return -ENODATA;
 if (lk_resv_mem("mediatek,ap_md_c_smem", "ap_md_c_smem", &res)) return -ENODEV;
 return res.start == a22x_mem.cached_ap && resource_size(&res) == a22x_mem.cached_size ? 0 : -ERANGE;
}

static int guard_gpio_mapping(void)
{
 struct device_node *node, *provider;
 struct platform_device *device;
 u32 cells[3], common_phandle = 0, count, ranges[4], i;
 struct resource resource;
 int ret;
 node = of_find_compatible_node(NULL, NULL, "mediatek,gpio_usage_mapping");
 if (!node) return -ENODEV;
 for (i = 0; i < A22X_MD_GPIO_COUNT; i++) {
  if (of_property_count_u32_elems(node, a22x_md_gpios[i].name) != 3) {
   of_node_put(node); return -EINVAL;
  }
  ret = of_property_read_u32_array(node, a22x_md_gpios[i].name, cells, 3);
  if (ret || cells[2] || (i && cells[0] != common_phandle)) {
   of_node_put(node); return -EINVAL;
  }
  a22x_md_gpios[i].pin = cells[1];
  common_phandle = cells[0];
 }
 of_node_put(node);
 provider = of_find_node_by_phandle(cells[0]);
 if (!provider) return -ENODEV;
 ret = of_device_is_compatible(provider, "mediatek,mt6833-pinctrl") &&
     of_property_read_bool(provider, "gpio-controller") &&
     !of_property_read_u32(provider, "#gpio-cells", &count) && count == 2 ? 0 : -EINVAL;
 if (ret || of_device_is_available(provider) || of_find_property(provider, "reg", NULL)) {
  of_node_put(provider); return -EINVAL;
 }
 of_node_put(provider);
 provider = of_find_node_by_path("/pinctrl@10005000");
 if (!provider) return -ENODEV;
 ret = of_device_is_available(provider) && of_device_is_compatible(provider, "mediatek,mt6833-pinctrl") &&
     of_property_read_bool(provider, "gpio-controller") &&
     !of_property_read_u32(provider, "#gpio-cells", &count) && count == 2 &&
     !of_address_to_resource(provider, 0, &resource) && resource.start == 0x10005000 && resource_size(&resource) == 0x1000 &&
     of_property_count_u32_elems(provider, "gpio-ranges") == 4 &&
     !of_property_read_u32_array(provider, "gpio-ranges", ranges, 4) && ranges[0] == provider->phandle &&
     ranges[1] == 0 && ranges[2] == 0 && ranges[3] == 201 ? 0 : -EINVAL;
 device = of_find_device_by_node(provider); of_node_put(provider);
 if (!device || !device->dev.driver) ret = -ENODEV;
 if (device) put_device(&device->dev);
 return ret;
}
#include "eint_guard.inc"
#include "debug_capture.inc"

static int snapshot_counters(u32 *reads, u32 *writes)
{
 unsigned int i;
 u32 off = 0;
 for (i = 0; i < 16; i++) {
  reads[i] = readl(rings_map + off + 8);
  writes[i] = readl(rings_map + off + 12);
  if (readl(rings_map + off + 16) != normal_sizes[i].rx ||
      readl(rings_map + off + 28) != normal_sizes[i].tx) return -EPROTO;
  off += A22X_RING_SPAN(normal_sizes[i].rx, normal_sizes[i].tx);
 }
 return off == A22X_RING_USED ? 0 : -EPROTO;
}

static int observe_first_packet(void)
{
 const u64 observe_started = ktime_get_ns();
 u64 deadline = observe_started + 30000000000ULL;
 while (ktime_get_ns() < deadline) {
  u32 off = 0;
  unsigned int i;
  int ret = fault_check(NULL);
  poll_count++;
  if (ret) return ret;
  pending = readl(ccif_map + 0x10); busy = readl(ccif_map + 4);
  if (pending & ~0x17fU) {
   a22x_ee_report_capture("boot-ccif", -EPROTO, pending & ~0x17fU);
   return -EPROTO;
  }
  for (i = 0; i < 16; i++) {
   u32 rx = normal_sizes[i].rx, tx = normal_sizes[i].tx, n = A22X_RING_SPAN(rx, tx);
   u32 rd = readl(rings_map + off + 8), wr = readl(rings_map + off + 12);
   struct a22x_rx_result decoded;
   if (rd != expected_reads[i] || (!rx && (rd || wr))) return -EPROTO;
   if (rx && rd != wr) {
    if (rd >= rx || wr >= rx || ((rd | wr) & 7)) return -EPROTO;
    rmb();
    memcpy_fromio(snapshot, rings_map + off, n);
    put_unaligned_le32(wr, snapshot + 12);
    ret = a22x_ring_rx_peek(snapshot, n, rx, tx, packet, sizeof(packet), &decoded);
    if (ret && ret != -EAGAIN) return ret;
    if (!ret) {
     packet_size = decoded.packet_size; packet_queue = i;
     ret = a22x_classify_packet(packet, packet_size, &packet_info);
     if (ret) return ret;
     ret = fault_check(NULL);
     if (ret) return ret;
     pending = readl(ccif_map + 0x10); busy = readl(ccif_map + 4);
     if (pending & ~0x17fU) {
      a22x_ee_report_capture("boot-ccif", -EPROTO, pending & ~0x17fU);
      return -EPROTO;
     }
     if (packet_info.kind == A22X_PACKET_EXCEPTION) {
      if (packet_info.message == Q0_CTL_MD_EX_REC_OK &&
          packet_info.reserved == Q0_EE_EREC && packet_size > 16)
       a22x_ee_report_from_pkt(packet + 16, packet_size - 16, "MD_EX_REC_OK");
      a22x_ee_report_capture("boot-ctl", -EIO, pending & ~0x17fU);
      return -EIO;
     }
     if (i == 4 && nv_general) {
      ret = nv_fs_step(packet, packet_size, rd, decoded.next_read);
      if (ret < 0) return ret;
      if (!ret) {
       expected_reads[4] = decoded.next_read;
       fs_count++;
       nv_boot_requests++;
       deadline = ktime_get_ns() + 30000000000ULL;
      }
      packet_size = 0; packet_queue = ~0U; memset(&packet_info, 0, sizeof(packet_info));
      break;
     }
     if (i == 4) return -ENODATA;
     if (nv_general && i == 1 && packet_info.kind != A22X_PACKET_HS2_CANDIDATE) {
      if (busy & ~2U) return -EBUSY;
      ret = nv_rpc(snapshot, n, rx, tx, packet, packet_size, decoded.next_read);
      if (ret < 0) return ret;
      if (ret) { tx_waits++; break; }
      expected_reads[1] = decoded.next_read;
      last_rpc_ns = ktime_get_ns() - observe_started;
      deadline = ktime_get_ns() + 30000000000ULL;
      if (rpc_count < A22X_RPC_BATCH_LIMIT - 1) rpc_count++;
      packet_size = 0; packet_queue = ~0U; memset(&packet_info, 0, sizeof(packet_info));
      break;
     }
     if (packet_info.kind != A22X_PACKET_HS2_CANDIDATE) return -EOPNOTSUPP;
     if (nv_general) {
      if (i || (busy & ~0x17fU)) return -EPROTO;
      nv_hs2 = 1;
      a22x_hs2_fs_rx = nv_rx; a22x_hs2_fs_tx = nv_tx;
      pr_info("a22x_nv: start done after %u file requests (missing %u, created %u, writes %u)\n",
       nv_boot_requests, nv_fs->missing, nv_fs->created, nv_fs->writes);
      return 0;
     }
     return -ENODATA;
    }
   }
   off += n;
  }
  usleep_range(100, 200);
 }
 return -ETIMEDOUT;
}

static int status_show(struct seq_file *m, void *unused)
{
 unsigned int i, rx_writes = 0, acks = 0;
 (void)unused;
 for (i = 0; i < A22X_RPC_BATCH_LIMIT; i++) { rx_writes += rpc_sent[i].rx_written; acks += rpc_sent[i].acked; }
 seq_printf(m, "stage=%s result=%d reboot_required=1\n", stage, result);
 seq_printf(m, "started=%u verified=%u acked=%u triggered=%u runtime_used=%zu\n",
  pub.started, pub.verified, pub.acked, pub.triggered, runtime_used);
 seq_printf(m, "rpc_count=%u tx_read=%u tx_write=%u\n", rpc_count, rpc_tx_read_end, rpc_tx_write_end);
 seq_printf(m, "packet_size=%u queue=%u kind=%u channel=%u message=0x%x reserved=0x%x sequence=%u assert=%u\n",
  packet_size, packet_queue, packet_info.kind, packet_info.channel, packet_info.message,
  packet_info.reserved, packet_info.sequence, packet_info.assert_sequence);
 seq_printf(m, "pending=0x%x busy=0x%x polls=%u elapsed_ns=%llu rx_pointer_writes=%u ring_ack_writes=%u busy_waits=%u tx_waits=%u observed_consumed=%u last_rpc_ns=%llu last_consumed_ns=%llu\n",
  pending, busy, poll_count, elapsed_ns, rx_writes, acks, busy_waits, tx_waits, observed_consumed, last_rpc_ns, last_consumed_ns);
 for (i = 0; i < 16; i++)
  seq_printf(m, "queue%u before_read=%u before_write=%u after_read=%u after_write=%u\n",
   i, read_before[i], write_before[i], read_after[i], write_after[i]);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(status);

static int debug_status_show(struct seq_file *m, void *unused)
{
 (void)unused;
 seq_printf(m, "ap_start=%#x size=0x4000 mdss_offset=0x800 mdss_size=0x3800 captured=0x%x final_equal=%u\n",
  a22x_mem.exc_ap, debug_captured, debug_equal);
 seq_printf(m, "before_ns=%llu after_a_ns=%llu after_b_ns=%llu read_only=1 sram_data1=0x%x\n",
  debug_capture_ns[0], debug_capture_ns[1], debug_capture_ns[2], debug_sram_data1);
 return 0;
}
DEFINE_SHOW_ATTRIBUTE(debug_status);

static bool service_continuity_enable = true;
static u32 svc_terminal_armed;
module_param(service_continuity_enable, bool, 0);
static bool svc_timing_enabled(void) { return service_continuity_enable; }
#include "post_hs2.inc"
#include "ready_fs.inc"
#include "ee_runtime.inc"
#include "clearq_runtime.inc"
#include "md_ex_runtime.inc"
#include "service_runtime.inc"

/* n103: not __init, it runs after the module's init, on the write "runtime" (stages.inc). */
static noinline __cold int reply_init(void)
{
 struct device_node *node;
 struct of_phandle_args spec;
 struct irq_domain *domain;
 struct irq_data *data;
 struct a22x_hs1 decoded;
 struct a22x_runtime_layout layout = {0};
 void __iomem *secure;
 struct dentry *entry;
 static const char * const names[9] = {
  "ap-runtime", "sram-reply", "hs1", "first-packet",
  "rpc-requests", "rpc-responses",
  "debug-before", "debug-after-a", "debug-after-b"
 };
 unsigned int i;
 int ret;

 if (!of_machine_is_compatible("samsung,a22x"))
  return -EPERM;

 ret = take_cycle_claim();
 if (ret) return ret;
 node = of_find_compatible_node(NULL, NULL, "mediatek,mddriver");
 if (!node) { drop_cycle_claim(); return -ENODEV; }
 stage = "guard-device";
 ret = guard_device(node);
 if (ret) goto node_out;
 stage = "dt-regs";
 ret = a22x_regs_read();
 if (ret) goto node_out;
 stage = "guard-irq-map";
 for (i = 0; i < 3; i++) {
  ret = of_irq_parse_one(node, i, &spec);
  if (ret) goto node_out;
  domain = irq_find_host(spec.np);
  ret = spec.args_count != 3 || spec.args[0] || spec.args[1] != spi[i] ||
        spec.args[2] != types[i] || !of_device_is_compatible(spec.np, "arm,gic-v3");
  of_node_put(spec.np);
  if (ret || !domain) { ret = -EINVAL; goto node_out; }
  irqs[i] = irq_find_mapping(domain, spec.args[1] + 32);
  data = irq_get_irq_data(irqs[i]);
  if (!data || data->hwirq != spec.args[1] + 32 || data->parent_data ||
      !irq_has_action(irqs[i]) || irqd_get_trigger_type(data) != types[i]) {
   ret = -EINVAL; goto node_out;
  }
 }
 stage = "guard-irq-state";
 ret = fault_check(NULL);
 if (ret) goto node_out;
 stage = "lk-tags";
 lk_init();
 if (!a22x_mem.valid) { ret = -ENODATA; goto node_out; }
 layout.nc = (struct a22x_ccci_nc_mpu){
  a22x_mem.nc_md_base, a22x_mem.nc_total, a22x_mem.nc_usable,
  a22x_mem.nc_secure_ap, a22x_mem.nc_secure_size,
 };
 layout.ap_runtime_md_address = a22x_mem.runtime_md;
 layout.cached_md_address = a22x_mem.cached_md;
 layout.cached_size = a22x_mem.cached_size;
 stage = "guard-secure";
 secure = ioremap(A22X_SECURE_PAIR, 8);
 if (!secure) { ret = -ENOMEM; goto node_out; }
 ret = readl(secure) != a22x_mem.nc_secure_md || readl(secure + 4) != a22x_mem.nc_secure_size ? -EPROTO : 0;
 iounmap(secure);
 if (ret) goto node_out;
 stage = "gpio-map";
 ret = guard_gpio_mapping(); if (ret) goto node_out;
 stage = "eint-metadata";
 ret = guard_eint_metadata(); if (ret) goto node_out;
 ccif_map = ioremap(A22X_REG(CCIF), 0x300);
 runtime_map = ioremap_wc(a22x_mem.runtime_ap, 0x1000);
 rings_map = ioremap_wc(a22x_mem.rings_ap, a22x_mem.rings_map_size);
 snapshot = vzalloc(A22X_RING_MAX_SIZE);
 if (!ccif_map || !runtime_map || !rings_map || !snapshot) { ret = -ENOMEM; goto cleanup; }
 stage = "debug-trailer";
 ret = guard_debug_trailer();
 if (ret) goto cleanup;
 debug_map = ioremap_wc(a22x_mem.exc_ap, 0x4000);
 if (!debug_map) { ret = -ENOMEM; goto cleanup; }
 stage = "profile";
 hw_from(NULL, A22X_CCIF, 0x100, hs1, sizeof(hs1));
 ret = a22x_ccci_parse_hs1(hs1, sizeof(hs1), &decoded);
 if (!ret) ret = a22x_diag_profile(&decoded, caps);
 if (!ret) ret = guard_consys_reserved_memory();
 if (!ret) ret = a22x_diag_consys_profile(&decoded, caps);
 if (!ret) ret = a22x_diag_ccb_profile(&decoded, caps);
 if (!ret) ret = a22x_diag_ccism_profile(&decoded, caps);
 if (!ret) ret = a22x_diag_t01b_profile(&decoded, caps);
 if (!ret) ret = a22x_runtime_build(&decoded, caps, ap, sizeof(ap), &runtime_used);
 if (!ret) ret = a22x_runtime_reply(&layout, reply, sizeof(reply));
 if (!ret) { stage = "initial-rings"; ret = snapshot_counters(read_before, write_before); }
 for (i = 0; !ret && i < 16; i++)
  if (read_before[i] || write_before[i]) ret = -EBUSY;
 if (ret) goto cleanup;
 root = debugfs_create_dir("a22x_ccci_runtime_probe", NULL);
 if (IS_ERR_OR_NULL(root)) { ret = -ENOMEM; goto cleanup; }
 if (service_continuity_enable) { ret = c26_prepare_endpoint(); if (ret) goto cleanup; }
 entry = debugfs_create_file("post-hs2-action", 0600, root, NULL, &post_fops);
 if (IS_ERR_OR_NULL(entry)) { ret = -ENOMEM; goto cleanup; }
 entry = debugfs_create_blob("post-hs2-packets", 0400, root, &post_blob);
 if (IS_ERR_OR_NULL(entry)) { ret = -ENOMEM; goto cleanup; }
 entry = debugfs_create_file("ready-action", 0600, root, NULL, &ready_fops);
 if (IS_ERR_OR_NULL(entry)) { ret = -ENOMEM; goto cleanup; }
 ret = ee_prepare(node); if (ret) goto cleanup;
 ret = cq_prepare(); if (ret) goto cleanup;
 ret = mc_prepare(); if (ret) goto cleanup;
 entry = debugfs_create_blob("ready-next", 0400, root, &ready_next_blob);
 if (IS_ERR_OR_NULL(entry)) { ret = -ENOMEM; goto cleanup; }
 entry = debugfs_create_file("status", 0400, root, NULL, &status_fops);
 if (IS_ERR_OR_NULL(entry)) { ret = -ENOMEM; goto cleanup; }
 entry = debugfs_create_file("debug-status", 0400, root, NULL, &debug_status_fops);
 if (IS_ERR_OR_NULL(entry)) { ret = -ENOMEM; goto cleanup; }
 blobs[0] = (struct debugfs_blob_wrapper){ap, sizeof(ap)};
 blobs[1] = (struct debugfs_blob_wrapper){reply, sizeof(reply)};
 blobs[2] = (struct debugfs_blob_wrapper){hs1, sizeof(hs1)};
 blobs[3] = (struct debugfs_blob_wrapper){packet, sizeof(packet)};
 blobs[4] = (struct debugfs_blob_wrapper){rpc_request, sizeof(rpc_request)};
 blobs[5] = (struct debugfs_blob_wrapper){rpc_response, sizeof(rpc_response)};
 for (i = 0; i < 3; i++)
  blobs[6 + i] = (struct debugfs_blob_wrapper){debug_data[i], sizeof(debug_data[i])};
 for (i = 0; i < ARRAY_SIZE(names); i++) {
  entry = debugfs_create_blob(names[i], 0400, root, &blobs[i]);
  if (IS_ERR_OR_NULL(entry)) { ret = -ENOMEM; goto cleanup; }
 }
 ret = nv_load(root); if (ret) goto cleanup;
 lk_debugfs(root);
 ee_report_debugfs(root);
 ret = svc_preload(); if (ret) goto cleanup;
 capture_debug(0);
 started_ns = ktime_get_ns();
 stage = "ccb-initialize";
 ret = a22x_ccb_diag_begin(&ccb_diag, node, root, &io, guard_device,
                          cycle_managed && cycle_owned, hs1, sizeof(hs1),
                          ap, sizeof(ap), runtime_used);
 if (!ret) {
  stage = "publish";
  ccb_publish_called = true;
  ret = a22x_publish_runtime(&io, ap, reply, &scratch, &pub);
 }
 if (!ret) {
  stage = "observe";
  ccb_observer_called = true;
  ret = observe_first_packet();
 }
 a22x_ccb_diag_stopped(&ccb_diag, &io, cycle_managed && cycle_owned,
                       ccb_publish_called, ccb_observer_called, ret,
                       pending, busy, &pub);
 result = ret;
 if (snapshot_counters(read_after, write_after) && !result) result = -EPROTO;
 for (i = 0; i < 16; i++)
  if (read_after[i] != expected_reads[i] && !result) result = -EPROTO;
 elapsed_ns = ktime_get_ns() - started_ns;
 rpc_tx_read_end = readl(rings_map + A22X_RING_OFF(A22X_RPC_RING_NO) + 20);
 rpc_tx_write_end = readl(rings_map + A22X_RING_OFF(A22X_RPC_RING_NO) + 24);
 if (!result && !nv_hs2) result = -EPROTO;
 /* No limit on the whole start: only silence of the modem longer than 30 s
  * (observe_first_packet) ends it. */
 pending = readl(ccif_map + 0x10); busy = readl(ccif_map + 4);
 if (!result && ((pending & ~0x17fU) || (busy && !nv_hs2))) result = -EPROTO;
 if (!result) result = fault_check(NULL);
 if (!result) stage = "hs2";
 capture_debug(1);
 capture_debug(2);
 debug_sram_data1 = readl(ccif_map + 0x104);
 if (!result && !svc_start_thread()) result = -ENOMEM;
 pr_info("a22x_ccci_runtime_probe: stage=%s result=%d packet=%u; MUST reboot\n", stage, result, packet_size);
 ret = 0;
 goto node_out;
cleanup:
 if (ret && !IS_ERR_OR_NULL(root)) c26_end();
 if (!IS_ERR_OR_NULL(root)) debugfs_remove_recursive(root);
 root = NULL;
 nv_free();
 mc_release();
 cq_release();
 ee_release();
 nrn_peer_release_maps();
 spn_peer_release_maps();
 dhl_peer_release_maps();
 busmon_release_maps();
 pcmon_release_maps();
 a22x_ccb_diag_release(&ccb_diag);
 if (debug_map) { iounmap(debug_map); debug_map = NULL; }
 if (ccif_map) { iounmap(ccif_map); ccif_map = NULL; }
 if (runtime_map) { iounmap(runtime_map); runtime_map = NULL; }
 if (rings_map) { iounmap(rings_map); rings_map = NULL; }
 ccism0_release();
 vfree(snapshot);
 snapshot = NULL;
node_out:
 if (c26.ready && !svc_threaded) c26_end();
 of_node_put(node);
 if (ret) { lk_free(); drop_cycle_claim(); }
 if (ret) pr_err("a22x_ccci_runtime_probe: preflight=%d stage=%s\n", ret, stage);
 return ret;
}

/* n103: no module_exit. The owner part holds clocks, shared memory and the
 * modem interrupts until reboot, as a22x_ccci_memory_prep and
 * a22x_ccci_first_hs1 did; the module is not unloadable. */
#include "stages.inc"
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("A22x modem: platform driver of mediatek,mddriver; CCCI runtime (generic NV, board RPC, Q0, SIPC/DPMAIF)");
