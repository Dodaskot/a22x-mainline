# a22x-modem-userspace 0.1.0~d18.1 (arm64, Debian 13)

Userspace of the Samsung Galaxy A22 5G (SM-A226B, MT6833) dual-SIM modem stack, as running on the
test phone on 15.12.2026:

- ModemManager-compatible service (`a22x-modemd`) with **per-SIM** objects: `Modem/0` = SIM1, `Modem/1` = SIM2,
  each with its own Voice, Messaging and USSD; data-SIM selection through NetworkManager / GNOME Settings
  (`a22x-sim1` / `a22x-sim2` devices). API contract: `/usr/share/doc/a22x-modem-userspace/API.uk.md`.
- Automatic SIM2 bring-up, including the fix for slow 2G PS attach (CS-registration fallback) and a bounded
  one-shot recovery timer (`a22x-sim2-kick`).
- Bluetooth HFP call audio over MediaTek BTCVSD (mSBC with packet-loss concealment).
- Incoming SMS storage with the source SIM, oFono-compatible adapter (`a22x-ofono`, not enabled by default).

Installs under `/usr/lib/a22x` (`A22X_RUNTIME=/usr/lib/a22x`) with systemd units in `/usr/lib/systemd/system`.
Units in `/etc/systemd/system` take precedence, so an existing development installation keeps working.

**Not included** (device-local, never published): kernel modules and their parameters (they come with the
matching A22x BOOT/kernel modem kit and its `a22x-modem.service`), Bluetooth address, SIM identifiers and the
stock modem media captures needed for VoLTE.

```sh
sudo apt install ./a22x-modem-userspace_0.1.0~d18.1_arm64.deb
```

Status: verified on the A22x with BOOT #16609 (two SIMs on LTE, SIM2 data, per-SIM calls/SMS/USSD from
GNOME Calls and Chatty, HFP). Built from a file whitelist; see SHA256SUMS.
