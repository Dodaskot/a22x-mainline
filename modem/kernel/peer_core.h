/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_BOUNDED_PEER_CORE_H
#define A22X_BOUNDED_PEER_CORE_H

/* No OS, allocator, device, clock or raw-command interface. Offsets are within
 * exactly the three public regions below. Caller supplies the boot/lease/time
 * guard and memory-ordering operations; no callback may re-enter this object. */
typedef unsigned int peer_u32;
typedef char peer_u32_must_be_32_bits[sizeof(peer_u32) == 4 ? 1 : -1];

#define PEER_CONTROL_BYTES 1280U
#define PEER_DL_BYTES 122880U
#define PEER_UL_BYTES 32768U
#define PEER_MAX_POLLS 8U

enum peer_area { PEER_CONTROL, PEER_DL, PEER_UL };
enum peer_operation { PEER_OP_ATTACH, PEER_OP_SEND, PEER_OP_POLL, PEER_OP_DETACH };
enum peer_state {
    PEER_NEW, PEER_ATTACHING, PEER_ATTACHED, PEER_SENDING,
    PEER_PUBLISHED, PEER_COMPLETE, PEER_FAULT, PEER_DETACHING, PEER_DETACHED
};
enum peer_result {
    PEER_OK = 0, PEER_AGAIN = 1, PEER_REPLY = 2,
    PEER_INVALID = -1001, PEER_STATE = -1002, PEER_IO = -1003,
    PEER_GUARD = -1004, PEER_LAYOUT = -1005, PEER_PROGRESS = -1006,
    PEER_FRAME = -1007, PEER_TOKEN = -1008, PEER_NONCE = -1009,
    PEER_LIMIT = -1010, PEER_REQUEST = -1011, PEER_UNSTABLE = -1012
};
enum peer_effect {
    PEER_E_DL_ATTACH = 1U << 0, PEER_E_UL_ATTACH = 1U << 1,
    PEER_E_UL_ALLOC_MARK = 1U << 2, PEER_E_UL_ZERO_LEN = 1U << 3,
    PEER_E_UL_ALLOC = 1U << 4, PEER_E_UL_PAYLOAD = 1U << 5,
    PEER_E_UL_LENGTH = 1U << 6, PEER_E_UL_COMMIT_MARK = 1U << 7,
    PEER_E_UL_PUBLISH = 1U << 8, PEER_E_NOTIFY = 1U << 9,
    PEER_E_DL_READ = 1U << 10, PEER_E_DL_FREE = 1U << 11,
    PEER_E_DL_RESTORE = 1U << 12, PEER_E_UL_RESTORE = 1U << 13
};
enum peer_callback {
    PEER_CB_NONE, PEER_CB_GUARD, PEER_CB_READ32, PEER_CB_WRITE32,
    PEER_CB_COPY_FROM, PEER_CB_COPY_TO, PEER_CB_BARRIER, PEER_CB_NOTIFY
};

struct peer_io {
    void *ctx;
    int (*guard)(void *, enum peer_operation);
    int (*read32)(void *, enum peer_area, peer_u32, peer_u32 *);
    int (*write32)(void *, enum peer_area, peer_u32, peer_u32);
    int (*copy_from)(void *, enum peer_area, peer_u32, unsigned char *, peer_u32);
    int (*copy_to)(void *, enum peer_area, peer_u32, const unsigned char *, peer_u32);
    int (*barrier)(void *);
    int (*notify)(void *);
};

struct peer_receipt {
    peer_u32 attach_attempted, send_attempted, polls, detach_attempted;
    /* Attempt bit is set immediately before the mutating callback, even if
     * that callback returns an error. Success never proves MD consumption. */
    peer_u32 effects_attempted, effects_completed;
    peer_u32 io_calls, guards, barriers;
    int error, io_error, guard_error, notify_error, cleanup_error;
    enum peer_callback failed_callback;
    /* published means the write-cursor callback returned success. Its absence
     * never negates an attempted publication: a failing callback may have
     * written. Test effects_attempted & PEER_E_UL_PUBLISH for possible effects. */
    peer_u32 published, reply_validated, reply_collected;
    peer_u32 cleanup_done, protocol_quiescent; /* quiescence is never inferred */
    peer_u32 dl_tail_restored, ul_tail_restored;
    peer_u32 ul_page, dl_page;
    peer_u32 observed_ul_read_steps, observed_ul_free_steps;
    peer_u32 observed_dl_alloc_steps, observed_dl_write_steps;
};

struct peer {
    struct peer_io io;
    struct peer_receipt receipt;
    enum peer_state state;
    enum peer_operation operation;
    peer_u32 initialized, token;
    unsigned char nonce[16];
    peer_u32 dl_start, ul_start, dl_read, dl_free, ul_alloc, ul_write;
    peer_u32 dl_old_tail, ul_old_tail;
};

/* Initialize only a fresh object. Reinitializing after an attempted operation
 * is forbidden by the owning controller's single-lease contract. */
int peer_init(struct peer *, const struct peer_io *, peer_u32 token,
              const unsigned char nonce[16]);
int peer_attach(struct peer *);
/* The argument must byte-match peer_request(token, nonce); no other command
 * or variable length is admitted. This attempt is permanently consumed. */
int peer_send(struct peer *, const unsigned char request[60]);
/* One bounded observation, at most eight total. Foreign/invalid head frames
 * remain unread. Never reads payload bytes40..47 or an untrusted length. */
int peer_poll(struct peer *);
/* One cleanup attempt, including after a fault. Restores only tails whose
 * attach writes were attempted. Never rolls back cursors, payload or notify.
 * Stops on its first guard/IO/conflicting-tail error, without retrying.
 * A duplicate call returns PEER_STATE without changing the first receipt. */
int peer_detach(struct peer *);

#endif
