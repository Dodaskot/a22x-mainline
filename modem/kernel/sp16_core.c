/* SPDX-License-Identifier: GPL-2.0-only */
#include "sp16_core.h"
#include "sp16_wire.h"

#define HEAD 0xddbbccaaU
#define DETACHED 0xeeff0011U
#define ATTACHED 0x1100ffeeU
#define ALLOCATED 0x11111111U
#define COMMITTED 0x22222222U
#define DL_CONTROL 0U
#define UL_CONTROL 32U
#define DL_SIZE 1024U
#define DL_COUNT 32U
#define UL_SIZE 1024U
#define UL_COUNT 32U

static int equal_bytes(const unsigned char *a, const unsigned char *b, sp16_u32 n)
{
    sp16_u32 i;
    for (i = 0; i < n; ++i)
        if (a[i] != b[i])
            return 0;
    return 1;
}

static int fail(struct sp16 *p, int error, enum sp16_callback cb, int raw)
{
    if (!p->receipt.error)
        p->receipt.error = error;
    if (cb != SP16_CB_NONE && p->receipt.failed_callback == SP16_CB_NONE)
        p->receipt.failed_callback = cb;
    if (cb == SP16_CB_GUARD) {
        if (!p->receipt.guard_error)
            p->receipt.guard_error = raw;
    } else if (cb != SP16_CB_NONE && !p->receipt.io_error) {
        p->receipt.io_error = raw;
    }
    if (p->operation == SP16_OP_DETACH && !p->receipt.cleanup_error)
        p->receipt.cleanup_error = raw ? raw : error;
    p->state = SP16_FAULT;
    return error;
}

static int guard(struct sp16 *p)
{
    int r;
    ++p->receipt.guards;
    r = p->io.guard(p->io.ctx, p->operation);
    return r ? fail(p, SP16_GUARD, SP16_CB_GUARD, r) : SP16_OK;
}

static int bounds(struct sp16 *p, enum sp16_area area, sp16_u32 off, sp16_u32 n)
{
    sp16_u32 size;
    switch (area) {
    case SP16_CONTROL: size = SP16_CONTROL_BYTES; break;
    case SP16_DL: size = SP16_DL_BYTES; break;
    case SP16_UL: size = SP16_UL_BYTES; break;
    default: return fail(p, SP16_INVALID, SP16_CB_NONE, 0);
    }
    return off <= size && n <= size - off ? SP16_OK :
        fail(p, SP16_INVALID, SP16_CB_NONE, 0);
}

static int read_word(struct sp16 *p, enum sp16_area area, sp16_u32 off, sp16_u32 *v)
{
    int r;
    if ((r = bounds(p, area, off, 4)) != 0 || (r = guard(p)) != 0)
        return r;
    ++p->receipt.io_calls;
    r = p->io.read32(p->io.ctx, area, off, v);
    return r ? fail(p, SP16_IO, SP16_CB_READ32, r) : SP16_OK;
}

static int write_word(struct sp16 *p, enum sp16_area area, sp16_u32 off,
                      sp16_u32 value, sp16_u32 effect)
{
    int r;
    if ((r = bounds(p, area, off, 4)) != 0 || (r = guard(p)) != 0)
        return r;
    p->receipt.effects_attempted |= effect;
    ++p->receipt.io_calls;
    r = p->io.write32(p->io.ctx, area, off, value);
    if (r)
        return fail(p, SP16_IO, SP16_CB_WRITE32, r);
    p->receipt.effects_completed |= effect;
    return SP16_OK;
}

static int read_bytes(struct sp16 *p, enum sp16_area area, sp16_u32 off,
                      unsigned char *out, sp16_u32 n)
{
    int r;
    if ((r = bounds(p, area, off, n)) != 0 || (r = guard(p)) != 0)
        return r;
    ++p->receipt.io_calls;
    r = p->io.copy_from(p->io.ctx, area, off, out, n);
    return r ? fail(p, SP16_IO, SP16_CB_COPY_FROM, r) : SP16_OK;
}

