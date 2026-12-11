# Mobile data, SMS and the first calls, 2026-12-11

On 2026-12-11 the modem of one A22x went from SIM1 READY to everyday first
steps in Debian: it **starts with the phone, registers over LTE with 5G (NSA)
and gives Phosh mobile data**. It also **sent and received text messages** and
**answered a call**. All are firsts. This report follows the
[2026-11-03 investigation](MODEM-VALIDATION-20261103.md), whose DigRF
assertion is explained and fixed below.

None of this is in a release. It runs on one phone with one SIM, as a test
module and a set of services that are not published yet.

## State

| Step | Result |
|---|---|
| Boot handshake, HS2 | works, as before |
| Assertion `drv_drf_common.c:342` after HS2 | cause found, not seen since the fix |
| File service after HS2 | up to 1,586 requests in one 50 s window, no unanswered request left |
| SIM1 READY and phone book ready | repeated in every full-length run |
| Modem starts with the radio on | works without a command from Linux |
| Registered in the home network over 2G | **yes, two runs**, 44 s and 33 s after service start |
| Registered in the home network over LTE | **yes, in all nine runs since**, 10 to 17 s after service start |
| Outgoing SMS | **sent and delivered, one message** |
| 5G (NSA) | **added to LTE by the network** while data flows; the share of data it carries is not measured |
| Starts with the phone | **yes**: registered about 30 s after switching on, no computer needed |
| Longest session so far | 16 minutes, ended by a restart; no modem crash in it |
| Mobile data in Phosh | **works**, confirmed by the user: 25 MB in 1.3 s at best |
| Incoming calls | **work**, confirmed by the user in both directions of sound; the screen goes dark at the ear |
| Outgoing calls | **work** from GNOME Calls; over 2G they take 6 to 30 s to start ringing |
| Incoming SMS | **works over LTE and 2G**, also while the phone sleeps |
| Outgoing SMS from Chatty's interface | **sent and received**, one message |
| Sleep with the modem on | **works**: an SMS and a call woke the phone; data works afterwards |
| Sleep current with the modem on | about **45 mA** in plain s2idle, **11.5 mA** in the SoC's deep sleep (one 6-minute sleep, no cable) |
| Airplane mode, choice of 2G/3G/4G/5G | **work** from the desktop's settings |
| VoLTE | **registration and outgoing calls work from Linux**; sound from the other side measured, the rest is open (see below) |

## Assertion 342: the modem's digital RF supply

The modem asserted about 12 ms after its first radio sleep. During that
sleep (about 22 ms) the PMIC rail VPU, which feeds the digital part of the RF
transceiver on this board, dropped to zero instead of its low-power level.

Stock Android sets a low-power vote for VPU in
`pmic_buck_vpu_lp(SRCLKEN1, 1, 1, HW_LP)`. The Linux LP table had copied the
votes of four LDOs and missed this buck. The modem sets the enable bit itself;
Linux has to set bit 1 of the MT6359 register `0x149a`. With that bit set
before the first radio sleep, VPU stays at its low-power level and the
assertion has not returned.

The harness still writes the bit at each run. The change to the kernel's own
LP table is drafted but not built or tested.

## Why the radio stayed off

The modem keeps its radio state in the NVRAM file `IP36_003`: one byte per SIM
for "radio off", one per SIM for the network mode, then a 32-byte check value.
On the test phone Android had last been shut down in flight mode, so the modem
came up with the radio off every time. Switching it on later made the modem
restart the SIM, after which it did not return to service.

The harness keeps files in RAM and used to forget the modem's own update. It
now returns the record that the modem wrote after the radio was switched on.
The modem then starts with the radio on, like stock Android, with no SIM
restart. Nothing is written to the phone's partitions.

## LTE: an access point left over from another SIM

In the first two runs the modem stayed on an LTE cell for 18 seconds with a
good signal (RSRP about -96 dBm), never registered and fell back to 2G.

The modem stores the access point name (APN) for LTE in its own files. A SIM
of another operator had been used before, and its APN was still stored. 2G
calls and SMS do not need an APN, so only LTE failed. In every stock trace the
stored APN matches the operator of the SIM.

Stock Android sends the data profile with the IPC command `0d25`. The harness
now sends the same frame, byte for byte, with the APN of the SIM in use. The
modem then registered on LTE with the same sequence of notifications as under
Android.

## Mobile data

User data does not go through the shared-memory rings that carry file requests
and commands. It uses DPMAIF, a separate hardware block. The harness sets it up
in the stock order before the modem's second handshake and polls its receive
ring; interrupts stay off.

Three things were needed besides the setup:

