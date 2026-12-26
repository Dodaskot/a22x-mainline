/* SPDX-License-Identifier: GPL-2.0-only */
/* Generated from the stock Android trace capture-ready-sim1 (AP->MD, IPC0, first second after SIPC start).
 * These RIL boot configuration frames are byte-identical in all 15 stock traces of this phone.
 * None of them carries operator, SIM or device data (W12 item 1, n102): the 0d25 frame below is
 * composed from named fields, the other frames are a zero byte or empty. */
#ifndef A22X_AP_SCRIPT_DATA_H
#define A22X_AP_SCRIPT_DATA_H
struct q1_ap_step{u64 delay_ns;u8 main,sub,type;u16 data_len;const u8*data;u8 ipc1;};	/* ipc1: SIM2's port (channel 196) */
/* IPC 0d25 SET: the initial attach profile of SIM1 (IPC0), which the modem keeps and uses for the first LTE bearer.
 * Same layout as initial_profile() of the service (claude-rust apn-core). The stock frame names no network:
 * one profile, number 1, an empty APN (the network gives its default), no user or password, the APN types
 * DEFAULT|SUPL, IPv4v6 at home and IP in roaming (the catalogue's defaults for protocol and roaming_protocol).
 * It resets an APN of an earlier SIM which the modem may still keep. All other bytes are zero. */
#define Q1_PROFILE_LEN 320U
#define Q1_PROFILE_COUNT_AT 0		/* u8: profiles in this frame */
#define Q1_PROFILE_ID_AT 1		/* u8: profile number */
#define Q1_PROFILE_APN_AT 4		/* char[100]: up to 99 characters and a zero (apn-core valid_apn); empty here */
#define Q1_PROFILE_APN_LEN 100U
#define Q1_PROFILE_TYPES_AT 105		/* u32 LE: APN type mask */
#define Q1_PROFILE_PDP_AT 109		/* u8: PDP type at home */
#define Q1_PROFILE_PDP_ROAMING_AT 110	/* u8: PDP type in roaming */
#define Q1_APN_TYPE_DEFAULT 17U		/* Android ApnSetting TYPE_DEFAULT (default|hipri) */
#define Q1_APN_TYPE_SUPL 4U		/* Android ApnSetting TYPE_SUPL */
#define Q1_PDP_IP 0x02U			/* as apn-core IP */
#define Q1_PDP_IPV4V6 0x06U		/* as apn-core IPV4V6 */
#define Q1_LE32_AT(at,v) [(at)]=(u8)(v),[(at)+1]=(u8)((v)>>8),[(at)+2]=(u8)((v)>>16),[(at)+3]=(u8)((v)>>24)
static const u8 q1_ap_profile0[Q1_PROFILE_LEN]={
 [Q1_PROFILE_COUNT_AT]=1,
 [Q1_PROFILE_ID_AT]=1,
 Q1_LE32_AT(Q1_PROFILE_TYPES_AT,Q1_APN_TYPE_DEFAULT|Q1_APN_TYPE_SUPL),
 [Q1_PROFILE_PDP_AT]=Q1_PDP_IPV4V6,
 [Q1_PROFILE_PDP_ROAMING_AT]=Q1_PDP_IP,
};
_Static_assert(Q1_PROFILE_APN_AT+Q1_PROFILE_APN_LEN<=Q1_PROFILE_TYPES_AT,"0d25: the APN field ends before the type mask");
/* Stock gives SIM1 its access point 1 to 8 s after its registration. Here it goes before it, see radio_on_tick. During the registration it makes the network refuse
 * the attach (cause 19), and the modem then waits 11 s. */
static const struct q1_ap_step q1_ap_profile_step={0,0x0d,0x25,3,Q1_PROFILE_LEN,q1_ap_profile0};
static const struct q1_ap_step q1_ap_steps[]={
 /* Stock sends these two within its first second. Everything for SIM2 waits for the end of this script. */
 {4300000000ULL,0x04,0x07,3,0,NULL},
 /* IPC_CALL_SET_CALL_BLOCK_STATUS 0: stock RIL sends it at every start; without it incoming calls are not reported */
 {4800000000ULL,0x02,0x18,3,1,(const u8[]){0}}, /* IPC_SMS_DEVICE_READY SET */
};
#endif