static int write_request(struct sp16 *p, sp16_u32 off, const unsigned char *in)
{
    int r;
    if ((r = bounds(p, SP16_UL, off, 12)) != 0 || (r = guard(p)) != 0)
        return r;
    p->receipt.effects_attempted |= SP16_E_UL_PAYLOAD;
    ++p->receipt.io_calls;
    r = p->io.copy_to(p->io.ctx, SP16_UL, off, in, 12);
    if (r)
        return fail(p, SP16_IO, SP16_CB_COPY_TO, r);
    p->receipt.effects_completed |= SP16_E_UL_PAYLOAD;
    return SP16_OK;
}

static int order(struct sp16 *p)
{
    int r = guard(p);
    if (r)
        return r;
    ++p->receipt.barriers;
    ++p->receipt.io_calls;
    r = p->io.barrier(p->io.ctx);
    return r ? fail(p, SP16_IO, SP16_CB_BARRIER, r) : SP16_OK;
}

static int read_half(struct sp16 *p, sp16_u32 base, sp16_u32 words[8])
{
    sp16_u32 i;
    int r;
    for (i = 0; i < 8; ++i) {
        r = read_word(p, SP16_CONTROL, base + i * 4, &words[i]);
        if (r)
            return r;
    }
    return SP16_OK;
}

static int half_valid(const sp16_u32 w[8], sp16_u32 size, sp16_u32 count,
                      sp16_u32 tail)
{
    /* Public field +0x18 is ring bytes, not the derived page count. */
    return w[0] == HEAD && w[5] == size && w[6] == size * count && w[7] == tail &&
        w[1] < count && w[2] < count && w[3] < count && w[4] < count;
}

static int empty(const sp16_u32 w[8])
{
    return w[1] == w[2] && w[2] == w[3] && w[3] == w[4];
}

static int same_half(const sp16_u32 a[8], const sp16_u32 b[8])
{
    sp16_u32 i;
    for (i = 0; i < 8; ++i)
        if (a[i] != b[i])
            return 0;
    return 1;
}

static sp16_u32 distance(sp16_u32 value, sp16_u32 start, sp16_u32 count)
{
    return (value + count - start) % count;
}

/* There is one UL publication and no AP DL consumption before the matching
 * reply. These facts bound MD cursor movement without comparing mutable full
 * control memory. A moving snapshot may fail closed; it is never retried. */
static int progress(struct sp16 *p, const sp16_u32 dl[8], const sp16_u32 ul[8])
{
    sp16_u32 da, dw, ur, uf, max_ul = p->receipt.published ? 1U : 0U;
    if (!half_valid(dl, DL_SIZE, DL_COUNT, ATTACHED) ||
        !half_valid(ul, UL_SIZE, UL_COUNT, ATTACHED))
        return fail(p, SP16_LAYOUT, SP16_CB_NONE, 0);
    if (dl[2] != p->dl_free || dl[3] != p->dl_read ||
        dl[2] != dl[3] || ul[1] != p->ul_alloc || ul[4] != p->ul_write)
        return fail(p, SP16_PROGRESS, SP16_CB_NONE, 0);
    da = distance(dl[1], p->dl_start, DL_COUNT);
    dw = distance(dl[4], p->dl_start, DL_COUNT);
    ur = distance(ul[3], p->ul_start, UL_COUNT);
    uf = distance(ul[2], p->ul_start, UL_COUNT);
    if (dw > da || ur > max_ul || uf > ur ||
        da < p->receipt.observed_dl_alloc_steps ||
        dw < p->receipt.observed_dl_write_steps ||
        ur < p->receipt.observed_ul_read_steps ||
        uf < p->receipt.observed_ul_free_steps)
        return fail(p, SP16_PROGRESS, SP16_CB_NONE, 0);
    p->receipt.observed_dl_alloc_steps = da;
    p->receipt.observed_dl_write_steps = dw;
    p->receipt.observed_ul_read_steps = ur;
    p->receipt.observed_ul_free_steps = uf;
    return SP16_OK;
}