- **A reply to an RPC request.** When a session opens, the modem asks which
  uplink queue a network interface uses (`0x400d`) and waits. Without the
  answer it assigns no address.
- **IPv6.** The access point used here is IPv6 only.
- **Opening the session twice.** With this operator the first session after
  an attach carries no internet traffic. The same happens in a stock Android
  trace, where 214 of 214 DNS queries went unanswered. Android closes the
  session and opens it again about three seconds later with identical
  commands, and traffic flows. The harness now does the same.

In the run that followed, two public servers answered all pings and DNS
queries. The first ping took 20 ms.

The next run added a Linux network interface. During it, `curl` on the phone,
bound to that interface, downloaded 5 MB in 0.56 s (about 71 Mbit/s). Later
25 MB took 1.3 s (about 156 Mbit/s). These are single short measurements, not
a speed test.

## Everyday service

The 50-second test window is gone. A service starts the modem with the phone,
and a kernel thread then serves it. Since the phone side now speaks the
ModemManager D-Bus interface, NetworkManager and Phosh see an ordinary mobile
modem: the connection comes up by itself, and the panel has a working
"Cellular" switch. Connections from the mobile network to the phone are
blocked, because the image has SSH enabled.

The modem used to be polled every few milliseconds. It now raises interrupts,
after the scheme in Serlk's mainline driver for the Unihertz Titan 2
([titan2-linux](https://github.com/Serlk/titan2-linux)). They are handled
during suspend-to-idle too, so the modem's file requests do not have to wake
the phone.

## Calls

For a call the network moves the phone from LTE to 2G (there is no VoLTE).
That worked from the start, but the modem did not report the call to Linux.
Stock Android sends one command at every start that had been left out,
`IpcTxCallSetCallBlockStatus` with value 0. With it the modem reports
incoming calls.

The voice does not pass through Linux: the modem and the audio front end
exchange it directly. Linux sets the audio switches and tells the modem's
speech engine to start. The messages for that were taken from the protocol
description in [t2-speechd](https://github.com/Serlk/titan2-tools), also for
the Titan 2; the A22x modem answers them as described.

GNOME Calls and Chatty are installed and connected to the modem. Calls in
both directions were made from GNOME Calls with sound both ways, and the
proximity sensor darkens the screen at the ear (its threshold had to come
down from 200 to 150).

## Sleep

Phosh did not let the phone sleep: GNOME's "about to suspend" notification
turned the screen on once a minute. Sleep is now decided by `t2-powerd`,
Serlk's sleep broker for the Titan 2
([titan2-tools](https://github.com/Serlk/titan2-tools)): 20 s after the
screen goes off, unless a call, sound, an SSH session or a computer on the
cable holds it.

In plain suspend-to-idle with the modem registered the phone drew about
45 mA. The 11.3 mA of the [hardware table](HARDWARE.md) came from the SoC's
own deep sleep, which the kernel's `mt6833-lpm` driver only enters after its
firmware has been prepared by hand. That preparation now runs at every start
and the deep state is armed before each sleep. With the modem registered and
idle, one six-minute sleep without a cable drew **11.5 mA**; the 26 MHz
crystal was off for 80 to 97 % of the test sleeps. While the modem still
holds its connection (about half a minute after the last packet) the crystal
stays on.

In that sleep the data path's block (DPMAIF) loses the state of its
power-gated half, as the stock driver expects: it checks a marker register on
resume and sets the uplink up again. The module now does the same; before
that, no packet left the phone after a deep sleep.

## The data session comes back

The modem closes the internet session when the radio is switched off, and
the network may close it too. The module then opens it again with the same
sequence as at the start, and the phone-side service hands the new addresses
to NetworkManager. After airplane mode the internet is back in about 13 s.

Airplane mode sends the stock command for it (`IPC_PWR_PHONE_STATE`, low
power and normal), and the choice of networks goes to `IPC_NET_MODE_SEL`.
With this operator's IPv6 access point there is no data in GSM-only mode;
stock Android's own capture shows the same refusal.

## VoLTE

On this modem the IMS client is not in the modem: under Android a Samsung
service on the application processor registers over SIP and only tells the
modem what happened. A first client for Linux does the following, all read
off the captures of stock Android:

- opens the IMS session with the stock frames and gives it its own network
  interface;
- registers with the operator's P-CSCF: the SIM answers the AKA challenge
  through the modem (`IPC_SEC_IMS_AUTH`), and the IPsec associations (ESP,
  HMAC-SHA1, no encryption, which is what the network offers) are done in
  user space, because the kernel has no ESP;
- renews and ends the registration;
- places a call: INVITE with AMR-WB and AMR, then the modem's own messages
  for the IMS state, the call list and the media (addresses, ports, the codec
  of the SDP answer). The modem does the RTP and the voice coding itself.

Outgoing calls ring after 5 to 8 s instead of up to 30 s over 2G. The sound
from the other side arrives: measured on the phone at the modem's audio
output during a call (silent without one). Two things had to match stock for
that: the modem's speech path has to be on before the call is signalled, and
the codec given to the modem has to be the one the network answered with.

Open: sound towards the other side is not confirmed, incoming VoLTE calls
reach the client but were not connected yet (the network tries the 2G path
for 15 s first), and nothing keeps the registration up between tests. Calls
therefore still use 2G in everyday use.

## The first SMS

The harness read the message centre's address from the SIM, waited for
registration and sent one message with a status report requested. The network
accepted it after 4.2 s with error code 0. Five seconds later the status report
arrived: same message reference, same recipient, status 0 (delivered).

The request format was taken from the stock RIL, because none of the stock
traces contains an SMS sent this way.

## Other fixes

- **Request order.** The first requests after HS2 no longer have to arrive in
  one fixed order. That order had ended several runs after a few requests.
- **Missing files.** Files that exist on the phone but not in the service
  table are served from the phone's own copies. The modem used to be told they
  were missing and created defaults.
- **SIM toolkit.** The SIM's first command (SET UP EVENT LIST) gets the same
  answer that stock Android gives.
- **Capacity.** One run can hold 6,144 requests (1,280 before).
- **Checking.** Each run is compared with 15 stock Android traces (49,834 file
  transactions). In runs 014 and later no reply status was unknown to stock
  among the requests that could be matched.

- **Faster registration.** The modem gets back four state files that it wrote
  itself in the previous run. In the one run with them, registration took 33 s
  instead of 44 s.

## What was tried and did not help

Sending the radio-on command early or late, replaying the stock RIL's start-up
configuration, reporting SMS readiness, answering the SIM toolkit command and
serving the missing files each worked as intended, but none of them led to
registration with the SIM that was used then. That SIM was unpaid, so those
runs do not show which of the changes registration needs.

## Limits

- The access point is fixed for the SIM in use; choosing it from the SIM is
  still to be done. It is IPv6 only, so IPv4 sites need a DNS64 resolver.
- One SIM only. The second slot has not been tried.
- Harness runs that use the radio fail the host's SIPC audit: it does not know the new
  record type for frames sent by the AP. The captures are complete, but that
  log has no independent check.
- Incoming SMS are acknowledged only after they are written to the phone's
  storage and read back.
- When the modem stops, only a restart of the phone brings it back.
- Once, at a start, the module's service stopped four seconds after it began;
  the next start was normal. The cause is not known.
- After the deep-sleep preparation the CPUs idle in WFI only while awake; what
  that costs in awake current is not measured.

## Evidence

Raw captures stay private, because they contain device and SIM data.

| Run | Module SHA-256 | Evidence archive SHA-256 |
|---|---|---|
| 016, radio on from start | `6fada2038a234f189f50e4c4bf901e915db61285b361651ed13d82dba0518e88` | `6892fdc6d1c979be6593de44e74f990c24b6d675afec24bd27db4265643ced17` |
| 017, home network | `83d14ee7ac8617919ef877121af0d3df304f7b90d3facaa89feabaf8022deb5a` | `7c12a6e732ba5dd3f5e87bd241327a31a289d415221c0b4691a923b67ae74aa3` |
| 020, SMS delivered | `0ff4be282b76f3e7ce981c474c6f5ee358fe1c88cdb10b891630564544429898` | `274c2a368f9ffebce9df11da34519df6903a0d449dc340f4437bfc5b66587e13` |
| 021, LTE | `27a029c83d2780275c9c9362549b791940a739b970821b5486ac44236b240edc` | `526c7fd2a0e54ebc034ae8ddb2fa90454b8e86a72ad6862711df7e397b5d2d48` |
| 029, mobile data | `d5aed8668c6a54c9871114da05f175579ff2ee968076e14268e57131c4a3b932` | `5c81ba7530fc2ae8e41d68fb1b941dccfa8aaaf2620d9f95ad621f2af5d0d0d6` |
| 030, network interface | `66da6e6ce9a67ee99d8894faed748271f8181ec723babedaef3982763e8569a1` | `2e773e5a367b930e47c1b921871534c43ec2a7c544fc16e65f2450dac38873de` |
| boot `a25a56a9`, first answered call and incoming SMS | `9ac9692c1a0659f4ca357febd4ccb3cd8d903eb1b740c2b9928ff0ce7452715f` | not archived |
