/* SPDX-License-Identifier: GPL-2.0-only */
/* SP16 -> normal DHL, one event. The independently owned CCB control mapping
 * lives until cycle release. A NEW provider reference/check protects the late
 * read-only snapshots; neither released adapter capability is used. */
#define SQ_BYTES 4096U
#define SQ_LATE_NS 100000000ULL
static unsigned char sq_wire[SQ_BYTES];
static struct debugfs_blob_wrapper sq_blob = { .data=sq_wire, .size=SQ_BYTES };
static struct {
 bool prepare_attempted, prepared, attempted, complete, stopped, sp_passed, nr_started, bound;
 int error, late_error, publication_error;
 u32 phase, publication_status, publication_bytes, late_attempted, late_valid;
 u32 late_copies, late_stable, late_generation, late_ref_acquired, late_ref_released;
 u64 start, end, event_start, publication_start, publication_end, late_start, late_end;
 u64 late_first_end, late_second_start;
 unsigned char before[64], after[64], page[68], late[2][1280];
} sq;

static void sq_encode(void)
{
 memset(sq_wire,0,sizeof(sq_wire));memcpy(sq_wire,"A22XSQ01",8);
#define S32(o,v) nrn_put32(sq_wire+(o),(u32)(v))
#define S64(o,v) nrn_put64(sq_wire+(o),(u64)(v))
 S32(8,1);S32(12,SQ_BYTES);S32(16,seq_peer_enable);S32(20,sq.prepared);
 S32(24,sq.attempted);S32(32,sq.phase);S32(36,sq.error);
 S32(40,sq.sp_passed);S32(44,sq.nr_started);S32(48,sq.late_attempted);
 S32(52,sq.late_valid);S32(56,sq.late_error);S32(60,sq.bound);
 S64(64,sq.event_start);S64(72,get_unaligned_le64(terminal_fault_wire+40));
 S64(80,get_unaligned_le64(terminal_fault_wire+64));
 S64(88,spn.start);S64(96,spn.end);S64(104,nrn.start);S64(112,nrn.end);
 S64(120,sq.start);S64(128,sq.end);
 S32(136,ready_error);S32(140,ready_count);S32(144,ready_pending);S32(148,ready_stop);
 S32(152,spn.cap_released);S32(156,sq.late_generation);
 S32(160,sq.publication_status);S32(164,sq.publication_error);
 S64(168,sq.publication_start);S64(176,sq.publication_end);S32(184,sq.publication_bytes);
 S32(188,sq.late_copies);S64(192,sq.late_start);S64(200,sq.late_end);
 S64(208,sq.late_first_end);S64(216,sq.late_second_start);
 S32(224,sq.late_stable);S32(228,sq.late_ref_acquired);S32(232,sq.late_ref_released);
 S32(236,sq.stopped);S32(240,nrn.cap_released);S32(244,nrn_cap.abi);
 memcpy(sq_wire+256,sq.before,64);memcpy(sq_wire+320,sq.after,64);
 memcpy(sq_wire+384,sq.page,68);
 memcpy(sq_wire+512,sq.late[0],1280);memcpy(sq_wire+1792,sq.late[1],1280);
 smp_wmb();S32(28,sq.complete);
#undef S32
#undef S64
}

/* A validated reply alone is insufficient: cleanup, four cursor steps and
 * release of all adapter references must precede normal-DHL admission. */
static bool seq_sp_passed(void)
{
 const struct sp16_receipt *r=&spn_core.receipt;
 return seq_peer_enable && spn.complete && spn.cap_acquired && spn.cap_released &&
  !spn_access && !spn_node && !spn_secure && spn_cap.generation==1 &&
  spn_cap.abi==A22X_CCB_SP16_ABI && !spn.error && !spn.cleanup_error &&
  !spn.environment_error && !spn.abort_error && r->reply_validated &&
  r->reply_collected && r->cleanup_done && r->dl_tail_restored && r->ul_tail_restored &&
  r->observed_ul_read_steps==1 && r->observed_ul_free_steps==1 &&
  r->observed_dl_alloc_steps==1 && r->observed_dl_write_steps==1;
}

static int sq_publication_control(const unsigned char *p,u32 *read_step,u32 *free_step)
{
 u32 start=nrn_core.ul_start,next=(start+1)%32;
 if(get_unaligned_le32(p)!=0xddbbccaa || get_unaligned_le32(p+20)!=512 ||
    get_unaligned_le32(p+24)!=36864 || get_unaligned_le32(p+28)!=0x1100ffee ||
    get_unaligned_le32(p+32)!=0xddbbccaa || get_unaligned_le32(p+52)!=1024 ||
    get_unaligned_le32(p+56)!=32768 || get_unaligned_le32(p+60)!=0x1100ffee ||
    get_unaligned_le32(p+36)!=next || get_unaligned_le32(p+48)!=next ||
    get_unaligned_le32(p+40)>=32 || get_unaligned_le32(p+44)>=32)return -EPROTO;
 *free_step=(get_unaligned_le32(p+40)+32-start)%32;
 *read_step=(get_unaligned_le32(p+44)+32-start)%32;
 return *read_step>1 || *free_step>*read_step ? -EPROTO : 0;
}

