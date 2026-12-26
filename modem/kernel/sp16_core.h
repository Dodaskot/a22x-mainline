/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_SP16_CORE_H
#define A22X_SP16_CORE_H

/* No OS, allocator, device, clock or raw-command interface. Offsets are within
 * exactly the three public regions below. Caller supplies the boot/lease/time
 * guard and memory-ordering operations; no callback may re-enter this object. */
typedef unsigned int sp16_u32;
typedef char sp16_u32_must_be_32_bits[sizeof(sp16_u32) == 4 ? 1 : -1];

#define SP16_CONTROL_BYTES 1280U
#define SP16_DL_BYTES 32768U
#define SP16_UL_BYTES 32768U
#define SP16_MAX_POLLS 8U

enum sp16_area { SP16_CONTROL, SP16_DL, SP16_UL };
enum sp16_operation { SP16_OP_ATTACH, SP16_OP_SEND, SP16_OP_POLL, SP16_OP_DETACH };
enum sp16_state {
    SP16_NEW, SP16_ATTACHING, SP16_ATTACHED, SP16_SENDING,
    SP16_PUBLISHED, SP16_COMPLETE, SP16_FAULT, SP16_DETACHING, SP16_DETACHED
};
enum sp16_result {
    SP16_OK = 0, SP16_AGAIN = 1, SP16_REPLY = 2,
    SP16_INVALID = -1001, SP16_STATE = -1002, SP16_IO = -1003,
    SP16_GUARD = -1004, SP16_LAYOUT = -1005, SP16_PROGRESS = -1006,
    SP16_FRAME = -1007, SP16_TOKEN = -1008, SP16_SEQUENCE = -1009,
    SP16_LIMIT = -1010, SP16_REQUEST = -1011, SP16_UNSTABLE = -1012
};
enum sp16_effect {
    SP16_E_DL_ATTACH = 1U << 0, SP16_E_UL_ATTACH = 1U << 1,
    SP16_E_UL_ALLOC_MARK = 1U << 2, SP16_E_UL_ZERO_LEN = 1U << 3,
    SP16_E_UL_ALLOC = 1U << 4, SP16_E_UL_PAYLOAD = 1U << 5,
    SP16_E_UL_LENGTH = 1U << 6, SP16_E_UL_COMMIT_MARK = 1U << 7,
    SP16_E_UL_PUBLISH = 1U << 8, SP16_E_NOTIFY = 1U << 9,
    SP16_E_DL_READ = 1U << 10, SP16_E_DL_FREE = 1U << 11,
    SP16_E_DL_RESTORE = 1U << 12, SP16_E_UL_RESTORE = 1U << 13
};
enum sp16_callback {
    SP16_CB_NONE, SP16_CB_GUARD, SP16_CB_READ32, SP16_CB_WRITE32,
    SP16_CB_COPY_FROM, SP16_CB_COPY_TO, SP16_CB_BARRIER, SP16_CB_NOTIFY
};

struct sp16_io {
    void *ctx;
    int (*guard)(void *, enum sp16_operation);
    int (*read32)(void *, enum sp16_area, sp16_u32, sp16_u32 *);
    int (*write32)(void *, enum sp16_area, sp16_u32, sp16_u32);
    int (*copy_from)(void *, enum sp16_area, sp16_u32, unsigned char *, sp16_u32);
    int (*copy_to)(void *, enum sp16_area, sp16_u32, const unsigned char *, sp16_u32);
    int (*barrier)(void *);
    int (*notify)(void *);
};

struct sp16_receipt {
    sp16_u32 attach_attempted, send_attempted, polls, detach_attempted;
    /* Attempt bit is set immediately before the mutating callback, even if
     * that callback returns an error. Success never proves MD consumption. */
    sp16_u32 effects_attempted, effects_completed;
    sp16_u32 io_calls, guards, barriers;
    int error, io_error, guard_error, notify_error, cleanup_error;
    enum sp16_callback failed_callback;
    /* published means the write-cursor callback returned success. Its absence
     * never negates an attempted publication: a failing callback may have
     * written. Test effects_attempted & SP16_E_UL_PUBLISH for possible effects. */
    sp16_u32 published, reply_validated, reply_collected;
    sp16_u32 cleanup_done, protocol_quiescent; /* quiescence is never inferred */
    sp16_u32 dl_tail_restored, ul_tail_restored;
    sp16_u32 ul_page, dl_page;
    sp16_u32 observed_ul_read_steps, observed_ul_free_steps;
    sp16_u32 observed_dl_alloc_steps, observed_dl_write_steps;
    sp16_u32 cp24_value; /* meaningful only when reply_validated */
    unsigned char observed_header[8], observed_reply[16];
};

struct sp16 {
    struct sp16_io io;
    struct sp16_receipt receipt;
    enum sp16_state state;
    enum sp16_operation operation;
    sp16_u32 initialized, token;
    unsigned char sequence;
    sp16_u32 dl_start, ul_start, dl_read, dl_free, ul_alloc, ul_write;
    sp16_u32 dl_old_tail, ul_old_tail;
};

/* Initialize only a fresh object. Reinitializing after an attempted operation
 * is forbidden by the owning controller's single-lease contract. */
int sp16_init(struct sp16 *, const struct sp16_io *, sp16_u32 token,
              unsigned char sequence);
int sp16_attach(struct sp16 *);
/* The argument must byte-match sp16_request(token, sequence); no other command
 * or variable length is admitted. Opcode16 reads CP24/select3 in ROM. This attempt is permanently consumed. */
int sp16_send(struct sp16 *, const unsigned char request[12]);
/* One bounded observation, at most eight total. Foreign/invalid head frames
 * remain unread. Never reads payload bytes40..47 or an untrusted length. */
int sp16_poll(struct sp16 *);
/* One cleanup attempt, including after a fault. Restores only tails whose
 * attach writes were attempted. Never rolls back cursors, payload or notify.
 * Stops on its first guard/IO/conflicting-tail error, without retrying.
 * A duplicate call returns SP16_STATE without changing the first receipt. */
int sp16_detach(struct sp16 *);

#endif
