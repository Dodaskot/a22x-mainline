/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_DHL_PEER_FORMAT_H
#define A22X_DHL_PEER_FORMAT_H

/* A22XDP01, version1: all integers little endian; signed errors encoded as
 * 32-bit two's complement. Reserved bytes are zero. No target payload, raw
 * control image or kernel pointer is exported. Nonce/token are AP-generated.
 * COMPLETE means this diagnostic attempt ended, not a successful exchange.
 * INSTANCE and EVENT_START bind the module instance and admitted event; they
 * are not an observed MD boot generation. Host binds its boot UUID separately.
 */
#define DP_BYTES 1536U
#define DP_VERSION 1U
#define DP_MAGIC "A22XDP01"
#define DP_VERSION_OFF 8U
#define DP_SIZE 12U
#define DP_ENABLED 16U
#define DP_PREPARED 20U
#define DP_ATTEMPTED 24U
#define DP_ADMITTED 28U
#define DP_COMPLETE 32U
#define DP_PHASE 36U
#define DP_ERROR 40U
#define DP_PREPARE_ERROR 44U
#define DP_CLEANUP_ERROR 48U
#define DP_ENVIRONMENT_ERROR 52U
#define DP_PREPARE_START 56U /* u64 */
#define DP_START 64U /* u64 */
#define DP_END 72U /* u64 */
#define DP_DEADLINE 80U /* u64 */
#define DP_CLEANUP_START 88U /* u64 */
#define DP_CLEANUP_DEADLINE 96U /* u64 */
#define DP_EVENT_START 104U /* u64, passive header32 */
#define DP_EVENT_LAST_SUCCESS 112U /* u64, passive header40 */
#define DP_EVENT_FAULT_END 120U /* u64, passive header64 */
#define DP_INSTANCE 128U /* u64, module preparation monotonic timestamp */
#define DP_READY_ERROR 136U
#define DP_READY_STOP 140U
#define DP_READY_COUNT 144U
#define DP_READY_PENDING 148U
#define DP_READY_RX 152U
#define DP_READY_TX 156U
#define DP_FS_COUNT 160U
#define DP_FS_PHASE 164U
#define DP_POST_ACK 168U
#define DP_RANDOM_ATTEMPTED 172U
#define DP_TOKEN 176U
#define DP_NONCE 180U /* 16 bytes */
#define DP_CORE_STATE 196U
#define DP_CORE 200U /* 31 u32 words, names/order below */
enum dp_core_word {
 DP_C_ATTACH, DP_C_SEND, DP_C_POLLS, DP_C_DETACH,
 DP_C_EFFECTS_ATTEMPTED, DP_C_EFFECTS_COMPLETED, DP_C_IO_CALLS,
 DP_C_GUARDS, DP_C_BARRIERS, DP_C_ERROR, DP_C_IO_ERROR, DP_C_GUARD_ERROR,
 DP_C_NOTIFY_ERROR, DP_C_CLEANUP_ERROR, DP_C_FAILED_CALLBACK,
 DP_C_PUBLISHED, DP_C_REPLY_VALIDATED, DP_C_REPLY_COLLECTED,
 DP_C_CLEANUP_DONE, DP_C_PROTOCOL_QUIESCENT, DP_C_DL_TAIL_RESTORED,
 DP_C_UL_TAIL_RESTORED, DP_C_UL_PAGE, DP_C_DL_PAGE,
 DP_C_UL_READ_STEPS, DP_C_UL_FREE_STEPS, DP_C_DL_ALLOC_STEPS,
 DP_C_DL_WRITE_STEPS, DP_C_ATTACH_RETURN, DP_C_SEND_RETURN,
 DP_C_DETACH_RETURN, DP_CORE_WORDS
};
#define DP_NOTIFY 352U
#define DP_N_INTENT 0U /* bit0 BUSY write, bit1 TCHNUM write */
#define DP_N_COMPLETED 4U /* write callback completed; not delivery proof */
#define DP_N_ERROR 8U
#define DP_N_ATTEMPTED 12U
#define DP_N_BEGIN 16U /* u64 */
#define DP_N_END 24U /* u64 */
#define DP_N_BUSY_BEFORE 32U
#define DP_N_PENDING_BEFORE 36U
#define DP_N_BUSY_MIDDLE 40U
#define DP_N_PENDING_MIDDLE 44U
#define DP_N_BUSY_AFTER 48U
#define DP_N_PENDING_AFTER 52U
#define DP_N_VALID 56U /* bit0 before, bit1 middle, bit2 after */
#define DP_N_BUSY_WRITE_TIME 64U /* u64 */
#define DP_N_TRIGGER_WRITE_TIME 72U /* u64 */
#define DP_N_CHANNEL 80U
#define DP_N_MASK 84U
#define DP_POLLS 448U
#define DP_POLL_STRIDE 24U
#define DP_P_ATTEMPTED 0U
#define DP_P_RETURN 4U
#define DP_P_BEGIN 8U /* u64 */
#define DP_P_END 16U /* u64 */
#define DP_GUARD_CALLS 640U
#define DP_FIRST_GUARD_ERROR 644U
#define DP_FIRST_GUARD_TIME 648U /* u64 */
#define DP_LAST_GUARD_TIME 656U /* u64 */
#define DP_INITIAL_IRQ 664U
#define DP_LAST_IRQ 668U
#define DP_LAST_PENDING 672U
#define DP_LAST_BUSY 676U
#define DP_BOUNDARY_ATTEMPTS 680U
#define DP_BOUNDARY_COMPLETED 684U
#define DP_CAPABILITY_ACQUIRED 688U
#define DP_RESOURCE_MODE 692U /* 1 = owner-provided bounded capability */
#define DP_CONTROL_PHYS 696U /* u64, public source-bound identity only */
#define DP_DL_PHYS 704U /* u64 */
#define DP_UL_PHYS 712U /* u64 */
#define DP_CONTROL_BYTES 720U
#define DP_DL_BYTES 724U
#define DP_UL_BYTES 728U
#define DP_OPERATION_BUDGET_NS 736U /* u64 */
#define DP_CLEANUP_BUDGET_NS 744U /* u64 */
#define DP_CAPABILITY_RELEASED 752U
#define DP_CAPABILITY_RELEASE_ERROR 756U
#define DP_CONTROL_RESOURCE_OWNED 760U
#define DP_SAFE_MAPPING_CONTRACT 764U
#define DP_PROVIDER_GENERATION 768U /* AP owner generation, not MD boot count */
#define DP_PROVIDER_ABI 772U
#define DP_PROVIDER_BANK_BASE 776U
#define DP_PROVIDER_BANK_SIZE 780U
enum dp_phase {
 DP_IDLE, DP_PREPARING, DP_PREPARED_PHASE, DP_ADMISSION, DP_RUNNING,
 DP_CLEANUP, DP_FINISHED
};

static inline void dp_put32(unsigned char *p, unsigned int v)
{
 unsigned int i;
 for (i = 0; i < 4; ++i) p[i] = (unsigned char)(v >> (8 * i));
}
static inline void dp_put64(unsigned char *p, unsigned long long v)
{
 unsigned int i;
 for (i = 0; i < 8; ++i) p[i] = (unsigned char)(v >> (8 * i));
}
#endif
