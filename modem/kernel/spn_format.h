/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_SPN_FORMAT_H
#define A22X_SPN_FORMAT_H

/* A22XSP01, version1: all integers little endian; signed errors encoded as
 * 32-bit two's complement. Reserved bytes are zero. Fixed page header8B
 * and SP reply16B are exported; no kernel pointer. Token/sequence are AP-generated.
 * COMPLETE means this diagnostic attempt ended, not a successful exchange.
 * INSTANCE and EVENT_START bind the module instance and admitted event; they
 * are not an observed MD boot generation. Host binds its boot UUID separately.
 */
#define SPN_BYTES 1536U
#define SPN_VERSION 1U
#define SPN_MAGIC "A22XSP01"
#define SPN_VERSION_OFF 8U
#define SPN_SIZE 12U
#define SPN_ENABLED 16U
#define SPN_PREPARED 20U
#define SPN_ATTEMPTED 24U
#define SPN_ADMITTED 28U
#define SPN_COMPLETE 32U
#define SPN_PHASE 36U
#define SPN_ERROR 40U
#define SPN_PREPARE_ERROR 44U
#define SPN_CLEANUP_ERROR 48U
#define SPN_ENVIRONMENT_ERROR 52U
#define SPN_PREPARE_START 56U /* u64 */
#define SPN_START 64U /* u64 */
#define SPN_END 72U /* u64 */
#define SPN_DEADLINE 80U /* u64 */
#define SPN_CLEANUP_START 88U /* u64 */
#define SPN_CLEANUP_DEADLINE 96U /* u64 */
#define SPN_EVENT_START 104U /* u64, passive header32 */
#define SPN_EVENT_LAST_SUCCESS 112U /* u64, passive header40 */
#define SPN_EVENT_FAULT_END 120U /* u64, passive header64 */
#define SPN_INSTANCE 128U /* u64, module preparation monotonic timestamp */
#define SPN_READY_ERROR 136U
#define SPN_READY_STOP 140U
#define SPN_READY_COUNT 144U
#define SPN_READY_PENDING 148U
#define SPN_READY_RX 152U
#define SPN_READY_TX 156U
#define SPN_FS_COUNT 160U
#define SPN_FS_PHASE 164U
#define SPN_POST_ACK 168U
#define SPN_RANDOM_ATTEMPTED 172U
#define SPN_TOKEN 176U
#define SPN_SEQUENCE 180U /* u32 encoding of sequence8; next12B reserved */
#define SPN_CORE_STATE 196U
#define SPN_CORE 200U /* 31 u32 words, names/order below */
enum spn_core_word {
 SPN_C_ATTACH, SPN_C_SEND, SPN_C_POLLS, SPN_C_DETACH,
 SPN_C_EFFECTS_ATTEMPTED, SPN_C_EFFECTS_COMPLETED, SPN_C_IO_CALLS,
 SPN_C_GUARDS, SPN_C_BARRIERS, SPN_C_ERROR, SPN_C_IO_ERROR, SPN_C_GUARD_ERROR,
 SPN_C_NOTIFY_ERROR, SPN_C_CLEANUP_ERROR, SPN_C_FAILED_CALLBACK,
 SPN_C_PUBLISHED, SPN_C_REPLY_VALIDATED, SPN_C_REPLY_COLLECTED,
 SPN_C_CLEANUP_DONE, SPN_C_PROTOCOL_QUIESCENT, SPN_C_DL_TAIL_RESTORED,
 SPN_C_UL_TAIL_RESTORED, SPN_C_UL_PAGE, SPN_C_DL_PAGE,
 SPN_C_UL_READ_STEPS, SPN_C_UL_FREE_STEPS, SPN_C_DL_ALLOC_STEPS,
 SPN_C_DL_WRITE_STEPS, SPN_C_ATTACH_RETURN, SPN_C_SEND_RETURN,
 SPN_C_DETACH_RETURN, SPN_CORE_WORDS
};
#define SPN_NOTIFY 352U
#define SPN_N_INTENT 0U /* bit0 BUSY write, bit1 TCHNUM write */
#define SPN_N_COMPLETED 4U /* write callback completed; not delivery proof */
#define SPN_N_ERROR 8U
#define SPN_N_ATTEMPTED 12U
#define SPN_N_BEGIN 16U /* u64 */
#define SPN_N_END 24U /* u64 */
#define SPN_N_BUSY_BEFORE 32U
#define SPN_N_PENDING_BEFORE 36U
#define SPN_N_BUSY_MIDDLE 40U
#define SPN_N_PENDING_MIDDLE 44U
#define SPN_N_BUSY_AFTER 48U
#define SPN_N_PENDING_AFTER 52U
#define SPN_N_VALID 56U /* bit0 before, bit1 middle, bit2 after */
#define SPN_N_BUSY_WRITE_TIME 64U /* u64 */
#define SPN_N_TRIGGER_WRITE_TIME 72U /* u64 */
#define SPN_N_CHANNEL 80U
#define SPN_N_MASK 84U
#define SPN_POLLS 448U
#define SPN_POLL_STRIDE 24U
#define SPN_P_ATTEMPTED 0U
#define SPN_P_RETURN 4U
#define SPN_P_BEGIN 8U /* u64 */
#define SPN_P_END 16U /* u64 */
#define SPN_GUARD_CALLS 640U
#define SPN_FIRST_GUARD_ERROR 644U
#define SPN_FIRST_GUARD_TIME 648U /* u64 */
#define SPN_LAST_GUARD_TIME 656U /* u64 */
#define SPN_INITIAL_IRQ 664U
#define SPN_LAST_IRQ 668U
#define SPN_LAST_PENDING 672U
#define SPN_LAST_BUSY 676U
#define SPN_BOUNDARY_ATTEMPTS 680U
#define SPN_BOUNDARY_COMPLETED 684U
#define SPN_CAPABILITY_ACQUIRED 688U
#define SPN_RESOURCE_MODE 692U /* 1 = owner-provided bounded capability */
#define SPN_CONTROL_PHYS 696U /* u64, public source-bound identity only */
#define SPN_DL_PHYS 704U /* u64 */
#define SPN_UL_PHYS 712U /* u64 */
#define SPN_CONTROL_BYTES 720U
#define SPN_DL_BYTES 724U
#define SPN_UL_BYTES 728U
#define SPN_OPERATION_BUDGET_NS 736U /* u64 */
#define SPN_CLEANUP_BUDGET_NS 744U /* u64 */
#define SPN_CAPABILITY_RELEASED 752U
#define SPN_CAPABILITY_RELEASE_ERROR 756U
#define SPN_CONTROL_RESOURCE_OWNED 760U
#define SPN_SAFE_MAPPING_CONTRACT 764U
#define SPN_PROVIDER_GENERATION 768U /* AP owner generation, not MD boot count */
#define SPN_PROVIDER_ABI 772U
#define SPN_PROVIDER_BANK_BASE 776U
#define SPN_PROVIDER_BANK_SIZE 780U
#define SPN_CP24 784U
#define SPN_REPLY_HEADER 788U /* 8 bytes */
#define SPN_REPLY 796U /* 16 bytes */
#define SPN_READY_BOUND 812U /* final READY fields and event attached */
#define SPN_GUARD_TOTAL_NS 816U
#define SPN_RUNTIME_COPY_TOTAL_NS 824U
#define SPN_RUNTIME_COPY_BYTES 832U
#define SPN_ABORT_ERROR 836U /* normal-service guard reason, independent of cleanup */
enum spn_phase {
 SPN_IDLE, SPN_PREPARING, SPN_PREPARED_PHASE, SPN_ADMISSION, SPN_RUNNING,
 SPN_CLEANUP, SPN_FINISHED
};

static inline void spn_put32(unsigned char *p, unsigned int v)
{
 unsigned int i;
 for (i = 0; i < 4; ++i) p[i] = (unsigned char)(v >> (8 * i));
}
static inline void spn_put64(unsigned char *p, unsigned long long v)
{
 unsigned int i;
 for (i = 0; i < 8; ++i) p[i] = (unsigned char)(v >> (8 * i));
}
#endif
