/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_NR_CORE_H
#define A22X_NR_CORE_H

/* No OS, allocator, device, clock or raw-command interface. Offsets are within
 * exactly the three public regions below. Caller supplies the boot/lease/time
 * guard and memory-ordering operations; no callback may re-enter this object. */
typedef unsigned int nr_u32;
typedef char nr_u32_must_be_32_bits[sizeof(nr_u32) == 4 ? 1 : -1];

#define NR_CONTROL_BYTES 1280U
#define NR_DL_BYTES 36864U
#define NR_RAW_BYTES 0x1e00000U
#define NR_UL_BYTES 32768U
#define NR_MAX_POLLS 8U

enum nr_area { NR_CONTROL, NR_DL, NR_UL, NR_RAW };
enum nr_operation { NR_OP_ATTACH, NR_OP_SEND, NR_OP_POLL, NR_OP_DETACH };
enum nr_state {
    NR_NEW, NR_ATTACHING, NR_ATTACHED, NR_SENDING,
    NR_PUBLISHED, NR_COMPLETE, NR_FAULT, NR_DETACHING, NR_DETACHED
};
enum nr_result {
    NR_OK = 0, NR_AGAIN = 1, NR_REPLY = 2,
    NR_INVALID = -1001, NR_STATE = -1002, NR_IO = -1003,
    NR_GUARD = -1004, NR_LAYOUT = -1005, NR_PROGRESS = -1006,
    NR_FRAME = -1007, NR_TOKEN = -1008, NR_SEQUENCE = -1009,
    NR_LIMIT = -1010, NR_REQUEST = -1011, NR_UNSTABLE = -1012,
    NR_DESCRIPTOR = -1013, NR_NONCE = -1014
};
enum nr_effect {
    NR_E_DL_ATTACH = 1U << 0, NR_E_UL_ATTACH = 1U << 1,
    NR_E_UL_ALLOC_MARK = 1U << 2, NR_E_UL_ZERO_LEN = 1U << 3,
    NR_E_UL_ALLOC = 1U << 4, NR_E_UL_PAYLOAD = 1U << 5,
    NR_E_UL_LENGTH = 1U << 6, NR_E_UL_COMMIT_MARK = 1U << 7,
    NR_E_UL_PUBLISH = 1U << 8, NR_E_NOTIFY = 1U << 9,
    NR_E_DL_READ = 1U << 10, NR_E_DL_FREE = 1U << 11,
    NR_E_DL_RESTORE = 1U << 12, NR_E_UL_RESTORE = 1U << 13
};
enum nr_callback {
    NR_CB_NONE, NR_CB_GUARD, NR_CB_READ32, NR_CB_WRITE32,
    NR_CB_COPY_FROM, NR_CB_COPY_TO, NR_CB_BARRIER, NR_CB_NOTIFY
};

struct nr_io {
    void *ctx;
    int (*guard)(void *, enum nr_operation);
    int (*read32)(void *, enum nr_area, nr_u32, nr_u32 *);
    int (*write32)(void *, enum nr_area, nr_u32, nr_u32);
    int (*copy_from)(void *, enum nr_area, nr_u32, unsigned char *, nr_u32);
    int (*copy_to)(void *, enum nr_area, nr_u32, const unsigned char *, nr_u32);
    int (*barrier)(void *);
    int (*notify)(void *);
};

struct nr_receipt {
    nr_u32 attach_attempted, send_attempted, polls, detach_attempted;
    /* Attempt bit is set immediately before the mutating callback, even if
     * that callback returns an error. Success never proves MD consumption. */
    nr_u32 effects_attempted, effects_completed;
    nr_u32 io_calls, guards, barriers;
    int error, io_error, guard_error, notify_error, cleanup_error;
    enum nr_callback failed_callback;
    /* published means the write-cursor callback returned success. Its absence
     * never negates an attempted publication: a failing callback may have
     * written. Test effects_attempted & NR_E_UL_PUBLISH for possible effects. */
    nr_u32 published, reply_validated, reply_collected;
    nr_u32 cleanup_done, protocol_quiescent; /* quiescence is never inferred */
    nr_u32 dl_tail_restored, ul_tail_restored;
    nr_u32 ul_page, dl_page;
    nr_u32 observed_ul_read_steps, observed_ul_free_steps;
    nr_u32 observed_dl_alloc_steps, observed_dl_write_steps;
    nr_u32 encoding, raw_reads, raw_bytes, descriptor_valid;
    unsigned char observed_header[8], observed_descriptor[204], observed_reply[68];
};

struct nr {
    struct nr_io io;
    struct nr_receipt receipt;
    enum nr_state state;
    enum nr_operation operation;
    nr_u32 initialized, token;
    unsigned char nonce[16];
    nr_u32 dl_start, ul_start, dl_read, dl_free, ul_alloc, ul_write;
    nr_u32 dl_old_tail, ul_old_tail;
};

/* Initialize only a fresh object. Reinitializing after an attempted operation
 * is forbidden by the owning controller's single-lease contract. */
int nr_init(struct nr *, const struct nr_io *, nr_u32 token,
              const unsigned char nonce[16]);
int nr_attach(struct nr *);
/* One source-qualified LOOP_BACK48 request; no address/length/command input.
 * Repeated attach/send/poll-after-fault cannot publish a second request. */
int nr_send(struct nr *, const unsigned char request[60]);
/* Up to8 polls. Only204B descriptors and <=68B candidate replies. Two stable
 * copies before AP read/free; no release of foreign or malformed head pages.
 * Every RAW offset/length is preflighted before any RAW callback. */
int nr_poll(struct nr *);
/* One cleanup attempt, including after a fault. Restores only tails whose
 * attach writes were attempted. Never rolls back cursors, payload or notify.
 * Stops on its first guard/IO/conflicting-tail error, without retrying.
 * A duplicate call returns NR_STATE without changing the first receipt. */
int nr_detach(struct nr *);

#endif
