# Persistent VoLTE on the SM-A226B

Hardware observations from 2026-12-12 on Debian 13, kernel build 166 and a development modem driver derived from n063. The [previous report](MODEM-VALIDATION-20261211.md) covers earlier results including SIM readiness, circuit-switched calls, SMS, data and wakeup.

## Calls on one registration

The same service process and registration handled both calls. The modem accepted the IMS status indication. A desktop call state observer recorded when each call became active. The handset owner confirmed speech in both directions for each conversation. Data probes ran while each call was active.

| Call | Active duration | Signalling | Audio | Mobile data |
| --- | ---: | --- | --- | --- |
| Outgoing | 48.584 s | Progress, ringing and a successful final response | Both directions | IPv4 and IPv6 |
| Incoming | 17.260 s | One TCP INVITE, ringing, acceptance, ACK and remote BYE | Both directions | IPv4 and IPv6 |

The incoming call appeared on the desktop on the first attempt. Modem preparation took 7 ms. The interval from receiving the request to sending the ringing response was about 34 ms. Nine complete one-minute observation windows around the two calls contained 14 radio reports, with no transition to circuit-switched calling or reported cause 114. The handset stayed awake throughout. This result is independent of the status icon shown by the desktop.

## Delivery and registration

Earlier tests included both incoming circuit-switched fallback and LTE offers cancelled before the desktop could answer. The earlier listener could only receive SIP over UDP. The network also tried to open a TCP connection to the negotiated IMS server port. The working version accepts both transports, uses a private network namespace for the TCP endpoint and sends responses on the connection that delivered the request. The successful incoming call used TCP. More than one change separated these trials, so this observation alone cannot assign every earlier failure to transport.

The service uses the SIM's home network, the current IMS bearer and the advertised proxy addresses. A second contact can coexist with the local registration. Contact expiry and registration events are evaluated for the local binding. The same registration remains available after call teardown. Signalling integrity and voice confidentiality are separate properties. The test did not establish end-to-end voice encryption.

## Reproduction and limits

The [IMS service source](../rootfs/a22x-ims/) includes offline tests and an owner-side profile builder. The generated profile and five of the seven Python modules matched the installed files byte for byte. Two libraries omit old standalone prototype commands. The retained function bodies matched, and a simulated update and rollback restored the previous files. The locally built component passed its tests in a clean directory.

The development handset still uses its separately installed modem driver, daemon and supporting services. The public images have not acquired a working modem through this change. A complete installation from this repository, a call from suspend over the new transport, extended registration and standby measurements, multi-call support and testing across distributions remain open. No emergency calling test was performed.
