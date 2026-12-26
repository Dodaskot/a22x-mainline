/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_NR_WIRE_H
#define A22X_NR_WIRE_H

/* Fixed LOOP_BACK48 carrier only. No raw-command, address or length input. */
static inline unsigned int nr_wire_u32(const unsigned char *p)
{
    return (unsigned int)p[0] | ((unsigned int)p[1] << 8) |
           ((unsigned int)p[2] << 16) | ((unsigned int)p[3] << 24);
}

static inline void nr_wire_put32(unsigned char *p, unsigned int value)
{
    p[0] = (unsigned char)value;
    p[1] = (unsigned char)(value >> 8);
    p[2] = (unsigned char)(value >> 16);
    p[3] = (unsigned char)(value >> 24);
}

static inline void nr_request(unsigned char out[60], unsigned int token,
                                const unsigned char nonce[16])
{
    unsigned int i, sum = 0;
    for (i = 0; i < 60; ++i)
        out[i] = 0;
    nr_wire_put32(out, 0x10efcaacU);
    nr_wire_put32(out + 4, 44);
    nr_wire_put32(out + 12, 0x10efcaacU ^ 44U);
    nr_wire_put32(out + 16, 0x00000817U);
    nr_wire_put32(out + 20, 0xe5cfdbacU);
    nr_wire_put32(out + 24, 0x00002406U);
    out[29] = out[31] = 48;
    nr_wire_put32(out + 32, token);
    nr_wire_put32(out + 36, 16);
    for (i = 0; i < 16; ++i)
        out[40 + i] = nonce[i];
    out[56] = 0xbd;
    out[57] = 0xdb;
    for (i = 28; i < 56; ++i)
        sum += out[i];
    out[58] = (unsigned char)sum;
    out[59] = (unsigned char)(sum >> 8);
}

/* Clear or XOR-encoded normal ILM. Only8 ILM bytes are encoded; the
 * token/nonce and lengths remain clear. Opaque firmware words are not pointers
 * in this interface. Derived key equality is formatting, not authentication. */
static inline int nr_reply_prefix_valid(const unsigned char in[68], unsigned int *encoded)
{
    unsigned int i, flag=in[20], first, second;
    if (nr_wire_u32(in)!=0x10efcaacU || nr_wire_u32(in+4)!=52U ||
        nr_wire_u32(in+8)!=16U || nr_wire_u32(in+12)!=(0x10efcaacU^52U^16U) ||
        nr_wire_u32(in+16)!=0x3415U || (flag!=0 && flag!=2) ||
        in[21]!=0 || in[22]!=0xf8 || in[23]!=(unsigned char)(0xf8U^flag) ||
        nr_wire_u32(in+32)!=4 || nr_wire_u32(in+36)!=16)
        return 0;
    first=nr_wire_u32(in+24)^0x000f0011U;
    second=nr_wire_u32(in+28)^0x1fff0000U;
    i=(flag==0) ? (first==0 && second==0) : (first==second);
    if(i)*encoded=flag==2;
    return (int)i;
}
#endif
