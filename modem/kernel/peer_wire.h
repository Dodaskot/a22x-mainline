/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_BOUNDED_PEER_WIRE_H
#define A22X_BOUNDED_PEER_WIRE_H

/* Fixed LOOP_BACK48 carrier only. No raw-command, address or length input. */
static inline unsigned int peer_wire_u32(const unsigned char *p)
{
    return (unsigned int)p[0] | ((unsigned int)p[1] << 8) |
           ((unsigned int)p[2] << 16) | ((unsigned int)p[3] << 24);
}

static inline void peer_wire_put32(unsigned char *p, unsigned int value)
{
    p[0] = (unsigned char)value;
    p[1] = (unsigned char)(value >> 8);
    p[2] = (unsigned char)(value >> 16);
    p[3] = (unsigned char)(value >> 24);
}

static inline void peer_request(unsigned char out[60], unsigned int token,
                                const unsigned char nonce[16])
{
    unsigned int i, sum = 0;
    for (i = 0; i < 60; ++i)
        out[i] = 0;
    peer_wire_put32(out, 0x10efcaacU);
    peer_wire_put32(out + 4, 44);
    peer_wire_put32(out + 12, 0x10efcaacU ^ 44U);
    peer_wire_put32(out + 16, 0x00000817U);
    peer_wire_put32(out + 20, 0xe5cfdbacU);
    peer_wire_put32(out + 24, 0x00002406U);
    out[29] = out[31] = 48;
    peer_wire_put32(out + 32, token);
    peer_wire_put32(out + 36, 16);
    for (i = 0; i < 16; ++i)
        out[40 + i] = nonce[i];
    out[56] = 0xbd;
    out[57] = 0xdb;
    for (i = 28; i < 56; ++i)
        sum += out[i];
    out[58] = (unsigned char)sum;
    out[59] = (unsigned char)(sum >> 8);
}

/* Exact 68-byte copy-mode reply framing qualified by the saved original
 * builder/transport writer. Opaque pointer words at payload40..47 are skipped.
 * A different/fragmented frame is unsupported, not an RF-negative result. */
static inline int peer_reply_prefix_valid(const unsigned char in[40])
{
    static const unsigned char expected[40] = {
        0xac,0xca,0xef,0x10, 0x34,0,0,0, 0x10,0,0,0, 0x88,0xca,0xef,0x10,
        0x15,0x34,0,0, 0,0,0xf8,0xf8, 0x11,0,0x0f,0, 0,0,0xff,0x1f,
        4,0,0,0, 0x10,0,0,0
    };
    unsigned int i;
    for (i = 0; i < 40; ++i)
        if (in[i] != expected[i])
            return 0;
    return 1;
}

#endif