int sp16_init(struct sp16 *p, const struct sp16_io *io, sp16_u32 token,
              unsigned char sequence)
{
    sp16_u32 i;
    unsigned char *bytes;
    if (!p || !io || !io->guard || !io->read32 || !io->write32 ||
        !io->copy_from || !io->copy_to || !io->barrier || !io->notify)
        return SP16_INVALID;
    bytes = (unsigned char *)p;
    for (i = 0; i < sizeof(*p); ++i)
        bytes[i] = 0;
    p->io = *io;
    p->token = token;
    p->sequence = sequence;
    p->initialized = 1;
    p->state = SP16_NEW;
    return SP16_OK;
}

int sp16_attach(struct sp16 *p)
{
    sp16_u32 dl[8], ul[8], dl2[8], ul2[8], tail;
    int r;
    if (!p || !p->initialized)
        return SP16_INVALID;
    p->operation = SP16_OP_ATTACH;
    if (p->state != SP16_NEW || p->receipt.attach_attempted)
        return fail(p, SP16_STATE, SP16_CB_NONE, 0);
    p->receipt.attach_attempted = 1;
    p->state = SP16_ATTACHING;
    if ((r = guard(p)) != 0 || (r = read_half(p, DL_CONTROL, dl)) != 0 ||
        (r = read_half(p, UL_CONTROL, ul)) != 0)
        return r;
    if (!half_valid(dl, DL_SIZE, DL_COUNT, DETACHED) ||
        !half_valid(ul, UL_SIZE, UL_COUNT, DETACHED) || !empty(dl) || !empty(ul))
        return fail(p, SP16_LAYOUT, SP16_CB_NONE, 0);
    if ((r = read_half(p, DL_CONTROL, dl2)) != 0 ||
        (r = read_half(p, UL_CONTROL, ul2)) != 0)
        return r;
    if (!same_half(dl, dl2) || !same_half(ul, ul2))
        return fail(p, SP16_UNSTABLE, SP16_CB_NONE, 0);
    p->dl_start = p->dl_read = p->dl_free = dl[3];
    p->ul_start = p->ul_alloc = p->ul_write = ul[1];
    p->dl_old_tail = dl[7];
    p->ul_old_tail = ul[7];
    if ((r = write_word(p, SP16_CONTROL, 28, ATTACHED, SP16_E_DL_ATTACH)) != 0 ||
        (r = write_word(p, SP16_CONTROL, 60, ATTACHED, SP16_E_UL_ATTACH)) != 0 ||
        (r = order(p)) != 0)
        return r;
    if ((r = read_word(p, SP16_CONTROL, 28, &tail)) != 0)
        return r;
    if (tail != ATTACHED)
        return fail(p, SP16_UNSTABLE, SP16_CB_NONE, 0);
    if ((r = read_word(p, SP16_CONTROL, 60, &tail)) != 0)
        return r;
    if (tail != ATTACHED)
        return fail(p, SP16_UNSTABLE, SP16_CB_NONE, 0);
    p->state = SP16_ATTACHED;
    return SP16_OK;
}

