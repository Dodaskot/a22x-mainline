# v149 boot.img — kernel #16609 with the modem driver

The first published SM-A226B BOOT image with the cellular modem: mobile data, VoLTE and Wi-Fi calls, SMS and two SIM
cards in standby on mainline Linux, without Android. Everything is in the BOOT ramdisk; nothing is written into your
system's `/usr`.

- File: [boot.img](https://github.com/Dodaskot/a22x-mainline/releases/download/v149/boot.img), **33,554,432 bytes (32 MiB)**.
- SHA-256: `a79940971450c36e45f03fad8003dd84dd9c59097ec6787df0d74d58d1a9fb6a`.
- `SHA256SUMS` covers the image and `v149-provenance.json` (every file inside, its source and its licence).

For the **Samsung Galaxy A22 5G SM-A226B** with an unlocked bootloader, **BOOT partition only**. No modem, NV or
calibration partition is written: the phone's own modem files are only read.

## The easy way: everything from one screen

Install [Mainline Recovery 1.1.0-beta78](https://github.com/Dodaskot/mainline-recovery/releases/tag/v1.1.0-beta78), join
Wi-Fi there and choose **Install → Arch Linux ARM → Phosh**. It brings this BOOT, the programs the modem needs and the
[two-SIM build of Phosh, Calls, Chatty and Settings](https://github.com/Dodaskot/mainline-recovery/releases/tag/phone-ui-a22x4)
by itself. No terminal is needed.

**Phosh is recommended:** calls, SMS and the settings of two SIM cards are made for it on this phone. Other desktops get
the same mobile network through the ModemManager interface, with their own programs.

System that is already there: **Install → Flash a partition → boot** with this file. The recovery keeps the previous BOOT.
Use beta78 or newer: before it, a clean Debian 13 or Mobian stays with its own old Phosh, and beta75
replaces this image with v148 when you install a clean system.

## New since v148

- **Modem**: kernel module `a22x_modem` and services which offer both SIM cards to NetworkManager, GNOME Calls, Chatty and
  `mmcli` ([how it works](../../modem/README.md)).
- **Calls** on either SIM over VoLTE and over Wi-Fi, 2G where there is no LTE; hold, call waiting, tones, Bluetooth headsets.
- **Mobile data** on the SIM you choose, 4G and 5G NSA; hotspot. **SMS** on both SIM cards.
- **PIN and PUK**, SIM cards changed while the phone runs, one card only, or none.
- **Sleep**: calls and SMS wake the phone; Wi-Fi can stay connected in sleep.
- Kernel 7.2.0-a22x-camid-r1-e4bt #16609: v148's kernel #166 with Bluetooth call audio and preparations for the camera.

## Checked

| | |
|---|---|
| This exact image on the owner's phone (26.12.2026) | started twice with none of the owner's settings of operators: both SIM cards on VoLTE after 22–26 s, mobile data works; incoming VoLTE calls on Penny (Telekom) and Lidl Connect (Vodafone), sound in both directions confirmed by the owner. Calls over Wi-Fi were checked with the private image only |
| The private image it is derived from (same kernel, module and programs; it has operator tables of the stock firmware which cannot be published) | 15 starts, 20 calls in a row, long calls, hold, headset, SMS, sleep, change of SIM cards, PIN and PUK: [table](../../modem/README.md#verified-on-the-phone-2526122026-arch-linux-arm-with-phosh-two-sim-cards-of-different-operators) |
| Not checked | any other SM-A226B with this image; panels other than JDI; operators other than Telekom, Penny and Lidl Connect (Vodafone) in Germany; distributions other than Arch Linux ARM |

## Known limits

- **Emergency calls (112, 911) have never been made for real, only on a simulated network. Do not rely on this phone for them.**
- While one SIM is in a call, the other cannot make one; a call does not move between VoLTE and Wi-Fi.
- An operator with special VoLTE or Wi-Fi calling settings may refuse the standard ones used here. Please report it.
- **The camera is not in this image yet.** It works on the development phone with separate drivers, which will come later.
- The three touch firmware files are Samsung's, proprietary, the same as in v148. Nine short command frames of the modem's
  media interface were recorded from the stock software; the modem needs them for call sound, and they hold no address,
  number or operator data.

## Roll back

Flash the saved BOOT or [v148](https://github.com/Dodaskot/a22x-mainline/releases/tag/v148) the same way. The mobile network
goes with the image; your system, messages and call history stay.

## Source

Kernel: [linux-a22x, tag `a22x-boot-kernel16609`](https://github.com/Dodaskot/linux-a22x/tree/a22x-boot-kernel16609), GPL-2.0.
Modem module, services, runtime, packer, sleep broker, Wi-Fi and Bluetooth drivers: this repository at tag `v149`
([modem/](../../modem), [conn/](../../conn), [tools/a22x-powerd/](../../tools/a22x-powerd)). Other people's parts:
[THIRD-PARTY.md](../../modem/THIRD-PARTY.md). Development: AI-assisted (Claude, Codex).