static int seq_publication_readback(void)
{
 unsigned char expected[60];u32 br=0,bf=0,ar=0,af=0;int ret;
 if(!seq_peer_enable)return 0;
 if(sq.publication_status || sq.publication_start)return -EALREADY;
 sq.publication_start=ktime_get_ns();
 if(!seq_nr_allowed || !seq_sp_passed() || !nrn_core.receipt.published ||
    nrn_core.receipt.ul_page>=32){ret=-EPROTO;goto error;}
 ret=nrn_guard(NULL,NR_OP_SEND);if(ret)goto error;
 rmb();memcpy_fromio(sq.before,ccb_diag.map+128,64);rmb();
 ret=nrn_access(nrn_cap.generation,ACCB_COPY_FROM,ACCB_NR_UL,
                nrn_core.receipt.ul_page*1024,sq.page,68);
 if(ret)goto error;
 sq.publication_bytes=68;
 rmb();memcpy_fromio(sq.after,ccb_diag.map+128,64);rmb();
 ret=nrn_guard(NULL,NR_OP_SEND);if(ret)goto error;
 ret=sq_publication_control(sq.before,&br,&bf);if(ret)goto error;
 ret=sq_publication_control(sq.after,&ar,&af);if(ret)goto error;
 if(ar<br || af<bf){ret=-EPROTO;goto error;}
 /* MD may consume before notification or during copy. Such a page is no
  * longer proven owned; preserve bytes but do not call a mismatch corruption. */
 if(br || bf || ar || af){sq.publication_status=2;ret=0;goto done;}
 nr_request(expected,nrn_core.token,nrn_core.nonce);
 if(get_unaligned_le32(sq.page)!=0x22222222 || get_unaligned_le32(sq.page+4)!=60 ||
    memcmp(sq.page+8,expected,60)){
  sq.publication_status=3;ret=-EILSEQ;sq.publication_error=ret;goto done;
 }
 sq.publication_status=1;ret=0;goto done;
error:
 sq.publication_status=4;sq.publication_error=ret;
done:
 sq.publication_end=ktime_get_ns();sq_encode();
 return ret?nrn_error(ret,ret==-ESTALE):0;
}

static int sq_late_guard(int (*access)(u32,u32,u32,u32,void*,size_t),
                         const struct a22x_ccb_cap *cap,struct device_node *node)
{
 int ret;u64 now=ktime_get_ns();
 if(now<sq.late_start || now-sq.late_start>=SQ_LATE_NS)return -ETIMEDOUT;
 if(!ready_finished || !cycle_managed || !cycle_owned || !cycle_claim_fn || !cycle_release_fn ||
    !ccb_diag.map || !ccb_diag.owned || !ccb_diag.resource_owned || !ccb_diag.finalized ||
    ccb_diag.begin_error || ccb_diag.tx.error || ccb_diag.node || ccb_diag.io || ccb_diag.guard_device ||
    !ccif_map || !debug_map || !runtime_map || !access || !node ||
    !spn.cap_released || !nrn.cap_released || spn_access || nrn_access ||
    cap->abi!=A22X_CCB_NR_ABI || cap->generation!=1 ||
    cap->bank_base!=a22x_mem.ccb_data_ap || cap->bank_size!=a22x_mem.ccb_data_size)return -EPROTO;
 ret=access(cap->generation,ACCB_NR_CHECK,0,0,NULL,0);if(ret)return ret;
 ret=guard_device(node);if(ret)return ret;
 if(readl(ccif_map+0x2f8)!=FC_MD_BASE || readl(ccif_map+0x2fc)!=FC_MDSS_SIZE)return -EPROTO;
 now=ktime_get_ns();
 return now<sq.late_start || now-sq.late_start>=SQ_LATE_NS ? -ETIMEDOUT : 0;
}