int sp16_send(struct sp16 *p, const unsigned char request[12])
{
    unsigned char expected[12];
    sp16_u32 dl[8], ul[8], page, next;
    int r;
    if (!p || !p->initialized)
        return SP16_INVALID;
    p->operation = SP16_OP_SEND;
    if (p->state != SP16_ATTACHED || p->receipt.send_attempted)
        return fail(p, SP16_STATE, SP16_CB_NONE, 0);
    p->receipt.send_attempted = 1;
    p->state = SP16_SENDING;
    sp16_request(expected, p->token, p->sequence);
    if (!request || !equal_bytes(request, expected, 12))
        return fail(p, SP16_REQUEST, SP16_CB_NONE, 0);
    if ((r = guard(p)) != 0 || (r = read_half(p, DL_CONTROL, dl)) != 0 ||
        (r = read_half(p, UL_CONTROL, ul)) != 0 || (r = progress(p, dl, ul)) != 0)
        return r;
    page = p->ul_alloc;
    next = (page + 1) % UL_COUNT;
    if (next == ul[2])
        return fail(p, SP16_PROGRESS, SP16_CB_NONE, 0);
    p->receipt.ul_page = page;
    if ((r = write_word(p, SP16_UL, page * UL_SIZE, ALLOCATED,
                        SP16_E_UL_ALLOC_MARK)) != 0 ||
        (r = write_word(p, SP16_UL, page * UL_SIZE + 4, 0,
                        SP16_E_UL_ZERO_LEN)) != 0 ||
        (r = write_word(p, SP16_CONTROL, 36, next, SP16_E_UL_ALLOC)) != 0)
        return r;
    p->ul_alloc = next;
    if ((r = write_request(p, page * UL_SIZE + 8, expected)) != 0 ||
        (r = write_word(p, SP16_UL, page * UL_SIZE + 4, 12,
                        SP16_E_UL_LENGTH)) != 0 ||
        (r = write_word(p, SP16_UL, page * UL_SIZE, COMMITTED,
                        SP16_E_UL_COMMIT_MARK)) != 0 ||
        (r = order(p)) != 0 ||
        (r = write_word(p, SP16_CONTROL, 48, next, SP16_E_UL_PUBLISH)) != 0)
        return r;
    p->ul_write = next;
    p->receipt.published = 1;
    p->state = SP16_PUBLISHED;
    /* MD may already consume the sole publication before notification. Keep
     * the publication latch set even if readback/ownership qualification fails. */
    if ((r = order(p)) != 0 || (r = read_half(p, DL_CONTROL, dl)) != 0 ||
        (r = read_half(p, UL_CONTROL, ul)) != 0 || (r = progress(p, dl, ul)) != 0 ||
        (r = guard(p)) != 0)
        return r;
    p->receipt.effects_attempted |= SP16_E_NOTIFY;
    ++p->receipt.io_calls;
    r = p->io.notify(p->io.ctx);
    p->receipt.notify_error = r;
    if (!r)
        p->receipt.effects_completed |= SP16_E_NOTIFY;
    /* A notification result cannot undo publication or admit a resend. */
    return SP16_OK;
}

