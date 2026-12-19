# A22x (SM-A226B) packages

Native packages for every Linux system in the Mainline Recovery catalogue (Debian 13, Mobian 13, Ubuntu
26.04, Fedora 45, Arch Linux ARM, Manjaro ARM), built and install-tested in each target's own arm64 container by
`.github/workflows/a22x-packages.yml`.

| Package | Contents |
|---|---|
| `a22x-modem-userspace` | ModemManager-compatible dual-SIM service (`Modem/0` = SIM1, `Modem/1` = SIM2, each with Voice/Messaging/USSD), automatic SIM2 start, data-SIM selection for NetworkManager/GNOME Settings, Bluetooth HFP over BTCVSD (compiled per distro), SMS storage, oFono adapter. API: `usr/share/doc/a22x-modem-userspace/API.uk.md`. |

Version 0.2.0 ships a passive ARM64 userspace candidate. Installation never
changes the selected runtime, registers systemd units or replaces a stock
provider. The compatible private BOOT validates an independent manifest digest
and publishes one snapshot for the current boot. Device-local data, including
kernel modules and parameters, Bluetooth address, SIM identifiers and stock
media captures, stays outside the package. See the [BOOT installation and
rollback guide](portable/README.uk.md) and [Debian 13 update procedure](portable/DEBIAN-UPDATE.uk.md).

Planned: Phosh, GNOME Calls, Chatty and GNOME Settings with the dual-SIM patches, rebased on the newest upstream
release for every target and rebuilt automatically when a target distribution ships a newer version.