static void sq_late_capture(void)
{
 struct a22x_ccb_cap cap={0};struct device_node *node=NULL;
 int (*access)(u32,u32,u32,u32,void*,size_t)=NULL;int ret=-EPROTO;
 if(sq.late_attempted || !sq.nr_started || !nrn_core.receipt.published)return;
 lockdep_assert_held(&post_lock);sq.late_attempted=1;sq.late_start=ktime_get_ns();
 if(!ready_finished || !cycle_owned || !nrn.complete || !nrn.cap_released || nrn_access)goto out;
 node=of_find_compatible_node(NULL,NULL,"mediatek,mddriver");
 if(!node){ret=-ENODEV;goto out;}
 ret=guard_device(node);if(ret)goto out;
 access=a22x_owner_get(a22x_ccci_cycle_ccb_access);
 if(!access){ret=-EOPNOTSUPP;goto out;}
 sq.late_ref_acquired=1;
 ret=access(0,ACCB_NR_QUERY,0,0,&cap,sizeof(cap));if(ret)goto out;
 sq.late_generation=cap.generation;
 ret=sq_late_guard(access,&cap,node);if(ret)goto out;
 rmb();memcpy_fromio(sq.late[0],ccb_diag.map,1280);rmb();
 sq.late_copies=1;sq.late_first_end=ktime_get_ns();
 ret=sq_late_guard(access,&cap,node);if(ret)goto out;
 sq.late_second_start=ktime_get_ns();
 rmb();memcpy_fromio(sq.late[1],ccb_diag.map,1280);rmb();sq.late_copies=3;
 ret=sq_late_guard(access,&cap,node);if(ret)goto out;
 sq.late_stable=!memcmp(sq.late[0],sq.late[1],1280);sq.late_valid=1;
out:
 if(access){a22x_owner_put(a22x_ccci_cycle_ccb_access);sq.late_ref_released=1;}
 of_node_put(node);sq.late_error=ret;sq.late_end=ktime_get_ns();
}

static int seq_peer_prepare(void)
{
 struct dentry *entry;int ret;
 if(!seq_peer_enable){ret=nrn_peer_prepare();return ret?ret:spn_peer_prepare();}
 lockdep_assert_held(&post_lock);
 if(sq.prepare_attempted)return -EALREADY;
 sq.prepare_attempted=true;sq.phase=1;
 entry=debugfs_create_blob("ready-sp16-dhl-sequence",0400,root,&sq_blob);
 if(IS_ERR_OR_NULL(entry)){ret=entry?PTR_ERR(entry):-ENOMEM;goto fail;}
 if(spn_peer_enable || nrn_peer_enable || dhl_peer_enable || pcmon_capture_enable){ret=-EPROTO;goto fail;}
 spn_peer_enable=true;nrn_peer_enable=true;
 ret=spn_peer_prepare();if(ret)goto fail;
 sq.prepared=true;sq_encode();return 0;
fail:
 sq.error=ret;sq.stopped=true;sq_encode();return ret;
}

static int seq_peer_begin(u64 event_start)
{
 int ret;
 if(!seq_peer_enable){ret=spn_peer_begin(event_start);return ret?ret:nrn_peer_begin(event_start);}
 if(sq.attempted)return spn_ready_error()?:nrn_ready_error();
 if(!sq.prepared || sq.stopped)return sq.error?:-EPROTO;
 sq.attempted=true;sq.phase=2;sq.start=ktime_get_ns();sq.event_start=event_start;
 ret=spn_peer_begin(event_start);sq_encode();return ret;
}

static int seq_peer_tick(void)
{
 int ret;
 if(!seq_peer_enable){ret=spn_peer_tick();return ret?ret:nrn_peer_tick();}
 if(!sq.attempted || sq.complete || sq.stopped || (sq.nr_started && nrn.complete))return spn_ready_error()?:nrn_ready_error();
 if(!sq.nr_started){
  ret=spn_peer_tick();if(ret)return ret;
  if(!spn.complete)return 0;
  sq.sp_passed=seq_sp_passed();
  if(!sq.sp_passed){sq.stopped=true;sq.error=spn.error?:-EPROTO;sq_encode();return 0;}
  seq_nr_allowed=true;sq.phase=3;
  ret=nrn_peer_prepare();
  if(ret){sq.stopped=true;sq.error=ret;sq_encode();return ret;}
  sq.nr_started=true;
  ret=nrn_peer_begin(sq.event_start);sq_encode();return ret;
 }
 ret=nrn_peer_tick();if(nrn.complete)sq.phase=4;sq_encode();return ret;
}

static void seq_peer_finish(void)
{
 if(seq_peer_enable && sq.complete)return;
 spn_peer_finish();nrn_peer_finish();
 if(!seq_peer_enable || !sq.attempted)return;
 lockdep_assert_held(&post_lock);
 if(!ready_finished){sq.error=-EPROTO;sq_encode();return;}
 sq_late_capture();
 sq.bound=spn_ready_bound && (!nrn.attempted || nrn_ready_bound) &&
  get_unaligned_le64(terminal_fault_wire+32)==sq.event_start &&
  get_unaligned_le64(terminal_fault_wire+64)>=sq.event_start;
 if(!sq.bound && !sq.error)sq.error=-ESTALE;
 sq.phase=5;sq.end=ktime_get_ns();sq.complete=true;sq_encode();
}