int sp16_poll(struct sp16 *p)
{
    sp16_u32 dl[8], ul[8], page, next;
    unsigned char hdr[8], hdr2[8], reply[16], reply2[16];
    sp16_u32 i;
    int r;
    if (!p || !p->initialized)
        return SP16_INVALID;
    p->operation = SP16_OP_POLL;
    if (p->state != SP16_PUBLISHED || !p->receipt.published)
        return fail(p, SP16_STATE, SP16_CB_NONE, 0);
    if (p->receipt.polls >= SP16_MAX_POLLS)
        return fail(p, SP16_LIMIT, SP16_CB_NONE, 0);
    ++p->receipt.polls;
    if ((r = guard(p)) != 0 || (r = read_half(p, DL_CONTROL, dl)) != 0 ||
        (r = read_half(p, UL_CONTROL, ul)) != 0 || (r = progress(p, dl, ul)) != 0)
        return r;
    if (dl[3] == dl[4])
        return SP16_AGAIN;
    page = p->dl_read;
    p->receipt.dl_page = page;
    if ((r = order(p)) != 0 ||
        (r = read_bytes(p, SP16_DL, page * DL_SIZE, hdr, 8)) != 0)
        return r;
    for (i = 0; i < 8; ++i) p->receipt.observed_header[i] = hdr[i];
    if (sp16_wire_u32(hdr) != COMMITTED || sp16_wire_u32(hdr + 4) != 16)
        return fail(p, SP16_FRAME, SP16_CB_NONE, 0);
    if ((r = read_bytes(p, SP16_DL, page * DL_SIZE + 8, reply, 16)) != 0)
        return r;
    for (i = 0; i < 16; ++i) p->receipt.observed_reply[i] = reply[i];
    if (!sp16_reply_header_valid(reply))
        return fail(p, SP16_FRAME, SP16_CB_NONE, 0);
    if (sp16_wire_u32(reply + 4) != p->token)
        return fail(p, SP16_TOKEN, SP16_CB_NONE, 0);
    if (reply[10] != p->sequence)
        return fail(p, SP16_SEQUENCE, SP16_CB_NONE, 0);
    if ((r = order(p)) != 0 ||
        (r = read_bytes(p, SP16_DL, page * DL_SIZE + 8, reply2, 16)) != 0 ||
        (r = read_bytes(p, SP16_DL, page * DL_SIZE, hdr2, 8)) != 0 ||
        (r = read_half(p, DL_CONTROL, dl)) != 0 ||
        (r = read_half(p, UL_CONTROL, ul)) != 0 || (r = progress(p, dl, ul)) != 0)
        return r;
    if (!equal_bytes(hdr, hdr2, 8) || !equal_bytes(reply, reply2, 16) || dl[3] == dl[4])
        return fail(p, SP16_UNSTABLE, SP16_CB_NONE, 0);
    p->receipt.cp24_value = sp16_wire_u32(reply + 12);
    p->receipt.reply_validated = 1;
    next = (page + 1) % DL_COUNT;
    if ((r = write_word(p, SP16_CONTROL, 12, next, SP16_E_DL_READ)) != 0)
        return r;
    p->dl_read = next;
    if ((r = order(p)) != 0 ||
        (r = write_word(p, SP16_CONTROL, 8, next, SP16_E_DL_FREE)) != 0)
        return r;
    p->dl_free = next;
    if ((r = order(p)) != 0)
        return r;
    p->receipt.reply_collected = 1;
    p->state = SP16_COMPLETE;
    return SP16_REPLY;
}

static int restore_tail(struct sp16 *p, sp16_u32 off, sp16_u32 old,
                         sp16_u32 effect, sp16_u32 *restored)
{
    sp16_u32 current;
    int r = read_word(p, SP16_CONTROL, off, &current);
    if (r)
        return r;
    if (current != old && current != ATTACHED)
        return fail(p, SP16_UNSTABLE, SP16_CB_NONE, 0);
    if (current != old) {
        if ((r = write_word(p, SP16_CONTROL, off, old, effect)) != 0 ||
            (r = order(p)) != 0 ||
            (r = read_word(p, SP16_CONTROL, off, &current)) != 0)
            return r;
        if (current != old)
            return fail(p, SP16_UNSTABLE, SP16_CB_NONE, 0);
    }
    *restored = 1;
    return SP16_OK;
}

int sp16_detach(struct sp16 *p)
{
    int r;
    if (!p || !p->initialized)
        return SP16_INVALID;
    p->operation = SP16_OP_DETACH;
    if (p->receipt.detach_attempted)
        return SP16_STATE;
    p->receipt.detach_attempted = 1;
    p->state = SP16_DETACHING;
    if ((r = guard(p)) != 0)
        return r;
    if ((p->receipt.effects_attempted & SP16_E_DL_ATTACH) &&
        (r = restore_tail(p, 28, p->dl_old_tail, SP16_E_DL_RESTORE,
                          &p->receipt.dl_tail_restored)) != 0)
        return r;
    if ((p->receipt.effects_attempted & SP16_E_UL_ATTACH) &&
        (r = restore_tail(p, 60, p->ul_old_tail, SP16_E_UL_RESTORE,
                          &p->receipt.ul_tail_restored)) != 0)
        return r;
    p->receipt.cleanup_done = 1;
    p->state = SP16_DETACHED;
    return SP16_OK;
}
