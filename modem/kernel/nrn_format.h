/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_NRN_FORMAT_H
#define A22X_NRN_FORMAT_H

/* A22XNR01, version1: all integers little endian; signed errors encoded as
 * 32-bit two's complement. Reserved bytes are zero. Fixed page header8B
 * descriptor204B and candidate reply68B are exported; opaque MD words are bytes,
 * never dereferenced. Token/nonce are AP-generated; no kernel pointer.
 * COMPLETE means this diagnostic attempt ended, not a successful exchange.
 * INSTANCE and EVENT_START bind the module instance and admitted event; they
 * are not an observed MD boot generation. Host binds its boot UUID separately.
 */
#define NRN_BYTES 1536U
#define NRN_VERSION 1U
#define NRN_MAGIC "A22XNR01"
#define NRN_VERSION_OFF 8U
#define NRN_SIZE 12U
#define NRN_ENABLED 16U
#define NRN_PREPARED 20U
#define NRN_ATTEMPTED 24U
#define NRN_ADMITTED 28U
#define NRN_COMPLETE 32U
#define NRN_PHASE 36U
#define NRN_ERROR 40U
#define NRN_PREPARE_ERROR 44U
#define NRN_CLEANUP_ERROR 48U
#define NRN_ENVIRONMENT_ERROR 52U
#define NRN_PREPARE_START 56U /* u64 */
#define NRN_START 64U /* u64 */
#define NRN_END 72U /* u64 */
#define NRN_DEADLINE 80U /* u64 */
#define NRN_CLEANUP_START 88U /* u64 */
#define NRN_CLEANUP_DEADLINE 96U /* u64 */
#define NRN_EVENT_START 104U /* u64, passive header32 */
#define NRN_EVENT_LAST_SUCCESS 112U /* u64, passive header40 */
#define NRN_EVENT_FAULT_END 120U /* u64, passive header64 */
#define NRN_INSTANCE 128U /* u64, module preparation monotonic timestamp */
#define NRN_READY_ERROR 136U
#define NRN_READY_STOP 140U
#define NRN_READY_COUNT 144U
#define NRN_READY_PENDING 148U
#define NRN_READY_RX 152U
#define NRN_READY_TX 156U
#define NRN_FS_COUNT 160U
#define NRN_FS_PHASE 164U
#define NRN_POST_ACK 168U
#define NRN_RANDOM_ATTEMPTED 172U
#define NRN_TOKEN 176U
#define NRN_NONCE 180U /* 16 bytes */
#define NRN_CORE_STATE 196U
#define NRN_CORE 200U /* 31 u32 words, names/order below */
enum nrn_core_word {
 NRN_C_ATTACH, NRN_C_SEND, NRN_C_POLLS, NRN_C_DETACH,
 NRN_C_EFFECTS_ATTEMPTED, NRN_C_EFFECTS_COMPLETED, NRN_C_IO_CALLS,
 NRN_C_GUARDS, NRN_C_BARRIERS, NRN_C_ERROR, NRN_C_IO_ERROR, NRN_C_GUARD_ERROR,
 NRN_C_NOTIFY_ERROR, NRN_C_CLEANUP_ERROR, NRN_C_FAILED_CALLBACK,
 NRN_C_PUBLISHED, NRN_C_REPLY_VALIDATED, NRN_C_REPLY_COLLECTED,
 NRN_C_CLEANUP_DONE, NRN_C_PROTOCOL_QUIESCENT, NRN_C_DL_TAIL_RESTORED,
 NRN_C_UL_TAIL_RESTORED, NRN_C_UL_PAGE, NRN_C_DL_PAGE,
 NRN_C_UL_READ_STEPS, NRN_C_UL_FREE_STEPS, NRN_C_DL_ALLOC_STEPS,
 NRN_C_DL_WRITE_STEPS, NRN_C_ATTACH_RETURN, NRN_C_SEND_RETURN,
 NRN_C_DETACH_RETURN, NRN_CORE_WORDS
};
#define NRN_NOTIFY 352U
#define NRN_N_INTENT 0U /* bit0 BUSY write, bit1 TCHNUM write */
#define NRN_N_COMPLETED 4U /* write callback completed; not delivery proof */
#define NRN_N_ERROR 8U
#define NRN_N_ATTEMPTED 12U
#define NRN_N_BEGIN 16U /* u64 */
#define NRN_N_END 24U /* u64 */
#define NRN_N_BUSY_BEFORE 32U
#define NRN_N_PENDING_BEFORE 36U
#define NRN_N_BUSY_MIDDLE 40U
#define NRN_N_PENDING_MIDDLE 44U
#define NRN_N_BUSY_AFTER 48U
#define NRN_N_PENDING_AFTER 52U
#define NRN_N_VALID 56U /* bit0 before, bit1 middle, bit2 after */
#define NRN_N_BUSY_WRITE_TIME 64U /* u64 */
#define NRN_N_TRIGGER_WRITE_TIME 72U /* u64 */
#define NRN_N_CHANNEL 80U
#define NRN_N_MASK 84U
#define NRN_POLLS 448U
#define NRN_POLL_STRIDE 24U
#define NRN_P_ATTEMPTED 0U
#define NRN_P_RETURN 4U
#define NRN_P_BEGIN 8U /* u64 */
#define NRN_P_END 16U /* u64 */
#define NRN_GUARD_CALLS 640U
#define NRN_FIRST_GUARD_ERROR 644U
#define NRN_FIRST_GUARD_TIME 648U /* u64 */
#define NRN_LAST_GUARD_TIME 656U /* u64 */
#define NRN_INITIAL_IRQ 664U
#define NRN_LAST_IRQ 668U
#define NRN_LAST_PENDING 672U
#define NRN_LAST_BUSY 676U
#define NRN_BOUNDARY_ATTEMPTS 680U
#define NRN_BOUNDARY_COMPLETED 684U
#define NRN_CAPABILITY_ACQUIRED 688U
#define NRN_RESOURCE_MODE 692U /* 1 = owner-provided bounded capability */
#define NRN_CONTROL_PHYS 696U /* u64, public source-bound identity only */
#define NRN_DL_PHYS 704U /* u64 */
#define NRN_UL_PHYS 712U /* u64 */
#define NRN_CONTROL_BYTES 720U
#define NRN_DL_BYTES 724U
#define NRN_UL_BYTES 728U
#define NRN_OPERATION_BUDGET_NS 736U /* u64 */
#define NRN_CLEANUP_BUDGET_NS 744U /* u64 */
#define NRN_CAPABILITY_RELEASED 752U
#define NRN_CAPABILITY_RELEASE_ERROR 756U
#define NRN_CONTROL_RESOURCE_OWNED 760U
#define NRN_SAFE_MAPPING_CONTRACT 764U
#define NRN_PROVIDER_GENERATION 768U /* AP owner generation, not MD boot count */
#define NRN_PROVIDER_ABI 772U
#define NRN_PROVIDER_BANK_BASE 776U
#define NRN_PROVIDER_BANK_SIZE 780U
#define NRN_ENCODING 784U
#define NRN_REPLY_HEADER 788U /* 8 bytes */
#define NRN_REPLY 796U /* 68 bytes */
#define NRN_READY_BOUND 864U
#define NRN_GUARD_TOTAL_NS 872U /* u64 */
#define NRN_RUNTIME_COPY_TOTAL_NS 880U /* u64 */
#define NRN_RUNTIME_COPY_BYTES 888U
#define NRN_ABORT_ERROR 892U
#define NRN_RAW_READ_ATTEMPTS 896U
#define NRN_RAW_BYTES_ATTEMPTED 900U
#define NRN_DESCRIPTOR_VALID 904U
#define NRN_DESCRIPTOR 908U /* 204 bytes */
#define NRN_RAW_PHYS 1112U /* u64, public source identity */
#define NRN_RAW_BYTES 1120U
#define NRN_RAW_COPY_TOTAL_NS 1128U /* u64, includes failed provider calls */
#define NRN_RAW_COPY_COMPLETED_BYTES 1136U
enum nrn_phase {
 NRN_IDLE, NRN_PREPARING, NRN_PREPARED_PHASE, NRN_ADMISSION, NRN_RUNNING,
 NRN_CLEANUP, NRN_FINISHED
};

static inline void nrn_put32(unsigned char *p, unsigned int v)
{
 unsigned int i;
 for (i = 0; i < 4; ++i) p[i] = (unsigned char)(v >> (8 * i));
}
static inline void nrn_put64(unsigned char *p, unsigned long long v)
{
 unsigned int i;
 for (i = 0; i < 8; ++i) p[i] = (unsigned char)(v >> (8 * i));
}
#endif
