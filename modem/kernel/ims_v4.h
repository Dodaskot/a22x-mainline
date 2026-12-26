/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef A22X_IMS_V4_H
#define A22X_IMS_V4_H

/* 0d09 from its flags on: bit 0 an address of IPv4 at 2, bit 7 P-CSCF of
 * IPv6. libsec-ril (IpcProtocol41Data::IpcRxIpConfiguration) reads three
 * P-CSCF of IPv4 at 22, 26 and 30 and leaves out those which are zero. */
#define IMS_V4_SIZE 34

/* An IMS session with IPv4 alone. The publisher of its alias and the records
 * of both SIMs ask here, so that each such message counts once for all. */
static inline bool ims_v4_session(const u8 *flags)
{
	u32 i, own = 0, proxy = 0;

	for (i = 0; i < 4; i++)
		own |= flags[2 + i];
	for (i = 0; i < 12; i++)
		proxy |= flags[22 + i];
	return (flags[0] & 0x81) == 1 && own && proxy;
}
#endif
